//! Purpose: Session persistence under `.loongagent-challenge/`.
//!
//! # Contract
//! - **Serves:** the session lifecycle the design's Session-layout section describes.
//! - **Design:** `docs/design/challenge.md` §Session layout.
//! - **Upstream:** `web` and `driver`.
//! - **Downstream:** the filesystem.
//! - **Verify:** `cargo test -p loong-challenge store`
//!
//! The store owns the `.loongagent-challenge/sessions/<id>/` directory tree.
//! Every session carries `original.md` (the imported document, written once,
//! never touched again), `design.md` (the working copy both agents read and
//! the designer rewrites), `session.json` (metadata), and `rounds/`,
//! `kernel/children/`, `events.jsonl`. The store is the only writer of
//! `session.json`; status transitions are the design's state machine.

use std::path::{Path, PathBuf};

/// Purpose: Where a session's initial document comes from.
/// Serves: `Store::create`.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `web`'s create route, `crate::run`'s document argument.
/// Down: `Store::create`.
/// Verify: `cargo test -p loong-challenge store`.
#[derive(Clone, Debug)]
pub enum Source {
    /// A markdown file the server can reach; copied in.
    File(PathBuf),
    /// Markdown pasted into the page; written verbatim.
    Paste(String),
}

/// Purpose: The session lifecycle state.
/// Serves: `SessionMeta::status`; the web layer's decision bar.
/// Design: `docs/design/challenge.md` §Session layout.
/// Up: `Store::update_status`.
/// Down: `session.json`.
/// Verify: `cargo test -p loong-challenge store`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Imported, nothing run yet.
    Pending,
    /// An agent is working.
    Running,
    /// A half-round finished; the page waits for the human.
    AwaitingHuman,
    /// The human accepted the close-out (or confirmed a reached cap).
    Completed,
    /// The service stopped mid-run; resumable from the last half-round.
    Interrupted,
}

/// Purpose: The metadata persisted in `session.json`.
/// Serves: the session list and the page header.
/// Design: `docs/design/challenge.md` §Session layout.
/// Up: `Store::create`/`update_status`.
/// Down: `session.json`.
/// Verify: `cargo test -p loong-challenge store`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SessionMeta {
    /// The session id (directory name).
    pub id: String,
    /// The first markdown heading, else the source filename, else "untitled".
    pub title: String,
    /// The absolute path the document came from, or `None` for a paste.
    pub source_path: Option<String>,
    /// The challenger level.
    pub level: String,
    /// The round cap.
    pub max_rounds: u32,
    /// The lifecycle state.
    pub status: Status,
    /// RFC 3339 creation time.
    pub created_at: String,
    /// RFC 3339 time of the last status change.
    pub updated_at: String,
}

/// Purpose: An open session: its metadata plus the directory it lives in.
/// Serves: the web and driver layers.
/// Design: `docs/design/challenge.md` §Session layout.
/// Up: `Store::get`/`create`.
/// Down: the filesystem paths it exposes.
/// Verify: `cargo test -p loong-challenge store`.
#[derive(Clone, Debug)]
pub struct Session {
    /// The persisted metadata.
    pub meta: SessionMeta,
    /// The session's directory.
    pub dir: PathBuf,
}

/// Purpose: The store rooted at `.loongagent-challenge/`.
/// Serves: the web layer and `crate::run`.
/// Design: `docs/design/challenge.md` §Session layout.
/// Up: `crate::run`, `web`.
/// Down: the filesystem.
/// Verify: `cargo test -p loong-challenge store`.
pub struct Store {
    /// The `.loongagent-challenge/` root.
    root: PathBuf,
}

/// Purpose: The RFC 3339 timestamp `session.json` stores; second precision, UTC.
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date from a unix day count (Howard Hinnant's algorithm), UTC.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!("{yr:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Purpose: A filesystem-safe unique session id.
/// Contract: `YYYYMMDDHHMMSS-<6 alnum>`; collision retried by the caller.
fn new_id() -> String {
    let stamp = now_rfc3339().replace(['-', ':', 'T'], "").replace('Z', "");
    let rand: u32 = rand_u32();
    let suffix: String = (0..6)
        .map(|i| {
            let n = (rand.wrapping_mul(31).wrapping_add(i as u32)) % 36;
            char::from_digit(n, 36).unwrap()
        })
        .collect();
    format!("{stamp}-{suffix}")
}

/// Purpose: A process-unique pseudo-random seed without an extra dependency.
/// Contract: not cryptographic; only needs to disambiguate same-second ids.
fn rand_u32() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    nanos ^ (std::process::id() << 16)
}

