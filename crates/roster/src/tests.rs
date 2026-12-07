//! Purpose: The roster format's tests — one declaration, one roster, one loader at a time.
//!
//! # Contract
//! - **Serves:** the behavior `docs/design/multi-agent.md` §1-§2 describes; target is the
//!   crate's own unit suite, named by `crates/roster/src/lib.rs`.
//! - **Design:** `docs/design/multi-agent.md` §1-§2.
//! - **Upstream:** `crates/kernel/src/turn/agent.rs` relies on this crate refusing a bad roster.
//! - **Downstream:** nothing — a test target only.
//! - **Verify:** `cargo test -p loong-roster`
//!
//! Every test here asserts a refusal as often as an acceptance, because a format
//! that accepts a typo is the failure this crate exists to prevent.

use super::*;
use std::path::PathBuf;

/// Purpose: A declaration that is valid, with fields a test can override.
/// Contract: `docs/design/multi-agent.md` §1; test scaffolding only.
fn good(text_extra: &str) -> String {
    format!(
        "---\nversion: 1\nname: critic\ndescription: Finds what does not hold up\ntools: [read_file, grep]\n{text_extra}---\nYou find what does not hold up in the document named in the task.\n"
    )
}

/// Purpose: The origin label a test reports errors under.
/// Contract: `docs/design/multi-agent.md` §1; test scaffolding only.
fn origin() -> &'static str {
    "<test>"
}

