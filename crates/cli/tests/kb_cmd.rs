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

/// Purpose: `kb --help` names the new lock flags and says where to bind.
#[test]
fn kb_help_lists_the_login_flags() {
    let output = common::isolated_command()
        .args(["kb", "--help"])
        .output()
        .expect("the binary must run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for flag in ["--user", "--password", "--host"] {
        assert!(stdout.contains(flag), "help must show {flag}: {stdout}");
    }
    assert!(
        stdout.contains("LOONG_KB_PASSWORD"),
        "help must mention the environment variable: {stdout}"
    );
}

/// Purpose: A user with no password is refused before the server can start.
///
/// A half-filled lock reads as a lock; the error must say which half is missing.
#[test]
fn user_without_password_is_refused() {
    let output = common::isolated_command()
        .env_remove("LOONG_KB_PASSWORD")
        .args(["kb", "--user", "feng"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "half a lock must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("password") || stderr.contains("--password"),
        "the error must name the missing half: {stderr}"
    );
}

/// Purpose: A password with no user is refused too.
#[test]
fn password_without_user_is_refused() {
    let output = common::isolated_command()
        .env_remove("LOONG_KB_PASSWORD")
        .args(["kb", "--password", "pw"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "half a lock must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--user"),
        "the error must name --user: {stderr}"
    );
}

/// Purpose: Binding a reachable address with no password is refused outright.
///
/// This is the mistake worth blocking: a public port with the notes open.
#[test]
fn a_public_host_without_a_password_is_refused() {
    let output = common::isolated_command()
        .env_remove("LOONG_KB_PASSWORD")
        .args(["kb", "--host", "0.0.0.0"])
        .output()
        .expect("the binary must run");
    assert!(!output.status.success(), "an open public port must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("password"),
        "the error must say a password is required: {stderr}"
    );
    assert!(
        stderr.contains("--user") || stderr.contains("LOONG_KB_PASSWORD"),
        "the error must say how to add one: {stderr}"
    );
}

/// Purpose: `LOONG_KB_PASSWORD` stands in for `--password`, which keeps the secret
/// out of `ps`.
///
/// Distinguished from the refusal by outcome: had the variable been ignored, the
/// run would die complaining about the missing password instead of serving.
#[test]
fn the_environment_variable_can_stand_in_for_the_password() {
    let mut child = common::isolated_command()
        .env("LOONG_KB_PASSWORD", "from-the-environment")
        .args(["kb", "--user", "feng", "--port", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the binary must run");

    // Give it enough time to either refuse or bind; both are fast.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let finished = child.try_wait().expect("wait").is_some();
    let _ = child.kill();
    let output = child.wait_with_output().expect("output");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !finished,
        "the KB must stay serving, not exit: it refused the credentials. stderr: {stderr}"
    );
    assert!(
        stderr.contains("login required"),
        "the guard must be on, and the log must say so: {stderr}"
    );
    assert!(
        !stderr.contains("needs a password"),
        "the environment variable must satisfy the password requirement: {stderr}"
    );
}
