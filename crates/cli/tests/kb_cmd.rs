//! Purpose: The `kb` subcommand surface: argument parsing and help output.
//!
//! # Contract
//! - **Serves:** the knowledge-base CLI entry the spec describes.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §3 and §8.
//! - **Upstream:** runs `loongagent kb`; nothing imports this file.
//! - **Downstream:** `common::isolated_command`.
//! - **Verify:** `cargo test -p loongagent --test kb_cmd`

mod common;

/// Purpose: `kb --help` lists the flags the spec promises.
#[test]
fn kb_help_lists_port_and_reindex() {
    let output = common::isolated_command()
        .args(["kb", "--help"])
        .output()
        .expect("the binary must run");
    assert!(output.status.success(), "kb --help must exit 0");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--port"), "help must show --port: {stdout}");
    assert!(
        stdout.contains("--reindex"),
        "help must show --reindex: {stdout}"
    );
    assert!(
        stdout.contains("--model"),
        "help must show --model: {stdout}"
    );
    assert!(
        stdout.contains("--expand-model"),
        "help must show --expand-model: {stdout}"
    );
}

/// Purpose: An unknown flag is a clear error, not a hang.
#[test]
fn unknown_flag_errors() {
    let output = common::isolated_command()
        .args(["kb", "--nope"])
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
        .args(["kb", "--port", "abc"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "invalid port must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--port"), "{stderr}");
}
