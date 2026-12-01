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
    assert!(stdout.contains("--model"), "help must show --model: {stdout}");
    assert!(
        stdout.contains("--expand-model"),
        "help must show --expand-model: {stdout}"
    );
}
