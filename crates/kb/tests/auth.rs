//! Purpose: The login guard: what a request without credentials gets, and what a
//! `kb_session` cookie buys, including behind nginx's forwarded headers.
//!
//! # Contract
//! - **Serves:** the access-control promises in design §8.1 — nothing private
//!   answers without a cookie, and the lock cannot be left half-closed.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
//! - **Upstream:** runs `loong_kb::web::spawn_guarded`; nothing imports this file.
//! - **Downstream:** `loong_kb::auth` (credentials, tokens), the axum app.
//! - **Verify:** `cargo test -p loong-kb --test auth`.

use std::io::{Read, Write};
use std::net::TcpStream;

/// Purpose: What one raw HTTP exchange gave back.
///
/// # Contract
/// - **Serves:** every test here; headers are checked as often as bodies.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
struct Reply {
    /// The status code.
    status: u16,
    /// The response head, lowercased, so header assertions are case-blind.
    head: String,
    /// The response body.
    body: String,
}

/// Purpose: One HTTP request with optional extra headers, for cookie and proxy cases.
///
/// # Contract
/// - **Serves:** every test here.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn request(port: u16, method: &str, path: &str, extra: &[(&str, &str)], body: &str) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
         Content-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read");
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = match text.split_once("\r\n\r\n") {
        Some((h, b)) => (h.to_lowercase(), b.to_string()),
        None => (text.to_lowercase(), String::new()),
    };
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    Reply { status, head, body }
}

/// Purpose: A GET with no cookies.
///
/// # Contract
/// - **Serves:** the tests that assert what an outsider sees.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** `request`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn get(port: u16, path: &str) -> Reply {
    request(port, "GET", path, &[], "")
}

/// Purpose: The `kb_session=<token>` pair from a `Set-Cookie` response head.
///
/// # Contract
/// - **Serves:** the tests that need to carry the cookie into the next request.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn session_cookie(reply: &Reply) -> Option<String> {
    let line = reply
        .head
        .lines()
        .find(|l| l.starts_with("set-cookie:") && l.contains("kb_session="))?;
    let value = line.split("kb_session=").nth(1)?;
    Some(format!("kb_session={}", value.split(';').next()?.trim()))
}

/// Purpose: A throwaway KB root with one indexed file, so any answer is reachable.
///
/// # Contract
/// - **Serves:** every test here.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** the filesystem.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn seeded_root() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "loong-kb-auth-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("rust.md"),
        "# Memory safety\n\nRust guarantees memory safety without a garbage collector.\n",
    )
    .expect("write");
    dir
}

/// Purpose: Start a guarded server on a free port with one known account.
///
/// # Contract
/// - **Serves:** every test here.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** `loong_kb::web::spawn_guarded`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn guarded(root: &std::path::Path) -> u16 {
    let creds = loong_kb::auth::Credentials::new("feng", "correct horse");
    loong_kb::web::spawn_guarded(
        root,
        "127.0.0.1",
        0,
        loong_kb::models::ModelSet::new(vec![], None),
        Some(creds),
    )
    .expect("spawn")
}

/// Purpose: The login body the page posts.
///
/// # Contract
/// - **Serves:** the tests that log in.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** the test functions.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn login_body(user: &str, password: &str) -> String {
    format!(r#"{{"user":"{user}","password":"{password}"}}"#)
}

/// Purpose: Every private thing answers a stranger with 401, not data.
///
/// The KB holds notes; a 200 with an empty body would still be a leak of shape.
#[test]
fn nothing_private_answers_without_a_cookie() {
    let root = seeded_root();
    let port = guarded(&root);

    for path in [
        "/api/status",
        "/api/models",
        "/api/sessions",
        "/api/chunk/1",
        "/api/session/abc/history",
    ] {
        let reply = get(port, path);
        assert_eq!(
            reply.status, 401,
            "{path} must not answer an outsider: {}",
            reply.body
        );
    }

    // The page itself redirects, so a bookmark lands on a form rather than a
    // shell that silently fails every request it makes.
    let page = get(port, "/");
    assert_eq!(page.status, 302, "`/` must redirect to the login page");
    assert!(
        page.head.contains("location: /login"),
        "the redirect names /login: {}",
        page.head
    );
    assert!(
        !page.body.contains("answer_done"),
        "the guarded page must not ship the app's markup"
    );

    // The login page and the icon stay public: you cannot log in through a door
    // that demands a cookie.
    assert_eq!(get(port, "/login").status, 200, "the login page is public");
    assert_eq!(get(port, "/favicon.png").status, 200, "the icon is public");
}

