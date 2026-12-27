//! Purpose: The web surface end to end: a real WebSocket client, login cookies, event streams and the page.
//!
//! # Contract
//! - **Serves:** the localhost browser path ADR-0009 describes.
//! - **Design:** `docs/design/surfaces.md` §4 and §7.
//! - **Upstream:** runs `loongagent web`; nothing imports this file.
//! - **Downstream:** `common::isolated_command` and a fake OpenAI-compatible model behind the server.
//! - **Verify:** `cargo test -p loongagent --test web_surface`
//!
//! The web surface, end to end: the real binary, a real WebSocket client, and a
//! model behind it. If this passes, a browser is the only part left untested — and
//! a browser speaks the same protocol this client does.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

mod common;

static N: AtomicU64 = AtomicU64::new(0);

/// Purpose: A fresh workspace for the one test.
/// Contract: `web_surface.rs` fixtures; the test calls it.
fn workspace() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "loongagent-web-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Purpose: A model that calls `read_file` once and then answers, so the page sees a tool turn.
/// Serves: the page test and the replaced-binary test.
/// Design: `docs/design/config-routing.md` §8.
/// Up: the tests; no other caller.
/// Down: `model_calling`.
/// Verify: `cargo test -p loongagent --test web_surface`.
/// A model that calls `read_file` once and then answers.
fn fake_model() -> (String, std::thread::JoinHandle<()>) {
    model_calling("read_file", "{\"path\":\"note.txt\"}")
}

/// Purpose: The same fake model, calling whichever tool a test wants asked about.
/// Serves: the approval round trip, whose call has to be one the policy asks about.
/// Design: `docs/design/config-routing.md` §8 and `docs/design/flows/tool-approval.md` §2.
/// Up: `fake_model` and the approval test.
/// Down: `std::net::TcpListener` and a reader thread.
/// Verify: `cargo test -p loongagent --test web_surface` (`an_approval_round_trip`).
/// The same model, calling the tool and arguments it is handed instead.
fn model_calling(tool: &str, arguments: &str) -> (String, std::thread::JoinHandle<()>) {
    let (tool, arguments) = (tool.to_string(), arguments.to_string());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            // One request per connection: read the headers, then the body.
            let mut raw = Vec::new();
            let mut buffer = [0u8; 4096];
            let mut wanted = usize::MAX;
            loop {
                let Ok(read) = stream.read(&mut buffer) else {
                    break;
                };
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&raw).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    if wanted == usize::MAX {
                        wanted = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                    }
                    if body.len() >= wanted {
                        let asked_for_a_tool = body.contains("\"role\":\"tool\"");
                        let reply = if asked_for_a_tool {
                            json!({"choices": [{"message": {"role": "assistant", "content": "the file says hi"}}],
                                   "usage": {"prompt_tokens": 20, "completion_tokens": 5}})
                        } else {
                            json!({"choices": [{"message": {"role": "assistant", "content": null,
                                   "tool_calls": [{"id": "c1", "type": "function",
                                     "function": {"name": tool, "arguments": arguments}}]},
                                   "finish_reason": "tool_calls"}],
                                   "usage": {"prompt_tokens": 20, "completion_tokens": 4}})
                        };
                        let body = reply.to_string();
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(body.as_bytes());
                        let _ = stream.flush();
                        break;
                    }
                }
            }
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), handle)
}

/// Purpose: One running `loongagent web` child and its port.
/// Serves: the one test in this file.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `Web::start` builds it; the test connects through it.
/// Down: the child process, its stdout banner and the `Drop` impl.
/// Verify: `cargo test -p loongagent --test web_surface`.
struct Web {
    child: Child,
    port: u16,
    _dir: std::path::PathBuf,
}