/// Purpose: The session title: the first `# ` heading's text, else the filename stem, else "untitled".
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn title_of(markdown: &str, source: Option<&Path>) -> String {
    for line in markdown.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("# ") {
            if !rest.trim().is_empty() {
                return rest.trim().to_string();
            }
        }
    }
    source
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "untitled".to_string())
}

/// Purpose: Read a session's metadata file.
/// Contract: `dir/session.json` must parse into `SessionMeta`.
fn read_meta(dir: &Path) -> Result<SessionMeta, String> {
    let text = std::fs::read_to_string(dir.join("session.json"))
        .map_err(|e| format!("cannot read {}: {e}", dir.join("session.json").display()))?;
    serde_json::from_str(&text).map_err(|e| format!("bad session.json in {}: {e}", dir.display()))
}

/// Purpose: Write a session's metadata file atomically enough for a status flip.
/// Contract: overwrites `dir/session.json` with the serialized `meta`.
fn write_meta(dir: &Path, meta: &SessionMeta) -> Result<(), String> {
    let text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("session.json"), text)
        .map_err(|e| format!("cannot write session.json: {e}"))
}

impl Store {
    /// Purpose: Open (creating) the store rooted at `root`.
    /// Serves: `crate::run`.
    /// Design: `docs/design/challenge.md` §Session layout.
    /// Up: `crate::run`.
    /// Down: `create_dir_all`.
    /// Verify: `cargo test -p loong-challenge store`.
    pub fn open(root: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(root.join("sessions"))
            .map_err(|e| format!("cannot create {}: {e}", root.display()))?;
        Ok(Self { root })
    }

