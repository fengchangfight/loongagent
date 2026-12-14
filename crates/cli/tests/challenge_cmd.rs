//! Purpose: The `challenge` subcommand surface: argument parsing and help output.
//!
//! # Contract
//! - **Serves:** the debate-driven document-enhancement CLI entry the design describes.
//! - **Design:** `docs/design/challenge.md`.
//! - **Upstream:** runs `loongagent challenge`; nothing imports this file.
//! - **Downstream:** `common::isolated_command`.
//! - **Verify:** `cargo test -p loongagent --test challenge_cmd`

mod common;

/// Purpose: `challenge --help` lists the flags the design promises.
#[test]
fn challenge_help_lists_flags() {
    let output = common::isolated_command()
        .args(["challenge", "--help"])
        .output()
        .expect("the binary must run");
    assert!(output.status.success(), "challenge --help must exit 0");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for flag in ["--port", "--max-rounds", "--level", "--model"] {
        assert!(stdout.contains(flag), "help must show {flag}: {stdout}");
    }
}

/// Purpose: An unknown flag is a clear error, not a hang.
#[test]
fn unknown_flag_errors() {
    let output = common::isolated_command()
        .args(["challenge", "--nope"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "unknown flag must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown flag"), "{stderr}");
}

/// Purpose: A non-numeric `--port` is a clear error.
#[test]
fn invalid_port_errors() {
    let output = common::isolated_command()
        .args(["challenge", "--port", "abc"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "invalid port must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--port"), "{stderr}");
}

/// Purpose: A document that does not exist is a clear error naming the path.
#[test]
fn missing_document_errors() {
    let output = common::isolated_command()
        .args(["challenge", "missing-no-such-file.md"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "missing document must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing-no-such-file.md"),
        "error must name the path: {stderr}"
    );
}

/// Purpose: A document that is not markdown is a clear error.
#[test]
fn non_markdown_document_errors() {
    let dir = std::env::temp_dir().join(format!("challenge-cmd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let doc = dir.join("notes.txt");
    std::fs::write(&doc, "plain text, not markdown").unwrap();
    let output = common::isolated_command()
        .args(["challenge", doc.to_str().unwrap()])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "non-markdown document must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("markdown"),
        "error must say markdown: {stderr}"
    );
}