/// Purpose: A wrong password is refused and hands out no cookie.
#[test]
fn a_wrong_password_gets_no_cookie() {
    let root = seeded_root();
    let port = guarded(&root);

    for (user, password) in [("feng", "wrong horse"), ("someone", "correct horse")] {
        let reply = request(
            port,
            "POST",
            "/api/login",
            &[("Content-Type", "application/json")],
            &login_body(user, password),
        );
        assert_eq!(reply.status, 401, "({user},{password}) must be refused");
        assert!(
            session_cookie(&reply).is_none(),
            "a refused login must not set kb_session"
        );
    }
}

/// Purpose: The right password buys a cookie that opens everything.
#[test]
fn the_right_password_opens_the_knowledge_base() {
    let root = seeded_root();
    let port = guarded(&root);

    let login = request(
        port,
        "POST",
        "/api/login",
        &[("Content-Type", "application/json")],
        &login_body("feng", "correct horse"),
    );
    assert_eq!(login.status, 200, "the right password must be accepted");
    let cookie = session_cookie(&login).expect("a login must set kb_session");
    assert!(
        login.head.contains("httponly"),
        "the cookie must be HttpOnly: {}",
        login.head
    );
    assert!(
        login.head.contains("samesite=lax"),
        "the cookie must be SameSite=Lax: {}",
        login.head
    );

    let status = request(port, "GET", "/api/status", &[("Cookie", &cookie)], "");
    assert_eq!(status.status, 200, "the cookie must open /api/status");
    assert!(
        status.body.contains("in_sync"),
        "the real status body, not a placeholder: {}",
        status.body
    );

    let page = request(port, "GET", "/", &[("Cookie", &cookie)], "");
    assert_eq!(page.status, 200, "the cookie must open the page");
    assert!(page.body.contains("answer_done"), "it is the app's page");
}

/// Purpose: A token the server never issued is not a way in.
#[test]
fn a_made_up_token_opens_nothing() {
    let root = seeded_root();
    let port = guarded(&root);

    let reply = request(
        port,
        "GET",
        "/api/status",
        &[("Cookie", "kb_session=deadbeef")],
        "",
    );
    assert_eq!(reply.status, 401, "an unissued token must be refused");
}

/// Purpose: Logging out spends the token, and an old token stays spent.
#[test]
fn logging_out_spends_the_token() {
    let root = seeded_root();
    let port = guarded(&root);

    let login = request(
        port,
        "POST",
        "/api/login",
        &[("Content-Type", "application/json")],
        &login_body("feng", "correct horse"),
    );
    let cookie = session_cookie(&login).expect("login");
    assert_eq!(
        request(port, "GET", "/api/status", &[("Cookie", &cookie)], "").status,
        200
    );

    let out = request(port, "POST", "/api/logout", &[("Cookie", &cookie)], "");
    assert_eq!(out.status, 200, "logout must succeed");
    assert_eq!(
        request(port, "GET", "/api/status", &[("Cookie", &cookie)], "").status,
        401,
        "the spent token must be refused"
    );
}

/// Purpose: Two logins get different tokens, and one logout leaves the other alive.
///
/// A shared token would make logging out on the phone kill the laptop too.
#[test]
fn each_login_gets_its_own_token() {
    let root = seeded_root();
    let port = guarded(&root);

    let body = login_body("feng", "correct horse");
    let first = session_cookie(&request(
        port,
        "POST",
        "/api/login",
        &[("Content-Type", "application/json")],
        &body,
    ))
    .expect("first login");
    let second = session_cookie(&request(
        port,
        "POST",
        "/api/login",
        &[("Content-Type", "application/json")],
        &body,
    ))
    .expect("second login");
    assert_ne!(first, second, "each login must get its own token");

    request(port, "POST", "/api/logout", &[("Cookie", &first)], "");
    assert_eq!(
        request(port, "GET", "/api/status", &[("Cookie", &second)], "").status,
        200,
        "the other device must still be logged in"
    );
}