    /// Purpose: Create a session from a file or a paste.
    /// Serves: the web create route and `crate::run`'s document argument.
    /// Design: `docs/design/challenge.md` §Session layout.
    /// Up: `web`, `crate::run`.
    /// Down: the filesystem; `title_of`, `new_id`.
    /// Verify: `cargo test -p loong-challenge store`.
    pub fn create(&self, source: Source) -> Result<Session, String> {
        let (markdown, source_path, src_for_title) = match &source {
            Source::File(path) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| format!("cannot read document {}: {e}", path.display()))?;
                (text, Some(path.display().to_string()), Some(path.as_path()))
            }
            Source::Paste(text) => (text.clone(), None, None),
        };
        let id = self.fresh_id();
        let dir = self.root.join("sessions").join(&id);
        std::fs::create_dir_all(dir.join("rounds")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir.join("kernel/children")).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("original.md"), &markdown).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("design.md"), &markdown).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("events.jsonl"), "").map_err(|e| e.to_string())?;
        let now = now_rfc3339();
        let meta = SessionMeta {
            id: id.clone(),
            title: title_of(&markdown, src_for_title),
            source_path,
            level: "medium".to_string(),
            max_rounds: 20,
            status: Status::Pending,
            created_at: now.clone(),
            updated_at: now,
        };
        write_meta(&dir, &meta)?;
        Ok(Session { meta, dir })
    }

    /// Purpose: Allocate an unused session id.
    /// Contract: retries the rare same-second collision.
    fn fresh_id(&self) -> String {
        loop {
            let id = new_id();
            if !self.root.join("sessions").join(&id).exists() {
                return id;
            }
        }
    }

    /// Purpose: Every session's metadata, newest first.
    /// Serves: the web session-list route.
    /// Design: `docs/design/challenge.md` §Session layout.
    /// Up: `web`.
    /// Down: `read_meta`.
    /// Verify: `cargo test -p loong-challenge store`.
    pub fn list(&self) -> Result<Vec<SessionMeta>, String> {
        let mut out = Vec::new();
        let dir = self.root.join("sessions");
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => return Ok(out),
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Ok(meta) = read_meta(&p) {
                    out.push(meta);
                }
            }
        }
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(out)
    }

    /// Purpose: Reopen one session by id.
    /// Serves: the web session route and the driver.
    /// Design: `docs/design/challenge.md` §Session layout.
    /// Up: `web`, `driver`.
    /// Down: `read_meta`.
    /// Verify: `cargo test -p loong-challenge store`.
    pub fn get(&self, id: &str) -> Result<Session, String> {
        let dir = self.root.join("sessions").join(id);
        if !dir.is_dir() {
            return Err(format!("no such session: {id}"));
        }
        let meta = read_meta(&dir)?;
        Ok(Session { meta, dir })
    }

    /// Purpose: Flip a session's status and advance `updated_at`.
    /// Serves: the web decision routes.
    /// Design: `docs/design/challenge.md` §Session layout.
    /// Up: `web`.
    /// Down: `write_meta`.
    /// Verify: `cargo test -p loong-challenge store`.
    pub fn update_status(&self, id: &str, status: Status) -> Result<(), String> {
        let session = self.get(id)?;
        let mut meta = session.meta;
        meta.status = status;
        meta.updated_at = now_rfc3339();
        write_meta(&session.dir, &meta)
    }

    /// Purpose: Remove a session directory entirely.
    /// Serves: the web delete route.
    /// Design: `docs/design/challenge.md` §Session layout.
    /// Up: `web`.
    /// Down: `remove_dir_all`.
    /// Verify: `cargo test -p loong-challenge store`.
    pub fn delete(&self, id: &str) -> Result<(), String> {
        let dir = self.root.join("sessions").join(id);
        if dir.is_dir() {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("cannot delete {id}: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: A store over a fresh temp dir.
    /// Contract: returns the TempDir guard with the opened Store.
    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join(".loongagent-challenge")).unwrap();
        (dir, s)
    }

    /// Purpose: creating from a file copies it into original.md and design.md.
    #[test]
    fn create_from_file_copies_document() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("design.md");
        std::fs::write(&src, "# My Design\n\nbody\n").unwrap();
        let (_t, store) = store();
        let session = store.create(Source::File(src.clone())).unwrap();
        let original = std::fs::read_to_string(session.dir.join("original.md")).unwrap();
        let design = std::fs::read_to_string(session.dir.join("design.md")).unwrap();
        assert_eq!(original, "# My Design\n\nbody\n");
        assert_eq!(design, original);
        assert_eq!(session.meta.status, Status::Pending);
        assert_eq!(session.meta.title, "My Design");
        assert_eq!(
            session.meta.source_path.as_deref(),
            Some(src.to_str().unwrap())
        );
    }

    /// Purpose: creating from a paste writes the string verbatim.
    #[test]
    fn create_from_paste_writes_verbatim() {
        let (_t, store) = store();
        let session = store
            .create(Source::Paste("# Pasted\n\ntext".to_string()))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(session.dir.join("design.md")).unwrap(),
            "# Pasted\n\ntext"
        );
        assert_eq!(session.meta.source_path, None);
        assert_eq!(session.meta.title, "Pasted");
    }

    /// Purpose: a missing source file errors and names the path.
    #[test]
    fn create_from_missing_file_errors() {
        let (_t, store) = store();
        let err = store
            .create(Source::File(PathBuf::from("no-such-file.md")))
            .unwrap_err();
        assert!(err.contains("no-such-file.md"), "{err}");
    }

    /// Purpose: list returns every created session; get reopens one.
    #[test]
    fn list_and_get_round_trip() {
        let (_t, store) = store();
        let a = store.create(Source::Paste("# A".to_string())).unwrap();
        let b = store.create(Source::Paste("# B".to_string())).unwrap();
        let metas = store.list().unwrap();
        assert_eq!(metas.len(), 2);
        let ids: Vec<_> = metas.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&a.meta.id.as_str()));
        assert!(ids.contains(&b.meta.id.as_str()));
        let reopened = store.get(&a.meta.id).unwrap();
        assert_eq!(reopened.meta.title, "A");
    }

    /// Purpose: update_status flips the state and advances updated_at.
    #[test]
    fn update_status_persists() {
        let (_t, store) = store();
        let s = store.create(Source::Paste("# S".to_string())).unwrap();
        let before = s.meta.updated_at.clone();
        std::thread::sleep(std::time::Duration::from_millis(5));
        store.update_status(&s.meta.id, Status::Running).unwrap();
        let after = store.get(&s.meta.id).unwrap();
        assert_eq!(after.meta.status, Status::Running);
        assert!(after.meta.updated_at >= before);
    }

    /// Purpose: delete removes the session directory.
    #[test]
    fn delete_removes_directory() {
        let (_t, store) = store();
        let s = store.create(Source::Paste("# D".to_string())).unwrap();
        let dir = s.dir.clone();
        assert!(dir.exists());
        store.delete(&s.meta.id).unwrap();
        assert!(!dir.exists());
    }
}