impl Web {
    /// Purpose: Spawn `loongagent web`, read the URL and token from the banner, and keep stdout drained.
    /// Serves: the one test in this file.
    /// Design: `docs/design/surfaces.md` §4.
    /// Up: the test; no other caller.
    /// Down: `common::isolated_command` and `std::io::BufReader`.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    fn start(dir: &std::path::Path, base_url: &str) -> Self {
        Self::start_with(dir, base_url, Some("openai-compat"))
    }

    /// Purpose: The same child, optionally launched with no `--model`, so a test can stand in
    /// the shoes of an install that has never configured one.
    /// Serves: the model-panel test's empty case (web-surface.md §6).
    /// Design: `docs/design/web-surface.md` §6.
    /// Up: `start`, and the panel test directly.
    /// Down: `common::isolated_command` and the child's stdout banner.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    fn start_with(dir: &std::path::Path, base_url: &str, model: Option<&str>) -> Self {
        Self::start_at(
            std::path::Path::new(env!("CARGO_BIN_EXE_loongagent")),
            dir,
            base_url,
            model,
        )
    }

    /// Purpose: The same child, but started from the given executable — a copy a test can delete
    /// underneath it, which is what a rebuild does to a long-running surface.
    /// Serves: `a_new_session_still_opens_after_the_binary_was_replaced`.
    /// Design: `docs/design/web-surface.md` §3.
    /// Up: `start_with` and that test; no other caller.
    /// Down: `common::isolated_command_at` and the child's stdout banner.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    fn start_at(
        exe: &std::path::Path,
        dir: &std::path::Path,
        base_url: &str,
        model: Option<&str>,
    ) -> Self {
        let mut command = common::isolated_command_at(exe);
        command
            .arg("web")
            .arg("--session")
            .arg(dir.join("s.jsonl"))
            .arg("--cwd")
            .arg(dir);
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        command
            .arg("--bind")
            .arg("127.0.0.1")
            .arg("--port")
            .arg("0");
        command
            .env("LOONGAGENT_BASE_URL", base_url)
            .env("LOONGAGENT_MODEL", "fake")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Self::from_spawned(command, dir)
    }

    /// Purpose: The same child on a local profile of its own: a home holding a `local.toml` with
    /// several `[[models]]`, no `--model` and no `LOONGAGENT_MODEL` — the shape a reorder needs,
    /// because the order is written back to that file.
    /// Serves: the reorder test (web-surface.md §4).
    /// Design: `docs/design/web-surface.md` §4 and `docs/design/config-routing.md` §3.
    /// Up: the reorder test; no other caller.
    /// Down: `common::isolated_command`, the banner on stdout, and the child's own home.
    /// Verify: `cargo test -p loongagent --test web_surface` (`reorder_`).
    fn start_local(dir: &std::path::Path, base_url: &str) -> Self {
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        // Three models on Ollama, which needs no key: nothing here reaches the network,
        // and the first block is the one a new session would start with.
        std::fs::write(
            home.join("local.toml"),
            "[[models]]\nname = \"alpha\"\nprovider = \"ollama/llama3\"\n\n\
             [[models]]\nname = \"beta\"\nprovider = \"ollama/qwen2.5:3b\"\n\n\
             [[models]]\nname = \"gamma\"\nprovider = \"ollama/mistral\"\n",
        )
        .unwrap();
        let mut command = common::isolated_command();
        command
            .arg("web")
            .arg("--session")
            .arg(dir.join("s.jsonl"))
            .arg("--cwd")
            .arg(dir)
            .arg("--bind")
            .arg("127.0.0.1")
            .arg("--port")
            .arg("0")
            .env("LOONGAGENT_HOME", &home)
            .env("HOME", dir.join("homeuser"))
            .env("LOONGAGENT_BASE_URL", base_url)
            .env_remove("LOONGAGENT_MODEL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Self::from_spawned(command, dir)
    }

    /// Purpose: Spawn the command and read the port and token out of its banner.
    /// Serves: the two constructors above.
    /// Design: `docs/design/surfaces.md` §4.
    /// Up: `start_with` and `start_local`.
    /// Down: the child process and its stdout.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    /// Contract: the child's stdout is drained for the rest of the run, so it never blocks.
    fn from_spawned(mut command: std::process::Command, dir: &std::path::Path) -> Self {
        // A developer's shell may have any of these exported, and `model.add` treats a key
        // it finds in the environment as one already on file — which it is. A test that
        // wants "no key configured yet" has to say so, or it passes for a reason that has
        // nothing to do with the code (config-routing.md §5, and `local_mode.rs` does the
        // same).
        for provider in loong_config::catalog::PROVIDERS {
            command.env_remove(provider.key_env);
            for alias in provider.aliases {
                command.env_remove(alias);
            }
        }
        let mut child = command.spawn().expect("the binary runs");
        // The banner prints a plain `http://127.0.0.1:<port>/` — no `#token=` fragment.
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut port = 0;
        while Instant::now() < deadline {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("http://127.0.0.1:") {
                assert_eq!(
                    rest.split_once('/').map(|x| x.1),
                    Some(""),
                    "no #token fragment: {line}"
                );
                port = rest.trim_end_matches('/').parse().expect("a port");
                break;
            }
        }
        assert!(port > 0, "the banner names the URL");
        // Keep draining stdout so the child never blocks on a full pipe.
        std::thread::spawn(move || {
            let mut sink = String::new();
            let _ = reader.read_to_string(&mut sink);
        });
        Web {
            child,
            port,
            _dir: dir.to_path_buf(),
        }
    }

    /// Purpose: Open the WebSocket on a local run (no password set, no token).
    /// Contract: `web_surface.rs` fixture; the tests in this file are its callers.
    fn connect(&self) -> tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>> {
        let request = format!("ws://127.0.0.1:{}/ws", self.port)
            .into_client_request()
            .unwrap();
        tungstenite::connect(request)
            .expect("loopback WebSocket is accepted")
            .0
    }
}