/// Purpose: Behind nginx the cookie is Secure, because X-Forwarded-Proto says the
/// visitor really arrived over TLS.
///
/// Without this the cookie would travel in the clear even though the public site
/// is https.
#[test]
fn the_proxys_tls_header_makes_the_cookie_secure() {
    let root = seeded_root();
    let port = guarded(&root);

    let body = login_body("feng", "correct horse");
    let via_https = request(
        port,
        "POST",
        "/api/login",
        &[
            ("Content-Type", "application/json"),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "kb.example.com"),
        ],
        &body,
    );
    assert_eq!(via_https.status, 200);
    assert!(
        via_https.head.contains("secure"),
        "https behind the proxy must mark the cookie Secure: {}",
        via_https.head
    );

    // Plain local HTTP must not: a Secure cookie over http://127.0.0.1 would be
    // dropped by the browser and login would appear to do nothing.
    let plain = request(
        port,
        "POST",
        "/api/login",
        &[("Content-Type", "application/json")],
        &body,
    );
    assert!(
        !plain.head.contains("; secure"),
        "a plain-http login must not set Secure: {}",
        plain.head
    );
}

/// Purpose: A half-configured lock is refused at startup, not quietly ignored.
#[test]
fn credentials_need_both_halves() {
    assert!(
        loong_kb::auth::Credentials::try_new("feng", None).is_err(),
        "a user without a password is not a lock"
    );
    assert!(
        loong_kb::auth::Credentials::try_new("", Some("pw")).is_err(),
        "an empty user is not a lock"
    );
    assert!(loong_kb::auth::Credentials::try_new("feng", Some("")).is_err());
    assert!(loong_kb::auth::Credentials::try_new("feng", Some("pw")).is_ok());
}

/// Purpose: A publicly bound port with no password is refused, not warned about.
///
/// A warning scrolls away; the notes stay on the network.
#[test]
fn a_reachable_port_without_a_password_is_refused() {
    let refusal = loong_kb::web::check_exposure("0.0.0.0", None);
    assert!(
        refusal.is_err(),
        "binding 0.0.0.0 with no credentials must be refused"
    );
    let message = refusal.unwrap_err();
    assert!(
        message.contains("--user") || message.contains("password"),
        "the error must say what is missing: {message}"
    );

    assert!(
        loong_kb::web::check_exposure("0.0.0.0", Some(loong_kb::auth::Credentials::new("f", "p")))
            .is_ok(),
        "public binding is fine once there is a password"
    );
    assert!(
        loong_kb::web::check_exposure("127.0.0.1", None).is_ok(),
        "loopback with no password is the normal local case"
    );
}

/// Purpose: Another site cannot hijack the socket, even with a stolen cookie.
///
/// Cookies ride along on WebSocket handshakes from any origin; only the Origin
/// check stops a hostile page from reading the stream.
#[test]
fn a_cross_site_origin_cannot_open_the_socket() {
    let root = seeded_root();
    let port = guarded(&root);

    let login = request(
        port,
        "POST",
        "/api/login",
        &[("Content-Type", "application/json")],
        &login_body("feng", "correct horse"),
    );
    let cookie = session_cookie(&login).expect("login");

    // A real handshake attempt, so the rejection is tested where it happens
    // rather than in a helper.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("timeout");
    stream
        .write_all(
            format!(
                "GET /ws/abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                 Upgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Version: 13\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                 Origin: https://evil.example\r\n\
                 Cookie: {cookie}\r\n\r\n"
            )
            .as_bytes(),
        )
        .expect("write");
    // Read until the response head is complete: a refusal keeps the connection
    // open (we asked to Upgrade, not to close), so reading to EOF would hang.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    assert!(
        text.contains("403"),
        "a cross-site origin must be refused even with a valid cookie: {text}"
    );
    assert!(
        !text.contains("101"),
        "the socket must never upgrade for a foreign origin"
    );
}

/// Purpose: With the lock off, the KB behaves exactly as before — no login page.
///
/// Local single-user use must not be made to log in to its own machine.
#[test]
fn no_credentials_means_no_login_wall() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_guarded(
        &root,
        "127.0.0.1",
        0,
        loong_kb::models::ModelSet::new(vec![], None),
        None,
    )
    .expect("spawn");

    assert_eq!(get(port, "/api/status").status, 200, "open, as before");
    assert_eq!(get(port, "/").status, 200, "the page serves directly");
}
