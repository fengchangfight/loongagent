//! Purpose: The end-to-end round: a scripted model drives one full challenge round.
//!
//! # Contract
//! - **Serves:** the integration proof the plan's Task 6 requires.
//! - **Design:** `docs/design/challenge.md` ��The round loop.
//! - **Upstream:** run as `cargo test -p loong-challenge --test e2e`.
//! - **Downstream:** `loong_challenge::{web, store, driver}`, `loong_providers::ScriptedModel`.
//! - **Verify:** `cargo test -p loong-challenge --test e2e`
//!
//! The test injects a scripted model factory so no network is touched: the
//! challenger finishes with a score and the sign-off phrase; the designer
//! appends a line to `design.md` via the real `write_file` tool, then finishes.
//! It asserts the round artifacts, the status transitions, and the SSE events.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use loong_challenge::driver::Driver;
use loong_challenge::roster::Level;
use loong_challenge::store::{Source, Status, Store};
use loong_challenge::web::AppState;
use loong_providers::{CompletionResponse, Model, ScriptedModel, ToolCallRequest, Usage};

/// Purpose: A tool-call-only response, the way the child turns script a step.
/// Contract: one `CompletionResponse` carrying the given call.
fn calls(call: ToolCallRequest) -> CompletionResponse {
    CompletionResponse {
        text: None,
        tool_calls: vec![call],
        usage: Usage::default(),
    }
}

/// Purpose: A factory that scripts the challenger to sign off and the designer to append a line.
/// Serves: the e2e test.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: the test.
/// Down: `ScriptedModel`, `ToolCallRequest`.
/// Verify: `cargo test -p loong-challenge --test e2e`.
fn scripted_factory() -> loong_kernel::turn::ModelFactory {
    Arc::new(move |name: &str| {
        let responses = if name == "designer" {
            vec![
                calls(ToolCallRequest {
                    call_id: "w1".to_string(),
                    tool: "write_file".to_string(),
                    args: serde_json::json!({
                        "path": "design.md",
                        "content": "# Doc\n\nbody\n\nAdded by the designer.\n"
                    }),
                }),
                calls(ToolCallRequest {
                    call_id: "w2".to_string(),
                    tool: "finish".to_string(),
                    args: serde_json::json!({ "summary": "Appended a line.", "open_items": [] }),
                }),
            ]
        } else {
            vec![calls(ToolCallRequest {
                call_id: "c1".to_string(),
                tool: "finish".to_string(),
                args: serde_json::json!({
                    "summary": "Solid.\ncompleteness: 9/10\nREADY TO CLOSE",
                    "open_items": []
                }),
            })]
        };
        Ok(Box::new(ScriptedModel::new(responses)) as Box<dyn Model>)
    })
}

/// Purpose: A store and a driver factory over it.
/// Contract: the factory builds a `Driver` whose children are scripted.
fn fixture() -> (
    tempfile::TempDir,
    Arc<Store>,
    loong_challenge::web::DriverFactory,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join(".loongagent-challenge")).unwrap());
    let factory = scripted_factory();
    let driver: loong_challenge::web::DriverFactory =
        Arc::new(move |session, level| Driver::new(session.clone(), level, Some(factory.clone())));
    (dir, store, driver)
}

/// Purpose: one full round runs challenger then designer and lands awaiting the human.
#[test]
fn one_full_round() {
    let (_t, store, driver_factory) = fixture();
    let session = store
        .create(Source::Paste("# Doc\n\nbody\n".to_string()))
        .unwrap();
    assert_eq!(session.meta.status, Status::Pending);

    // The driver path the web worker uses: run the challenger, then the designer.
    let mut driver = driver_factory(&store.get(&session.meta.id).unwrap(), Level::Medium).unwrap();
    let challenge = driver.run_challenger(None).unwrap();
    assert_eq!(challenge.score, Some(9));
    assert!(challenge.signed_off);
    store
        .update_status(&session.meta.id, Status::AwaitingHuman)
        .unwrap();

    let text = {
        let mut t = challenge.summary.clone();
        for item in &challenge.open_items {
            t.push_str(&format!("\n- {item}"));
        }
        t
    };
    let design = driver.run_designer(&text).unwrap();
    assert!(
        design.diff.contains("+Added by the designer."),
        "{}",
        design.diff
    );

    // The round artifacts landed.
    let challenge_json = session.dir.join("rounds/1-challenge.json");
    let design_diff = session.dir.join("rounds/1-design.diff");
    assert!(
        challenge_json.exists(),
        "challenge artifact must be written"
    );
    assert!(design_diff.exists(), "design diff must be written");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&challenge_json).unwrap()).unwrap();
    assert_eq!(saved["round"], 1);
    assert_eq!(saved["score"], 9);
    assert_eq!(saved["signed_off"], true);

    // design.md was actually rewritten by the designer's tool call.
    let design_md = std::fs::read_to_string(session.dir.join("design.md")).unwrap();
    assert!(design_md.contains("Added by the designer."), "{design_md}");

    // original.md is untouched.
    let original = std::fs::read_to_string(session.dir.join("original.md")).unwrap();
    assert_eq!(original, "# Doc\n\nbody\n");

    // The event log recorded both halves.
    let log = std::fs::read_to_string(session.dir.join("events.jsonl")).unwrap();
    assert!(log.contains("\"kind\":\"challenge\""), "{log}");
    assert!(log.contains("\"kind\":\"design\""), "{log}");
}

/// Purpose: the AppState shape the web layer serves is constructible around the fixture.
#[test]
fn app_state_constructs() {
    let (_t, store, driver_factory) = fixture();
    let state = AppState {
        store,
        driver: driver_factory,
        level: Level::Medium,
        max_rounds: 20,
        auth: None,
        channels: Arc::new(Mutex::new(HashMap::new())),
    };
    assert_eq!(state.max_rounds, 20);
}