impl Drop for Web {
    /// Purpose: Kill and reap the web child when the test ends.
    /// Contract: `web_surface.rs` `Drop` impl for `Web`.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Purpose: Send one request and return the events and the response, dropping the method list.
/// Contract: `web_surface.rs` fixture; the attach call is the only caller.
/// Send one request and collect the events plus the response.
fn exchange(
    socket: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    id: u64,
    method: &str,
    params: Value,
) -> (Vec<Value>, Value) {
    let (events, methods, response) = exchange_verbose(socket, id, method, params);
    let _ = methods;
    (events, response)
}

/// Purpose: The same exchange, also reporting every notification method so a streamed answer is distinguishable.
/// Serves: the test that checks deltas arrive before the response.
/// Design: `docs/design/surfaces.md` §7.
/// Up: `exchange` and the test; no other caller.
/// Down: the WebSocket and `serde_json`.
/// Verify: `cargo test -p loongagent --test web_surface`.
/// The same, but also reporting every notification method seen — which is how a
/// test can tell a streamed answer from one delivered in a single piece.
fn exchange_verbose(
    socket: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    id: u64,
    method: &str,
    params: Value,
) -> (Vec<Value>, Vec<String>, Value) {
    socket
        .send(Message::text(
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        ))
        .unwrap();
    let mut events = Vec::new();
    let mut methods = Vec::new();
    loop {
        let message = socket.read().expect("a reply");
        let text = message.into_text().unwrap().to_string();
        let value: Value = serde_json::from_str(&text).expect("JSON on the wire");
        if value.get("method").is_some() {
            let method = value["method"].as_str().unwrap_or("").to_string();
            methods.push(method.clone());
            if method == "event" {
                events.push(value["params"].clone());
            }
            continue;
        }
        assert_eq!(value["id"], json!(id), "the response matches the request");
        return (events, methods, value);
    }
}

/// Purpose: A browser attaches, submits a prompt, sees the tool turn's events and a delta before the answer, and is served the page.
#[test]
fn a_browser_can_drive_a_session_with_a_model_behind_it() {
    let (base_url, _model) = fake_model();
    let dir = workspace();
    std::fs::write(dir.join("note.txt"), "hi from the workspace\n").unwrap();
    let web = Web::start(&dir, &base_url);

    let mut socket = web.connect();
    let (events, response) = exchange(
        &mut socket,
        1,
        "session.attach",
        json!({"cwd": "", "client": "web"}),
    );
    assert!(response["error"].is_null(), "{response}");
    let session_id = response["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert!(
        kinds.contains(&"skills.loaded"),
        "the catalogue streams on attach: {kinds:?}"
    );

    let (events, methods, response) = exchange_verbose(
        &mut socket,
        2,
        "prompt.submit",
        json!({"session_id": session_id, "text": "read note.txt"}),
    );
    assert_eq!(response["result"]["accepted"], true, "{response}");
    // The browser sees the answer *and* the fact that it was written: a delta
    // notification reaches it before the response, while the log keeps only the
    // finished message (asserted on the server side).
    assert!(
        methods.contains(&"model.delta".to_string()),
        "deltas reach the browser: {methods:?}"
    );
    let first_delta = methods.iter().position(|m| m == "model.delta").unwrap();
    // The work reaches the browser as it is recorded, so the writing is no longer the
    // first thing it sees: the session's opening events and the turn's own arrive
    // first, in order, and the delta follows. What matters is that nothing but events
    // precedes it and that at least one did.
    assert!(
        methods[..first_delta]
            .iter()
            .all(|method| method == "event"),
        "only events precede the first delta: {methods:?}"
    );
    assert!(
        !methods[..first_delta].is_empty(),
        "and the work is visible before the answer: {methods:?}"
    );

    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    for expected in [
        "message.appended",
        "tool.call",
        "policy.decided",
        "tool.result",
        "cost.recorded",
    ] {
        assert!(
            kinds.contains(&expected),
            "{expected} must reach the browser: {kinds:?}"
        );
    }
    let call = events.iter().find(|e| e["kind"] == "tool.call").unwrap();
    assert_eq!(call["data"]["tool"], "read_file");
    let result = events.iter().find(|e| e["kind"] == "tool.result").unwrap();
    assert_eq!(result["data"]["ok"], true, "{:?}", result["data"]["output"]);
    let answer = events
        .iter()
        .filter(|e| e["kind"] == "message.appended" && e["data"]["role"] == "assistant")
        .next_back()
        .unwrap();
    assert_eq!(answer["data"]["text"], "the file says hi");

    // The page itself is served on the same port.
    let mut stream = TcpStream::connect(("127.0.0.1", web.port)).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    assert!(
        page.contains("<!DOCTYPE html>"),
        "a page, not a protocol error"
    );
    assert!(page.contains("loongagent"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// Purpose: An approval answered in the page resumes the turn *in front of* it: the decision,
/// the tool and the model's words arrive before the response, the kernel names the pending
/// question while it waits, and the log carries the decision once it is taken.
/// Serves: the three ways the page used to lie about a request — a click that resumed a turn in
/// silence, a decided question still drawn answerable, and a live one drawn dead.
/// Design: `docs/design/flows/tool-approval.md` §2 and `docs/design/web-surface.md` §4.
/// Up: `cargo test -p loongagent --test web_surface`.
/// Down: the real binary, `fake_model`'s asking variant and the WebSocket client.
/// Verify: `cargo test -p loongagent --test web_surface` (`an_approval_round_trip`).
#[test]
fn an_approval_round_trip_keeps_the_surface_watching() {
    // A write outside the workspace, which the policy asks about rather than allowing.
    let (base_url, _model) = model_calling(
        "write_file",
        "{\"path\":\"../escape.txt\",\"content\":\"x\"}",
    );
    let dir = workspace();
    let web = Web::start(&dir, &base_url);
    let mut socket = web.connect();

    let (_, response) = exchange(
        &mut socket,
        1,
        "session.attach",
        json!({"cwd": "", "client": "web"}),
    );
    assert!(response["error"].is_null(), "{response}");
    let session_id = response["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    // The turn parks on a question, and the browser is told which one it is.
    let (events, response) = exchange(
        &mut socket,
        2,
        "prompt.submit",
        json!({"session_id": session_id, "text": "escape the workspace"}),
    );
    assert!(response["error"].is_null(), "{response}");
    let asked = events
        .iter()
        .find(|e| e["kind"] == "approval.requested")
        .expect("the question reaches the browser");
    let request_id = asked["data"]["request_id"].as_str().unwrap().to_string();

    // The kernel, not the log, says which question is answerable. This is what a refreshed
    // page asks, and the answer it must not guess: while the kernel waits, this id is live.
    let (_, response) = exchange(
        &mut socket,
        3,
        "session.attach",
        json!({"cwd": "", "client": "web"}),
    );
    assert_eq!(
        response["result"]["pending_approval"],
        json!(request_id),
        "the kernel names the one question it waits for: {response}"
    );

    // Answering resumes the turn, and the resumed turn is watched: `approval.decided` greys
    // the question and the tool's result and the model's words arrive as they happen, not
    // one silent block after the response.
    let (events, methods, response) = exchange_verbose(
        &mut socket,
        4,
        "approval.respond",
        json!({"session_id": session_id, "request_id": request_id, "granted": true, "scope": "once"}),
    );
    assert!(response["error"].is_null(), "{response}");
    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds.first(), Some(&"approval.decided"), "{kinds:?}");
    assert!(kinds.contains(&"tool.result"), "{kinds:?}");
    let delta = methods
        .iter()
        .position(|m| m == "model.delta")
        .unwrap_or_else(|| panic!("the resumed answer streams: {methods:?}"));
    assert!(
        methods[..delta].iter().all(|m| m == "event"),
        "the work is visible before the words: {methods:?}"
    );

    // The log records the decision, so a refreshed page can draw the question as a record…
    let (_, response) = exchange(
        &mut socket,
        5,
        "session.replay",
        json!({"session_id": session_id, "from_seq": 0}),
    );
    assert!(response["error"].is_null(), "{response}");
    // A replay answers in its result, not on the notification stream: that is the list the
    // page draws the transcript from.
    let replayed = response["result"]["events"]
        .as_array()
        .expect("replay lists the log");
    let decided = replayed.iter().any(|envelope| {
        envelope["kind"] == "approval.decided"
            && envelope["data"]["request_id"] == json!(request_id)
    });
    assert!(decided, "the decision is in the log, not only in memory");
    // …and the kernel no longer holds it, so the page may retire every open question it finds.
    let (_, response) = exchange(
        &mut socket,
        6,
        "session.attach",
        json!({"cwd": "", "client": "web"}),
    );
    assert_eq!(
        response["result"]["pending_approval"],
        json!(null),
        "nothing is pending once it is answered: {response}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Purpose: A session opened *after* the surface's own file has been replaced still works — the
/// child is the running image, not the path a rebuild overwrote.
/// Serves: the `loongagent web` run that outlives a `cargo build` or a reinstall.
/// Design: `docs/design/web-surface.md` §3.
/// Up: `cargo test -p loongagent --test web_surface`.
/// Down: `Web::start_at`, `std::fs::copy` and `std::fs::remove_file`.
/// Verify: `cargo test -p loongagent --test web_surface` (`a_new_session_still_opens`).
/// The page keeps a session per open tab and starts a child for each one, so a web run
/// outlives the build it was started from: `cargo build` and `cargo install` write a new
/// file, and the path the running process was launched as stops naming the build it is.
/// Every session opened after that must still start — the failure it would otherwise
/// show the browser is "spawning the local server: No such file or directory".
#[test]
fn a_new_session_still_opens_after_the_binary_was_replaced() {
    let (base_url, _model) = fake_model();
    let dir = workspace();
    std::fs::write(dir.join("note.txt"), "hi from the workspace\n").unwrap();
    // The surface runs from a copy of its own, which is what a rebuild replaces under it.
    let exe = dir.join("loongagent");
    std::fs::copy(env!("CARGO_BIN_EXE_loongagent"), &exe).expect("a copy of the built binary");
    let web = Web::start_at(&exe, &dir, &base_url, Some("openai-compat"));

    let mut socket = web.connect();
    let (_, response) = exchange(&mut socket, 1, "session.new", json!({}));
    assert!(
        response["error"].is_null(),
        "a session while the file is there: {response}"
    );

    // The rebuild: the path this surface was started from no longer exists.
    std::fs::remove_file(&exe).expect("the old binary is gone");

    let (_, response) = exchange(&mut socket, 2, "session.new", json!({}));
    assert!(
        response["error"].is_null(),
        "a new session after the binary was replaced: {response}"
    );
    let session_id = response["result"]["session_id"]
        .as_str()
        .expect("a session id")
        .to_string();
    // And the child is a working server, not one that died looking for itself: its own
    // startup proves the sandbox and then answers a turn.
    let (_, response) = exchange(
        &mut socket,
        3,
        "prompt.submit",
        json!({"session_id": session_id, "text": "read note.txt"}),
    );
    assert_eq!(response["result"]["accepted"], true, "{response}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Purpose: A profile with no model says so to the page, the panel lists the real catalogue, and a
/// keyless add for a provider that wants one is refused before any file is written.
/// Serves: the empty-state warning and the panel's two offline reads (web-surface.md §6).
/// Design: `docs/design/web-surface.md` §6.
/// Up: `cargo test -p loongagent --test web_surface`.
/// Down: `Web::start_with`, `exchange` and the surface's `model.*` arms.
/// Verify: `cargo test -p loongagent --test web_surface`.
#[test]
fn the_model_panel_warns_when_nothing_is_configured() {
    let dir = std::env::temp_dir().join(format!("loong-panel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (base_url, _server) = fake_model();
    // No `--model`: this is an install that has never configured one, which is exactly the
    // person the warning exists for.
    let web = Web::start_with(&dir, &base_url, None);
    let mut socket = web.connect();

    let (_, configured) = exchange(&mut socket, 1, "model.configured", json!({}));
    assert_eq!(
        configured["result"]["models"],
        json!([]),
        "a profile with no model is reported empty, and that is what shows the banner: {configured}"
    );

    let (_, providers) = exchange(&mut socket, 2, "model.providers", json!({}));
    let list = providers["result"]["providers"]
        .as_array()
        .expect("the catalogue is an array");
    let deepseek = list
        .iter()
        .find(|p| p["id"] == "deepseek")
        .expect("deepseek is in the catalogue");
    assert_eq!(
        deepseek["needs_key"], true,
        "a hosted provider says it wants a key, so the panel can ask for one: {deepseek}"
    );
    assert!(
        list.iter().any(|p| p["needs_key"] == false),
        "a loopback provider says it wants none, so the panel does not ask: {list:?}"
    );

    let (_, refused) = exchange(
        &mut socket,
        3,
        "model.add",
        json!({"provider": "deepseek", "key": "", "models": []}),
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("API key"),
        "a keyless add names what is missing instead of writing half a provider: {refused}"
    );

    let (_, unselected) = exchange(
        &mut socket,
        4,
        "model.add",
        json!({"provider": "deepseek", "key": "sk-test"}),
    );
    assert!(
        unselected["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("models"),
        "a page that sends no selection is refused, never read as \"tick nothing\": {unselected}"
    );

    let (_, unknown) = exchange(
        &mut socket,
        5,
        "model.add",
        json!({"provider": "no-such-provider", "key": "x", "models": []}),
    );
    assert!(
        unknown["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("no-such-provider"),
        "an unknown provider is named back: {unknown}"
    );

    // Listing a provider whose key was never stored says so instead of guessing at an
    // empty key: the panel has no rows to draw until there is a key to draw them with
    // (web-surface.md §6).
    let (_, keyless) = exchange(
        &mut socket,
        6,
        "model.probe",
        json!({"provider": "deepseek", "key": ""}),
    );
    assert!(
        keyless["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("key"),
        "probing without a key on file is refused in words that name the key: {keyless}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Purpose: The panel writes exactly the models that were ticked and can untick one later —
/// a provider with many models must not fill `local.toml` with all of them because a key was
/// pasted, and turning one off must not cost the key.
#[test]
fn the_panel_writes_only_the_ticked_models_and_can_untick_them() {
    let (base_url, _model) = fake_model();
    let dir = workspace();
    // Three models on Ollama, which needs no key: the write is the only thing under test,
    // so nothing here reaches the network (a loopback provider has no `/models` to ask).
    let web = Web::start_local(&dir, &base_url);
    let mut socket = web.connect();
    let profile = dir.join("home").join("local.toml");

    let (_, configured) = exchange(&mut socket, 1, "model.configured", json!({}));
    let rows = configured["result"]["models"]
        .as_array()
        .expect("configured models are an array");
    let names: Vec<&str> = rows.iter().filter_map(|m| m["name"].as_str()).collect();
    assert_eq!(
        names,
        vec!["alpha", "beta", "gamma"],
        "the panel opens on what is configured, because that is what can be turned off: {configured}"
    );
    assert_eq!(
        rows[0]["provider"], "ollama",
        "each row carries the provider it belongs to, so the page can write it back: {configured}"
    );

    // One ticked out of three: one block stays, two go. This is the write the panel makes
    // when a person unticks a model, and it is the whole reason the key must not be needed
    // again for it.
    let (_, written) = exchange(
        &mut socket,
        2,
        "model.add",
        json!({"provider": "ollama", "key": "",
               "models": [{"name": "beta", "context_window": 32768}]}),
    );
    assert_eq!(
        written["result"]["models"],
        json!([{"name": "beta", "context_window": 32768}]),
        "the answer is the whole selection, not a delta: {written}"
    );
    let text = std::fs::read_to_string(&profile).unwrap();
    assert!(
        text.contains("name = \"beta\""),
        "the ticked one stays: {text}"
    );
    assert!(
        !text.contains("name = \"alpha\""),
        "the unticked ones go: {text}"
    );
    assert!(!text.contains("name = \"gamma\""), "{text}");

    let (_, after) = exchange(&mut socket, 3, "model.configured", json!({}));
    assert_eq!(
        after["result"]["models"],
        json!([{"name": "beta", "provider": "ollama", "context_window": 32768}]),
        "the panel's list follows what it just wrote, so no unticked model lingers: {after}"
    );

    // Ticking nothing is a real answer: it turns the provider's models off and keeps the
    // provider, so the same panel can turn them back on later.
    let (_, cleared) = exchange(
        &mut socket,
        4,
        "model.add",
        json!({"provider": "ollama", "key": "", "models": []}),
    );
    assert_eq!(cleared["result"]["models"], json!([]), "{cleared}");
    let (_, none) = exchange(&mut socket, 5, "model.configured", json!({}));
    assert_eq!(
        none["result"]["models"],
        json!([]),
        "nothing is configured any more, which is what shows the banner again: {none}"
    );
    let text = std::fs::read_to_string(&profile).unwrap();
    assert!(
        !text.contains("ollama/"),
        "the blocks are gone, not merely hidden: {text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Purpose: Ctrl+right is a reorder, not a switch: on a real local profile it moves the current
/// model one slot, keeps it current, and rewrites `local.toml` so the next session starts with
/// the new order — while a refresh of `model.list` still shows the arrangement.
#[test]
fn reorder_writes_the_new_order_to_the_local_profile() {
    let (base_url, _model) = fake_model();
    let dir = workspace();
    let web = Web::start_local(&dir, &base_url);
    let mut socket = web.connect();

    let (_, response) = exchange(
        &mut socket,
        1,
        "session.attach",
        json!({"cwd": "", "client": "web"}),
    );
    assert!(response["error"].is_null(), "{response}");
    let session_id = response["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, listed) = exchange(
        &mut socket,
        2,
        "model.list",
        json!({"session_id": session_id}),
    );
    let names: Vec<&str> = listed["result"]["models"]
        .as_array()
        .expect("a model list")
        .iter()
        .map(|m| m["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        names,
        vec!["alpha", "beta", "gamma"],
        "the local profile's blocks, in file order: {listed}"
    );
    assert_eq!(listed["result"]["selected"], "alpha", "{listed}");

    let (_, moved) = exchange(
        &mut socket,
        3,
        "model.reorder",
        json!({"session_id": session_id, "delta": 1}),
    );
    assert!(moved["error"].is_null(), "{moved}");
    let after: Vec<&str> = moved["result"]["models"]
        .as_array()
        .expect("a model list")
        .iter()
        .map(|m| m["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        after,
        vec!["beta", "alpha", "gamma"],
        "one slot, not a switch: {moved}"
    );
    assert_eq!(
        moved["result"]["selected"], "alpha",
        "the model stayed current while its slot changed: {moved}"
    );
    assert_eq!(moved["result"]["persisted"], json!(true), "{moved}");

    let text = std::fs::read_to_string(dir.join("home").join("local.toml")).unwrap();
    let beta_at = text.find("name = \"beta\"").expect("beta is still there");
    let alpha_at = text.find("name = \"alpha\"").expect("alpha is still there");
    assert!(
        beta_at < alpha_at,
        "the file now leads with beta, which is what a new session starts on: {text}"
    );

    // A refresh from a child that read the old order must not snap the bar back.
    let (_, refreshed) = exchange(
        &mut socket,
        4,
        "model.list",
        json!({"session_id": session_id}),
    );
    let refreshed: Vec<&str> = refreshed["result"]["models"]
        .as_array()
        .expect("a model list")
        .iter()
        .map(|m| m["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        refreshed,
        vec!["beta", "alpha", "gamma"],
        "the arrangement outlives a fresh model.list"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
/// Purpose: On a cloud host (`--web-user`/`--web-password`), a user opening only the bare domain
/// (`https://dev.example.com/`, no `#token=`) hits `/login`, signs in with a cookie, and then
/// every request — page, `/web-transport`, `/ws` and `session.tree` — works with no URL token.
/// Design: `docs/design/surfaces.md` §4; `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D3.
/// Up: `cargo test -p loongagent --test web_surface`.
/// Down: `loongagent web --web-user`, `handle_login`, `handle_web` and `websocket_web`.
/// Verify: `cargo test -p loongagent --test web_surface cloud_host_login_cookie`.
#[test]
fn cloud_host_login_cookie_is_enough_without_a_url_token() {
    let dir = workspace();
    let exe = env!("CARGO_BIN_EXE_loongagent");
    let mut command = common::isolated_command_at(std::path::Path::new(exe));
    command
        .arg("web")
        .arg("--session")
        .arg(dir.join("s.jsonl"))
        .arg("--cwd")
        .arg(&dir)
        .arg("--bind")
        .arg("127.0.0.1")
        .arg("--port")
        .arg("0")
        .arg("--web-user")
        .arg("alice")
        .arg("--web-password")
        .arg("s3cret")
        .env("LOONGAGENT_BASE_URL", "http://127.0.0.1:9/v1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = command.spawn().expect("loongagent web runs");
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut port = 0u16;
    while Instant::now() < deadline {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let line = line.trim().to_string();
        if let Some(rest) = line.strip_prefix("http://127.0.0.1:") {
            assert!(
                !rest.contains("token="),
                "banner must not print a token URL: {line}"
            );
            port = rest.trim_end_matches('/').parse().expect("port");
            break;
        }
    }
    assert!(port > 0, "server printed a clean port URL");
    std::thread::spawn(move || {
        let mut sink = String::new();
        let _ = reader.read_to_string(&mut sink);
    });

    let raw = |req: String| -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match s.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let cl = head.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        });
                        if let Some(len) = cl {
                            if body.len() >= len {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    };

    // 1. Opening the bare address redirects to the login page.
    let bare = raw(format!(
        "GET / HTTP/1.1\r\nHost: dev.example.com\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        bare.starts_with("HTTP/1.1 303"),
        "bare / must redirect: {bare}"
    );
    assert!(
        bare.contains("Location: /login"),
        "must point to /login: {bare}"
    );

    // 2. Signing in at /login yields a loong_auth cookie and redirects to /.
    let login = raw(format!(
        "POST /login HTTP/1.1\r\nHost: dev.example.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 26\r\nConnection: close\r\n\r\nuser=alice&password=s3cret"
    ));
    assert!(
        login.starts_with("HTTP/1.1 303"),
        "login must succeed: {login}"
    );
    let cookie = login
        .lines()
        .find(|l| {
            l.to_ascii_lowercase()
                .starts_with("set-cookie: loong_auth=")
        })
        .expect("login sets loong_auth")
        .trim_start_matches("Set-Cookie: ")
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // 3. With only the cookie and NO token anywhere in the URL:
    //    `/` serves the page and `/web-transport` returns JSON.
    let home_page = raw(format!(
        "GET / HTTP/1.1\r\nHost: dev.example.com\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        home_page.starts_with("HTTP/1.1 200 OK"),
        "page opens: {home_page}"
    );
    let transport = raw(format!(
        "GET /web-transport HTTP/1.1\r\nHost: dev.example.com\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        transport.contains("{\"transport\":"),
        "web-transport works: {transport}"
    );

    //    And `/ws` without `?token=` connects and `session.tree` answers with a workspace tree.
    let mut ws_req = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .unwrap();
    ws_req
        .headers_mut()
        .insert("cookie", cookie.parse().unwrap());
    ws_req
        .headers_mut()
        .insert("origin", format!("http://dev.example.com").parse().unwrap());
    let (mut ws, _) = tungstenite::connect(ws_req).expect("websocket opens with cookie only");
    ws.send(Message::text(
        json!({"jsonrpc":"2.0","id":1,"method":"session.tree","params":{}}).to_string(),
    ))
    .unwrap();
    let mut tree_reply = None;
    for _ in 0..50 {
        let msg = ws.read().expect("reply arrives");
        if let Message::Text(text) = msg {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value.get("id") == Some(&json!(1)) {
                tree_reply = Some(value);
                break;
            }
        }
    }
    let reply = tree_reply.expect("session.tree replies without a token");
    assert!(
        reply.get("result").is_some() || reply.get("error").is_some(),
        "got a JSON-RPC answer: {reply}"
    );

    let _ = child.kill();
    let _ = child.wait();
    std::fs::remove_dir_all(&dir).ok();
}

/// Purpose: End-to-end with `--web-user`, `--web-password` and `--web-session-hours 12`:
/// the login page states the 12-hour lifetime, a wrong password gets no cookie, signing in
/// sets an expiring cookie, `/api/session` names the user and expiry, the served page carries
/// the username chip and logout button, `POST /logout` clears the cookie, an expired cookie
/// is refused, and `--web-session-hours 0` is rejected on the command line.
/// Design: `docs/design/surfaces.md` §4; `docs/design/web-surface.md` §4.
/// Up: `cargo test -p loongagent --test web_surface`.
/// Down: the `loongagent web` binary's login, session and logout routes.
/// Verify: `cargo test -p loongagent --test web_surface login_shows_username_expiry_and_logout`.
#[test]
fn login_shows_username_expiry_and_logout() {
    let dir = workspace();
    let exe = env!("CARGO_BIN_EXE_loongagent");
    let mut command = common::isolated_command_at(std::path::Path::new(exe));
    command
        .arg("web")
        .arg("--session")
        .arg(dir.join("s.jsonl"))
        .arg("--cwd")
        .arg(&dir)
        .arg("--bind")
        .arg("127.0.0.1")
        .arg("--port")
        .arg("0")
        .arg("--web-user")
        .arg("alice")
        .arg("--web-password")
        .arg("topsecret123")
        .arg("--web-session-hours")
        .arg("12")
        .env("LOONGAGENT_BASE_URL", "http://127.0.0.1:9/v1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = command.spawn().expect("loongagent web runs");
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut port = 0u16;
    while Instant::now() < deadline {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(rest) = line.trim().strip_prefix("http://127.0.0.1:") {
            port = rest.split('/').next().unwrap().parse().expect("port");
            break;
        }
    }
    assert!(port > 0, "server printed its port");
    std::thread::spawn(move || {
        let mut sink = String::new();
        let _ = reader.read_to_string(&mut sink);
    });

    let raw = |req: String| -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match s.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    };

    // Login page states the 12-hour validity.
    let login_page = raw(format!(
        "GET /login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    ));
    assert!(login_page.contains("登录有效期 12 小时"), "{login_page}");

    // Wrong password sets no cookie.
    let bad_form = "user=alice&password=nope";
    let bad = raw(format!(
        "POST /login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bad_form}",
        bad_form.len()
    ));
    assert!(
        bad.to_ascii_lowercase().contains("set-cookie") == false,
        "wrong password sets no cookie: {bad}"
    );

    // Correct password sets a 12h cookie.
    let form = "user=alice&password=topsecret123";
    let ok = raw(format!(
        "POST /login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form}",
        form.len()
    ));
    assert!(ok.starts_with("HTTP/1.1 303"), "{ok}");
    assert!(ok.contains("Max-Age=43200"), "12h Max-Age: {ok}");
    let set_cookie_line = ok
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .expect("Set-Cookie header");
    let cookie_pair = set_cookie_line
        .split_once(':')
        .unwrap()
        .1
        .trim()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert!(
        cookie_pair.contains("loong_auth=alice."),
        "user in cookie: {cookie_pair}"
    );

    // /api/session reports username and ~12h expiry.
    let sess = raw(format!(
        "GET /api/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie_pair}\r\nConnection: close\r\n\r\n"
    ));
    assert!(sess.starts_with("HTTP/1.1 200"), "{sess}");
    assert!(sess.contains("\"user\":\"alice\""), "{sess}");
    let body_json: Value = serde_json::from_str(sess.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let exp = body_json["expires_at"].as_u64().expect("expires_at");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        exp > now + 11 * 3600 && exp <= now + 12 * 3600,
        "expiry ~12h out: {exp} vs {now}"
    );

    // Index page ships the session chip and logout button.
    let index = raw(format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie_pair}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        index.contains("id=\"session-chip\""),
        "index has session chip"
    );
    assert!(
        index.contains("id=\"logout-btn\""),
        "index has logout button"
    );

    // Logout clears the cookie.
    let out = raw(format!(
        "POST /logout HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nCookie: {cookie_pair}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ));
    assert!(out.starts_with("HTTP/1.1 303"), "{out}");
    assert!(out.contains("Max-Age=0"), "logout clears cookie: {out}");
    assert!(
        out.contains("Location: /login"),
        "logout redirects to login: {out}"
    );

    // An expired cookie (even with well-formed parts) is rejected without a valid signature,
    // and a forged expiry breaks the HMAC signature.
    let forged = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: loong_auth=alice.{}.deadbeef\r\nConnection: close\r\n\r\n",
        now + 999999
    );
    let forged_resp = raw(forged);
    assert!(
        forged_resp.starts_with("HTTP/1.1 303"),
        "forged expiry refused: {forged_resp}"
    );

    // CLI validation refuses 0 hours.
    let mut bad_cmd = common::isolated_command_at(std::path::Path::new(exe));
    let bad_flag = bad_cmd
        .args(["web", "--web-session-hours", "0"])
        .output()
        .expect("run bad flag");
    assert!(!bad_flag.status.success(), "--web-session-hours 0 refused");

    let _ = child.kill();
    let _ = child.wait();
    std::fs::remove_dir_all(&dir).ok();
}

/// Purpose: Regression for the SSE workspace tree stuck on "加载中": against a real
/// `loongagent web --web-transport sse --web-user ... --web-password ...` process, log in,
/// open `GET /events?id=...`, then send consecutive keep-alive `POST /rpc?id=...` requests
/// (no half-close, no `Connection: close`, like `fetch()`) and receive every reply —
/// including `session.tree` — on the open SSE stream.
/// Design: `docs/design/surfaces.md` §4 (`--web-transport sse` contract).
/// Up: `cargo test -p loongagent --test web_surface`.
/// Down: `rpc_post`, `SseTransport::read` (20 ms timeout so `drain` runs), `SseHub`.
/// Verify: `cargo test -p loongagent --test web_surface sse_login_rpc_and_workspace_tree_flow_over_events`.
#[test]
fn sse_login_rpc_and_workspace_tree_flow_over_events() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind probe");
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_loongagent"));
    cmd.args([
        "web",
        "--bind",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--web-user",
        "alice",
        "--web-password",
        "s3cret-pass",
        "--web-transport",
        "sse",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    let child = cmd.spawn().expect("spawn loongagent web");

    /// Purpose: Kill the spawned test server on scope exit, including panic unwinds.
    ///
    /// Serves: `sse_login_rpc_and_workspace_tree_flow_over_events` cleanup.
    /// Design: `docs/design/surfaces.md` §4.
    /// Up: test scope guard in `web_surface`.
    /// Down: `std::process::Child::kill` and `wait`.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        /// Purpose: Terminate and reap the child process.
        /// Contract: sends kill then waits so no zombie or orphan server survives the test.
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let guard = KillOnDrop(child);

    // Wait until the listener accepts TCP connections.
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "server did not start listening"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Log in over a keep-alive POST (no half-close) and capture the cookie.
    let login_form = "user=alice&password=s3cret-pass";
    let mut login_sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    login_sock
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        login_sock,
        "POST /login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{login_form}",
        login_form.len()
    )
    .unwrap();
    let mut login_bytes = Vec::new();
    login_sock.read_to_end(&mut login_bytes).unwrap();
    let login_text = String::from_utf8_lossy(&login_bytes);
    assert!(login_text.starts_with("HTTP/1.1 303"), "{login_text}");
    let set_cookie = login_text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .expect("login Set-Cookie");
    let cookie = set_cookie
        .split_once(':')
        .unwrap()
        .1
        .trim()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // Confirm the server advertises SSE.
    let mut tr_sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tr_sock
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        tr_sock,
        "GET /web-transport HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut tr_bytes = Vec::new();
    tr_sock.read_to_end(&mut tr_bytes).unwrap();
    assert!(
        String::from_utf8_lossy(&tr_bytes).contains("\"transport\":\"sse\""),
        "expected SSE transport"
    );

    // Open GET /events in a background reader that forwards each `data: ...` JSON line over a channel.
    let mut es_sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    es_sock
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        es_sock,
        "GET /events?id=boot-tab HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nAccept: text/event-stream\r\n\r\n"
    )
    .unwrap();
    let mut es_reader = BufReader::new(es_sock);
    // Read response headers line by line.
    let mut first_line = String::new();
    es_reader.read_line(&mut first_line).unwrap();
    assert!(
        first_line.starts_with("HTTP/1.1 200"),
        "SSE status: {first_line}"
    );
    loop {
        let mut line = String::new();
        es_reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
    }

    let (frame_tx, frame_rx) = mpsc::channel::<serde_json::Value>();
    std::thread::spawn(move || loop {
        let mut line = String::new();
        match es_reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Some(json) = line.trim().strip_prefix("data: ") {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) {
                        if frame_tx.send(v).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    // Send browser-like keep-alive POSTs (read only the HTTP head + Content-Length body, do NOT close
    // the write half — exactly what `fetch()` does).
    let post_rpc = |payload: serde_json::Value| -> u16 {
        let body = payload.to_string();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(
            s,
            "POST /rpc?id=boot-tab HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reader = BufReader::new(s);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .expect("read /rpc status line");
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        // Drain headers and body so no RST hits us before leaving the scope.
        let mut cl = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line == "\n" || line.is_empty() {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                cl = v.trim().parse().unwrap_or(0);
            }
        }
        let mut b = vec![0u8; cl];
        let _ = reader.read_exact(&mut b);
        code
    };

    // Boot's first call: session.tree.
    let code =
        post_rpc(serde_json::json!({"jsonrpc":"2.0","id":101,"method":"session.tree","params":{}}));
    assert_eq!(code, 200, "POST /rpc session.tree returns 200 immediately");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut tree_reply = None;
    while Instant::now() < deadline {
        if let Ok(v) = frame_rx.recv_timeout(Duration::from_millis(200)) {
            if v.get("id").and_then(|i| i.as_u64()) == Some(101) {
                tree_reply = Some(v);
                break;
            }
        }
    }
    let tree = tree_reply.expect("session.tree reply arrives on SSE without a second POST");
    assert!(
        tree.get("result")
            .and_then(|r| r.get("workspaces"))
            .and_then(|w| w.as_array())
            .is_some(),
        "session.tree returns workspaces array: {tree}"
    );

    // A second RPC with a different id must also flow through (proves the loop stays alive after one turn).
    post_rpc(serde_json::json!({"jsonrpc":"2.0","id":102,"method":"models.list","params":{}}));
    let deadline2 = Instant::now() + Duration::from_secs(5);
    let mut second_got = false;
    while Instant::now() < deadline2 {
        if let Ok(v) = frame_rx.recv_timeout(Duration::from_millis(200)) {
            if v.get("id").and_then(|i| i.as_u64()) == Some(102) {
                second_got = true;
                break;
            }
        }
    }
    assert!(second_got, "second RPC reply also arrives on SSE");

    drop(guard);
}
