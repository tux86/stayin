//! The binary, end to end, against the built-in demo world: no network, no
//! real `~/.aws`, nothing left behind but a directory under the temp dir.

use std::process::{Command, Output, Stdio};

fn stayin(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stayin"))
        .args(args)
        .env("STAYIN_DEMO", "1")
        // Leftovers from the caller's shell must not leak into what is tested.
        .env_remove("AWS_PROFILE")
        .stdin(Stdio::null())
        .output()
        .expect("the stayin binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn version_and_help_need_nothing() {
    let version = stayin(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        stdout(&version).trim(),
        format!("stayin {}", env!("CARGO_PKG_VERSION"))
    );

    let help = stayin(&["--help"]);
    assert!(stdout(&help).contains("stayin run <session> -- <cmd>"));
}

#[test]
fn update_in_demo_mode_stays_offline_and_finds_nothing_newer() {
    let output = stayin(&["update"]);
    assert!(output.status.success());
    assert_eq!(
        stdout(&output).trim(),
        format!("stayin {} is the latest version", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn the_service_is_never_touched_in_demo_mode() {
    for action in ["install", "status", "uninstall"] {
        let output = stayin(&["service", action]);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).is_empty());
        assert!(stderr(&output).contains("not available in demo mode"));
    }
}

#[test]
fn an_unknown_command_explains_itself_on_stderr() {
    let output = stayin(&["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).starts_with("unknown command: frobnicate"));
    assert!(stderr(&output).contains("Usage:"));
}

#[test]
fn ls_lists_every_session_with_its_state() {
    let output = stayin(&["ls"]);
    assert!(output.status.success());
    let text = stdout(&output);
    assert_eq!(text.lines().count(), 7, "{text}");
    assert!(
        text.lines()
            .any(|l| l.starts_with("⟳ acme-dev") && l.contains("valid")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("  data-platform") && l.contains("needs-login")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.contains("acme-prod-admin") && l.contains("needs-code")),
        "{text}"
    );
}

#[test]
fn ls_json_is_machine_readable() {
    let output = stayin(&["ls", "--json"]);
    let rows: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");
    assert_eq!(rows.as_array().map(Vec::len), Some(7));
    assert_eq!(rows[0]["id"], "aws:acme-dev");
    assert_eq!(rows[0]["kept"], true);
    assert_eq!(rows[2]["status"], "expired");
}

#[test]
fn env_prints_export_lines_and_nothing_else_on_stdout() {
    let output = stayin(&["env", "acme-dev"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].starts_with("export AWS_ACCESS_KEY_ID="));
    assert!(lines[1].starts_with("export AWS_SECRET_ACCESS_KEY="));
    assert!(lines[2].starts_with("export AWS_SESSION_TOKEN="));
}

#[test]
fn env_json_is_the_credential_process_payload() {
    // An expired session is fetched on demand, with no prompt.
    let output = stayin(&["env", "acme-prod-readonly", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let payload: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");
    assert_eq!(payload["Version"], 1);
    assert!(payload["AccessKeyId"].is_string());
    assert!(payload["SessionToken"].is_string());
    assert!(
        payload["Expiration"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z'))
    );
}

#[test]
fn with_no_terminal_a_session_needing_a_human_fails_and_says_how_to_fix_it() {
    for (session, what) in [
        ("data-platform", "login required"),
        ("acme-prod-admin", "MFA code required"),
    ] {
        let output = stayin(&["env", session, "--json"]);
        assert_eq!(output.status.code(), Some(1));
        // Nothing on stdout: a helper that prints half an answer breaks its caller.
        assert!(stdout(&output).is_empty());
        let message = stderr(&output);
        assert!(message.contains(what), "{message}");
        assert!(
            message.contains(&format!("run `stayin login {session}` in a terminal first")),
            "{message}"
        );
    }
}

#[test]
fn run_gives_the_command_the_credentials_and_its_own_exit_code() {
    let output = stayin(&[
        "run",
        "acme-dev",
        "--",
        "sh",
        "-c",
        "echo $AWS_ACCESS_KEY_ID:$AWS_REGION:${AWS_PROFILE-unset}; exit 7",
    ]);
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(stdout(&output).trim(), "ASIADEMOEXAMPLE:eu-west-1:unset");
}

#[test]
fn run_drops_a_stale_profile_from_the_inherited_environment() {
    let output = Command::new(env!("CARGO_BIN_EXE_stayin"))
        .args([
            "run",
            "acme-dev",
            "--",
            "sh",
            "-c",
            "echo ${AWS_PROFILE-unset}:${AWS_SECURITY_TOKEN-unset}:$KEEP_ME",
        ])
        .env("STAYIN_DEMO", "1")
        .env("AWS_PROFILE", "stale")
        .env("AWS_SECURITY_TOKEN", "stale")
        .env("KEEP_ME", "kept")
        .stdin(Stdio::null())
        .output()
        .expect("the stayin binary runs");
    assert_eq!(stdout(&output).trim(), "unset:unset:kept");
}

#[test]
fn run_reports_a_command_that_does_not_exist() {
    let output = stayin(&["run", "acme-dev", "--", "definitely-not-a-command-stayin"]);
    assert_eq!(output.status.code(), Some(127));
    assert!(stderr(&output).contains("cannot run definitely-not-a-command-stayin"));
}

#[test]
fn login_renews_a_session_and_reports_how_long_it_is_good_for() {
    let output = stayin(&["login", "acme-prod-readonly"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("✓ acme-prod-readonly · valid for 59m"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn login_without_a_name_renews_everything_kept_alive() {
    let output = stayin(&["login"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("✓ acme-dev ·") && text.contains("✓ acme-staging ·"),
        "{text}"
    );
}

#[test]
fn unknown_sessions_are_named() {
    for args in [
        &["env", "nope"][..],
        &["login", "nope"],
        &["keep", "nope"],
        &["run", "nope", "--", "true"],
    ] {
        let output = stayin(args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).contains("unknown session: nope"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn the_dashboard_refuses_to_start_without_a_terminal() {
    let output = stayin(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("needs a terminal"));
}

#[test]
fn use_prints_shell_lines_that_select_the_session() {
    let output = stayin(&["use", "acme-dev"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let lines = stdout(&output);
    assert!(lines.starts_with("unset "), "{lines}");
    assert!(lines.contains("export AWS_PROFILE=acme-dev"), "{lines}");
    // No secret reaches the shell: the profile is named, not copied.
    assert!(!lines.contains("AWS_SECRET_ACCESS_KEY="), "{lines}");
    assert!(stderr(&output).contains("Now using acme-dev"));
}

#[test]
fn use_fails_without_output_when_the_session_needs_a_human() {
    let output = stayin(&["use", "data-platform"]);
    assert!(!output.status.success());
    assert!(stdout(&output).is_empty());
}

/// The hook, in a real shell: `use` changes the shell's own environment, a
/// failed `use` changes nothing, and other commands pass straight through.
#[test]
fn the_shell_hook_switches_the_session_of_the_shell_itself() {
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_stayin"));
    let script = r#"
        eval "$(stayin init bash)"
        export AWS_SESSION_TOKEN=stale
        stayin use acme-dev 2>/dev/null || exit 1
        echo "profile=$AWS_PROFILE token=${AWS_SESSION_TOKEN-unset}"
        stayin use nope 2>/dev/null; echo "failed=$? profile=$AWS_PROFILE"
        stayin --version
    "#;
    let path = format!(
        "{}:{}",
        binary.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = Command::new("bash")
        .args(["-c", script])
        .env("PATH", path)
        .env("STAYIN_DEMO", "1")
        .env_remove("AWS_PROFILE")
        .stdin(Stdio::null())
        .output()
        .expect("bash runs");
    let lines: Vec<String> = stdout(&output).lines().map(str::to_string).collect();
    assert_eq!(
        lines[0],
        "profile=acme-dev token=unset",
        "{}",
        stderr(&output)
    );
    assert_eq!(lines[1], "failed=1 profile=acme-dev");
    assert!(lines[2].starts_with("stayin "));
}