/// Purpose: Every error message joined, so a test can name what it expects.
/// Contract: `docs/design/multi-agent.md` §1; test scaffolding only.
fn messages(errors: &[Error]) -> String {
    errors
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Purpose: A validated declaration, or a panic carrying why it was refused.
/// Contract: `docs/design/multi-agent.md` §1; test scaffolding only.
fn parse(text: &str) -> Declaration {
    match validate::declaration(text, origin()) {
        Ok(d) => d,
        Err(e) => panic!("expected a valid declaration, got {}", messages(&e)),
    }
}

/// Purpose: Two declarations that may message each other.
/// Contract: `docs/design/multi-agent.md` §1; test scaffolding only.
fn symmetric_pair() -> Vec<Declaration> {
    let a = parse(&good("may_message: [writer, main]\n"));
    let b = parse(
        "---\nversion: 1\nname: writer\ndescription: Rewrites what does not hold up\ntools: [read_file, edit]\nknowledge: [docs/]\nmay_message: [critic, main]\n---\nYou rewrite the document.\n",
    );
    vec![a, b]
}

/// Purpose: A good declaration parses, with every field where the format says.
#[test]
fn a_good_declaration_parses() {
    let d = parse(&good("knowledge: [docs/, README.md]\nmodel: strong\nlimits: { tokens: 40000, steps: 20 }\nmay_message: [main]\n"));
    assert_eq!(d.version, FORMAT_VERSION);
    assert_eq!(d.name, "critic");
    assert_eq!(d.description, "Finds what does not hold up");
    assert_eq!(d.tools, vec!["read_file".to_string(), "grep".to_string()]);
    assert_eq!(
        d.knowledge,
        vec![PathBuf::from("docs/"), PathBuf::from("README.md")]
    );
    assert_eq!(d.model.as_deref(), Some("strong"));
    assert_eq!(d.limits.tokens, Some(40000));
    assert_eq!(d.limits.steps, Some(20));
    assert_eq!(d.limits.messages, None);
    assert_eq!(d.may_message, vec!["main".to_string()]);
    assert!(d.body.contains("does not hold up"), "body: {:?}", d.body);
}

/// Purpose: An unknown key is refused, and the error names the key.
#[test]
fn an_unknown_key_is_named_in_the_error() {
    let errors = validate::declaration(&good("tool: [read_file]\n"), origin())
        .expect_err("an unknown key must be refused");
    let text = messages(&errors);
    assert!(text.contains("tool"), "want the key named, got {text}");
}

/// Purpose: A missing description is refused, and the error names the field.
#[test]
fn a_missing_description_is_refused() {
    let text = "---\nversion: 1\nname: critic\ntools: [read_file]\n---\nbody\n";
    let text_errors = messages(&validate::declaration(text, origin()).expect_err("no description"));
    assert!(
        text_errors.contains("description"),
        "want the field named, got {text_errors}"
    );
}

/// Purpose: A body is required: an agent with no instruction cannot be told what done means.
#[test]
fn an_empty_body_is_refused() {
    let text = "---\nversion: 1\nname: critic\ndescription: x\ntools: [read_file]\n---\n\n";
    let text_errors = messages(&validate::declaration(text, origin()).expect_err("empty body"));
    assert!(
        text_errors.contains("body"),
        "want the field named, got {text_errors}"
    );
}

/// Purpose: `main` is not a member, and the refusal says why.
#[test]
fn declaring_main_is_refused() {
    let text = good("").replace("name: critic", "name: main");
    let text_errors = messages(&validate::declaration(&text, origin()).expect_err("main"));
    assert!(
        text_errors.contains("main"),
        "want main named, got {text_errors}"
    );
}

/// Purpose: A name with characters that cannot be addressed is refused.
#[test]
fn a_bad_name_is_refused() {
    let text = good("").replace("name: critic", "name: Critic Two");
    let text_errors = messages(&validate::declaration(&text, origin()).expect_err("bad name"));
    assert!(text_errors.contains("name"), "got {text_errors}");
}

/// Purpose: A zero cap is refused: a cap of nothing is a spawn that cannot run.
#[test]
fn a_zero_cap_is_refused() {
    let text = good("limits: { steps: 0 }\n");
    let text_errors = messages(&validate::declaration(&text, origin()).expect_err("zero cap"));
    assert!(text_errors.contains("steps"), "got {text_errors}");
}

/// Purpose: An unknown format version is refused rather than guessed at.
#[test]
fn an_unknown_version_is_refused() {
    let text = good("").replace("version: 1", "version: 99");
    let text_errors = messages(&validate::declaration(&text, origin()).expect_err("version"));
    assert!(text_errors.contains("version"), "got {text_errors}");
}

/// Purpose: A message edge to itself is refused.
#[test]
fn an_edge_to_itself_is_refused() {
    let text = good("may_message: [critic, main]\n");
    let text_errors = messages(&validate::declaration(&text, origin()).expect_err("self edge"));
    assert!(text_errors.contains("critic"), "got {text_errors}");
}

/// Purpose: A duplicate frontmatter key is refused rather than silently overwritten.
#[test]
fn a_duplicate_key_is_refused() {
    let text = good("name: critic2\n");
    let text_errors = messages(&validate::declaration(&text, origin()).expect_err("duplicate"));
    assert!(text_errors.contains("name"), "got {text_errors}");
}

/// Purpose: Two agents whose edges agree pass the roster check.
#[test]
fn a_symmetric_pair_passes() {
    let mut roster = Roster {
        id: String::new(),
        declarations: symmetric_pair(),
        sources: vec![],
        fingerprint: String::new(),
    };
    if let Err(e) = validate::roster(&mut roster) {
        panic!("expected a valid roster, got {}", messages(&e));
    }
}

/// Purpose: A one-way edge fails, naming both agents, because a broadcast is not a conversation.
#[test]
fn a_one_way_edge_names_both_agents() {
    let mut roster = Roster {
        id: String::new(),
        declarations: symmetric_pair(),
        sources: vec![],
        fingerprint: String::new(),
    };
    roster.declarations[1].may_message = vec!["main".to_string()];
    let errors = validate::roster(&mut roster).expect_err("a one-way edge must be refused");
    let text = messages(&errors);
    assert!(
        text.contains("critic") && text.contains("writer"),
        "got {text}"
    );
}

/// Purpose: An edge to a name that was never declared is refused.
#[test]
fn an_edge_to_an_undeclared_name_is_refused() {
    let mut roster = Roster {
        id: String::new(),
        declarations: symmetric_pair(),
        sources: vec![],
        fingerprint: String::new(),
    };
    roster.declarations[0].may_message = vec!["main".to_string(), "ghost".to_string()];
    let errors = validate::roster(&mut roster).expect_err("an undeclared peer must be refused");
    assert!(
        messages(&errors).contains("ghost"),
        "got {}",
        messages(&errors)
    );
}

/// Purpose: Two declarations with one name are refused, so a spawn is never ambiguous.
#[test]
fn a_duplicate_name_is_refused() {
    let one = parse(&good("may_message: [main]\n"));
    let two = one.clone();
    let mut roster = Roster {
        id: String::new(),
        declarations: vec![one, two],
        sources: vec![],
        fingerprint: String::new(),
    };
    let errors = validate::roster(&mut roster).expect_err("a duplicate name must be refused");
    assert!(
        messages(&errors).contains("critic"),
        "got {}",
        messages(&errors)
    );
}

/// Purpose: A roster's declarations come out sorted by name, whatever order they were read in.
#[test]
fn a_roster_is_sorted_by_name() {
    let a = parse(&good("may_message: [writer, main]\n"));
    let b = parse(
        "---\nversion: 1\nname: writer\ndescription: w\ntools: [read_file]\nmay_message: [critic, main]\n---\nw\n",
    );
    let roster = source::materialize(vec![b, a], vec![Source::Inline])
        .expect("a symmetric pair should materialize");
    assert_eq!(roster.names(), vec!["critic", "writer"]);
}

/// Purpose: The fingerprint follows the content, not the order the files were read in.
#[test]
fn the_fingerprint_ignores_file_order() {
    let a = parse(&good("may_message: [writer, main]\n"));
    let b = parse(
        "---\nversion: 1\nname: writer\ndescription: w\ntools: [read_file]\nmay_message: [critic, main]\n---\nw\n",
    );
    let one = source::materialize(vec![a.clone(), b.clone()], vec![Source::Inline])
        .expect("materializes");
    let two = source::materialize(vec![b, a], vec![Source::Inline]).expect("materializes");
    assert_eq!(one.fingerprint, two.fingerprint);
    assert_eq!(one.id, two.id);
}

/// Purpose: The fingerprint changes when a body changes, so an approval does not carry over.
#[test]
fn the_fingerprint_follows_the_body() {
    let a = parse(&good("may_message: [main]\n"));
    let mut b = a.clone();
    b.body.push_str("\nAnd then stop.\n");
    let one = source::materialize(vec![a], vec![Source::Inline]).expect("materializes");
    let two = source::materialize(vec![b], vec![Source::Inline]).expect("materializes");
    assert_ne!(one.fingerprint, two.fingerprint);
}

/// Purpose: A roster lists its names, and refuses a name it does not hold.
#[test]
fn get_and_names_agree() {
    let roster = source::materialize(symmetric_pair(), vec![Source::Inline]).expect("materializes");
    assert_eq!(roster.names(), vec!["critic", "writer"]);
    assert!(roster.get("critic").is_some());
    assert!(roster.get("ghost").is_none());
}

/// Purpose: `writes` is true exactly when the tool list holds something that can write.
#[test]
fn writes_is_derived_from_the_tools() {
    let reader = parse(&good("may_message: [main]\n"));
    assert!(!Roster::writes(&reader), "read_file and grep do not write");

    let writer =
        parse("---\nversion: 1\nname: writer\ndescription: w\ntools: [read_file, edit]\n---\nw\n");
    assert!(Roster::writes(&writer), "edit writes");

    let shell = parse("---\nversion: 1\nname: runner\ndescription: r\ntools: [shell]\n---\nr\n");
    assert!(Roster::writes(&shell), "shell can write anything");

    let unknown = parse("---\nversion: 1\nname: odd\ndescription: o\ntools: [mcp__x__y]\n---\no\n");
    assert!(
        Roster::writes(&unknown),
        "an unknown tool is treated as a writer"
    );
}

/// Purpose: A directory loads one declaration per file, and a higher layer replaces by name.
#[test]
fn a_directory_layer_replaces_a_lower_one() {
    let root = std::env::temp_dir().join(format!("roster-{}", std::process::id()));
    let low = root.join("low");
    let high = root.join("high");
    std::fs::create_dir_all(&low).expect("temp dir");
    std::fs::create_dir_all(&high).expect("temp dir");
    std::fs::write(
        low.join("critic.md"),
        "---\nversion: 1\nname: critic\ndescription: from low\ntools: [read_file]\nmay_message: [main]\n---\nlow\n",
    )
    .expect("write");
    std::fs::write(
        high.join("critic.md"),
        "---\nversion: 1\nname: critic\ndescription: from high\ntools: [read_file]\nmay_message: [main]\n---\nhigh\n",
    )
    .expect("write");

    let roster = source::load_roots(&[
        (low.clone(), Source::Workspace(low.clone())),
        (high.clone(), Source::Extra(high.clone())),
    ])
    .expect("a replacing layer is legal");
    assert_eq!(roster.declarations.len(), 1);
    assert_eq!(
        roster.get("critic").map(|d| d.description.as_str()),
        Some("from high")
    );
    assert_eq!(roster.sources.len(), 2, "the layers it read are recorded");

    std::fs::remove_dir_all(&root).ok();
}

/// Purpose: A source's label says where it came from, so the log can say what a run was declared by.
#[test]
fn source_labels_are_readable() {
    assert_eq!(Source::Inline.label(), "inline");
    assert_eq!(Source::Stdin.label(), "stdin");
    assert_eq!(Source::Generated.label(), "generated");
    assert_eq!(
        Source::Workspace(PathBuf::from("agents")).label(),
        "workspace:agents"
    );
}
