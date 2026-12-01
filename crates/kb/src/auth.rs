//! Purpose: The login guard's state: the one account, and the tokens a successful
//! login hands out.
//!
//! # Contract
//! - **Serves:** the access-control promises in design §8.1 — a password buys a
//!   token, the token buys the knowledge base, and neither lives on disk.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
//! - **Upstream:** `crate::web` (the login routes and the cookie check),
//!   `crate::lib` (`ServeOptions::auth`).
//! - **Downstream:** `std::collections::HashMap`, `/dev/urandom` for tokens.
//! - **Verify:** `cargo test -p loong-kb --test auth`.
//!
//! Nothing here persists. The account arrives from the command line at startup
//! and the tokens die with the process, which is the point: a restart is a
//! logout, and no file on disk can be copied to get in later.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Purpose: The name of the cookie that carries a logged-in session.
///
/// # Contract
/// - **Serves:** the login route (sets it) and the cookie check (reads it).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `crate::web`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
pub const COOKIE_NAME: &str = "kb_session";

/// Purpose: How long a login lasts before it has to be repeated.
///
/// # Contract
/// - **Serves:** `Auth::valid`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `Auth`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
pub const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Purpose: The single account the knowledge base accepts.
///
/// # Contract
/// - **Serves:** `Auth::check`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `Auth`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
#[derive(Clone)]
pub struct Credentials {
    /// The accepted username.
    user: String,
    /// The accepted password, held in memory only.
    password: String,
}

impl std::fmt::Debug for Credentials {
    /// Purpose: Name the account without printing the password.
    /// Contract: keeps a stray `{:?}` on `ServeOptions` from logging the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl Credentials {
    /// Purpose: Build an account for a caller that has already validated both halves.
    ///
    /// # Contract
    /// - **Serves:** tests and the CLI, after `try_new`'s rule has been applied.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `try_new`, `crate::web::spawn_guarded`.
    /// - **Down:** none.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    pub fn new(user: &str, password: &str) -> Self {
        Self {
            user: user.to_string(),
            password: password.to_string(),
        }
    }

    /// Purpose: Build an account, refusing a half-filled one.
    ///
    /// A user with no password, or a password with no user, reads like a lock and
    /// is not one; the error says which part is missing.
    ///
    /// # Contract
    /// - **Serves:** the CLI's `--user`/`--password` handling.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `crate::cli`, tests.
    /// - **Down:** none.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    pub fn try_new(user: &str, password: Option<&str>) -> Result<Self, String> {
        let Some(password) = password else {
            return Err(
                "--user needs a password too: pass --password, or set LOONG_KB_PASSWORD"
                    .to_string(),
            );
        };
        if user.trim().is_empty() {
            return Err("--user needs a non-empty name".to_string());
        }
        if password.is_empty() {
            return Err("--password needs a non-empty value".to_string());
        }
        Ok(Self::new(user, password))
    }

    /// Purpose: Does this pair match the accepted account?
    ///
    /// # Contract
    /// - **Serves:** `Auth::check`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `Auth::check`.
    /// - **Down:** `constant_time_eq`.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    fn matches(&self, user: &str, password: &str) -> bool {
        // Both compared in constant time, and both compared before returning:
        // `&&` would let a wrong username skip the password comparison and make
        // the two failures distinguishable by timing.
        let user_ok = constant_time_eq(self.user.as_bytes(), user.as_bytes());
        let password_ok = constant_time_eq(self.password.as_bytes(), password.as_bytes());
        user_ok & password_ok
    }
}

/// Purpose: Compare two byte strings without an early exit on the first difference.
///
/// # Contract
/// - **Serves:** `Credentials::matches`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `Credentials::matches`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    // Length is compared first and separately: it is not a secret worth
    // protecting, and a length-independent loop would tell the same thing.
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Purpose: The account, plus the tokens currently logged in.
///
/// # Contract
/// - **Serves:** `crate::web`'s login, logout and per-request cookie check.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `crate::web::AppState`.
/// - **Down:** `Credentials`, `std::sync::Mutex`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
pub struct Auth {
    /// The one accepted account.
    credentials: Credentials,
    /// Issued tokens and when each was last used.
    sessions: std::sync::Mutex<HashMap<String, Instant>>,
}

impl Auth {
    /// Purpose: Wrap an account, with nobody logged in yet.
    ///
    /// # Contract
    /// - **Serves:** `crate::web::spawn_guarded`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `crate::web`.
    /// - **Down:** `Credentials`.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    pub fn new(credentials: Credentials) -> Self {
        Self {
            credentials,
            sessions: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Purpose: Spend a login attempt: a token on success, `None` on failure.
    ///
    /// # Contract
    /// - **Serves:** `POST /api/login`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `crate::web::login`.
    /// - **Down:** `Credentials::matches`, `new_token`.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    pub fn login(&self, user: &str, password: &str) -> Option<String> {
        if !self.credentials.matches(user, password) {
            return None;
        }
        let token = new_token();
        if let Ok(mut sessions) = self.sessions.lock() {
            // Forget expired tokens while the lock is held: a long-running
            // server would otherwise accumulate one entry per login forever.
            sessions.retain(|_, last_used| last_used.elapsed() < SESSION_TTL);
            sessions.insert(token.clone(), Instant::now());
        }
        Some(token)
    }

    /// Purpose: Is this token a live session? Using it extends it.
    ///
    /// # Contract
    /// - **Serves:** the cookie check on every guarded route.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `crate::web::require_login`.
    /// - **Down:** `sessions`.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    pub fn valid(&self, token: &str) -> bool {
        let Ok(mut sessions) = self.sessions.lock() else {
            return false;
        };
        match sessions.get(token).copied() {
            None => false,
            Some(last_used) if last_used.elapsed() >= SESSION_TTL => {
                sessions.remove(token);
                false
            }
            Some(_) => {
                // Sliding expiry: an actively used session should not fall out
                // of the window mid-question.
                sessions.insert(token.to_string(), Instant::now());
                true
            }
        }
    }

    /// Purpose: End one session, leaving other devices logged in.
    ///
    /// # Contract
    /// - **Serves:** `POST /api/logout`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
    /// - **Up:** `crate::web::logout`.
    /// - **Down:** `sessions`.
    /// - **Verify:** `cargo test -p loong-kb --test auth`.
    pub fn logout(&self, token: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(token);
        }
    }
}

/// Purpose: A fresh 256-bit token, as hex, from the OS's random source.
///
/// # Contract
/// - **Serves:** `Auth::login`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `Auth::login`.
/// - **Down:** `/dev/urandom`.
/// - **Verify:** `cargo test -p loong-kb --test auth` (each login's token differs).
fn new_token() -> String {
    let mut bytes = [0u8; 32];
    // /dev/urandom is the OS source; if it cannot be read, fall back to hashing
    // the process's randomly seeded `RandomState`, which is still OS entropy and
    // never a constant. A failed read must not produce a predictable token.
    let read = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_ok();
    if !read {
        use std::hash::{BuildHasher, Hasher};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        let first = hasher.finish();
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(first);
        let second = hasher.finish();
        bytes[..8].copy_from_slice(&first.to_le_bytes());
        bytes[8..16].copy_from_slice(&second.to_le_bytes());
        bytes[16..24].copy_from_slice(&(!first).to_le_bytes());
        bytes[24..32].copy_from_slice(&(!second).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
