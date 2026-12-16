//! The commands themselves. Each takes where to write, so its output is
//! testable, and returns the process exit code.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::json;

use super::obtain::{Prompts, TerminalPrompts, obtain};
use crate::app::App;
use crate::core::keeper::{Pass, resolve};
use crate::core::provider::{Material, Mode, Provider};
use crate::core::session::{KEPT_MARKER, Session, SessionId, Status};
use crate::core::settings::Settings;
use crate::core::timefmt::time_left;
use crate::os;

/// How often `watch` checks the kept sessions.
const WATCH_INTERVAL: Duration = Duration::from_secs(30);

/// A session's name as the user should type it: bare while only one provider
/// has sessions, `provider:name` once that would be ambiguous.
fn display_name(session: &Session, qualified: bool) -> String {
    if qualified {
        session.id.key()
    } else {
        session.id.name.clone()
    }
}

fn several_providers(sessions: &[Session]) -> bool {
    sessions
        .iter()
        .any(|s| s.id.provider != sessions[0].id.provider)
}

pub fn format_list(sessions: &[Session], now: Timestamp) -> String {
    if sessions.is_empty() {
        return "no sessions found — stayin reads the profiles in ~/.aws/config".to_string();
    }
    let qualified = several_providers(sessions);
    let names: Vec<String> = sessions
        .iter()
        .map(|s| display_name(s, qualified))
        .collect();
    let name_width = names
        .iter()
        .map(|n| n.chars().count())
        .max()
        .unwrap_or(0)
        .max(7);
    let status_width = sessions
        .iter()
        .map(|s| s.status.label().len())
        .max()
        .unwrap_or(0);

    sessions
        .iter()
        .zip(&names)
        .map(|(session, name)| {
            let marker = if session.kept { KEPT_MARKER } else { " " };
            let left = time_left(session.expires_at, now);
            format!(
                "{marker} {name:<name_width$}  {:<status_width$}  {left}",
                session.status.label()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn list_json(sessions: &[Session]) -> String {
    let rows: Vec<_> = sessions
        .iter()
        .map(|s| {
            json!({
                "id": s.id.key(),
                "provider": s.id.provider,
                "name": s.id.name,
                "kind": s.kind,
                "status": s.status.label(),
                // The offset is spelled out, as it always was: scripts read this.
                "expires_at": s.expires_at.map(|at| at.strftime("%Y-%m-%dT%H:%M:%S%.f+00:00").to_string()),
                "kept": s.kept,
                "scope": s.scope,
            })
        })
        .collect();
    serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".to_string())
}

pub fn list(app: &App, as_json: bool, out: &mut dyn Write) -> i32 {
    let now = Timestamp::now();
    let sessions = app.keeper.snapshot(&app.store.load(), now);
    let text = if as_json {
        list_json(&sessions)
    } else {
        format_list(&sessions, now)
    };
    let _ = writeln!(out, "{text}");
    0
}

/// The environment for a command run with a session's credentials: what it
/// inherited, minus anything stale the provider objects to, plus the fresh
/// credentials.
pub fn command_env(
    provider: &dyn Provider,
    material: &Material,
    inherited: impl Iterator<Item = (String, String)>,
) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = inherited
        .filter(|(name, _)| provider.inherits(name))
        .collect();
    env.extend(material.export.iter().cloned());
    env.extend(material.context.iter().cloned());
    env
}

/// The session a name stands for and the provider that owns it.
fn locate(app: &App, name: &str) -> Result<(SessionId, Arc<dyn Provider>), String> {
    let sessions = app.keeper.snapshot(&Settings::default(), Timestamp::now());
    let id = resolve(&sessions, name)?.id.clone();
    let provider = app
        .keeper
        .provider(&id.provider)
        .cloned()
        .ok_or_else(|| format!("unknown provider: {}", id.provider))?;
    Ok((id, provider))
}

/// Usable credentials for a named session, prompting on the terminal if a
/// login or a code is what stands in the way.
fn credentials(app: &App, name: &str, mode: Mode) -> Result<(Arc<dyn Provider>, Material), String> {
    let (id, provider) = locate(app, name)?;
    let mut prompts = TerminalPrompts {
        provider: Arc::clone(&provider),
    };
    let material = obtain_with(app, &id, mode, &mut prompts)?;
    Ok((provider, material))
}

fn obtain_with(
    app: &App,
    id: &SessionId,
    mode: Mode,
    prompts: &mut dyn Prompts,
) -> Result<Material, String> {
    obtain(
        &id.name,
        &mut |codes| app.keeper.acquire(id, mode, codes, Timestamp::now()),
        prompts,
    )
}

pub fn env(
    app: &App,
    name: &str,
    as_helper: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (provider, material) = match credentials(app, name, Mode::Ensure) {
        Ok(found) => found,
        Err(error) => return fail(err, &error),
    };
    let text = if as_helper {
        match provider.helper_output(&material) {
            Some(payload) => payload,
            None => {
                return fail(
                    err,
                    &format!(
                        "{name}: the {} provider has no --json format",
                        provider.id()
                    ),
                );
            }
        }
    } else {
        material.export_block()
    };
    let _ = writeln!(out, "{text}");
    0
}

/// Print the shell lines that make a session the current one. They are only
/// useful evaluated by the shell, so when nothing is capturing them, say how
/// to set that up instead of printing lines nobody will run.
pub fn use_session(
    app: &App,
    name: &str,
    captured: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if !captured {
        return fail(
            err,
            &format!(
                "`use` changes your shell, which needs a hook. Add this to ~/.zshrc or ~/.bashrc:\n  \
                 eval \"$(stayin init zsh)\"\nor, just this once:\n  eval \"$(stayin use {name})\""
            ),
        );
    }
    let (id, provider) = match locate(app, name) {
        Ok(found) => found,
        Err(error) => return fail(err, &error),
    };
    let Some(selection) = provider.selection(&id.name) else {
        return fail(
            err,
            &format!(
                "{name}: the {} provider has no current session to switch; use `stayin run` or `stayin env`",
                provider.id()
            ),
        );
    };
    let mut prompts = TerminalPrompts {
        provider: Arc::clone(&provider),
    };
    let material = match obtain_with(app, &id, Mode::Ensure, &mut prompts) {
        Ok(material) => material,
        Err(error) => return fail(err, &error),
    };
    let left = material
        .expires_at
        .map(|at| format!(", {} left", time_left(Some(at), Timestamp::now())))
        .unwrap_or_default();
    let _ = writeln!(err, "Now using {name}{left}");
    let _ = writeln!(out, "{}", selection.shell_block());
    0
}

/// Takes the app by value: the command replaces this process, so anything
/// the app holds (the demo's temporary directory) has to be released first.
pub fn run(app: App, name: &str, command: &[String], err: &mut dyn Write) -> i32 {
    let (provider, material) = match credentials(&app, name, Mode::Ensure) {
        Ok(found) => found,
        Err(error) => return fail(err, &error),
    };
    let (program, args) = command
        .split_first()
        .expect("the parser guarantees a command");
    let mut child = std::process::Command::new(program);
    child
        .args(args)
        .env_clear()
        .envs(command_env(provider.as_ref(), &material, std::env::vars()));
    drop(app);
    let error = launch(child);
    // 127 is what a shell returns for "command not found", which is the only
    // way launching realistically fails.
    let _ = writeln!(err, "stayin: cannot run {program}: {error}");
    127
}

/// Become the command. On Unix the process is replaced outright, so signals,
/// the terminal and the exit code are the command's own with nothing in
/// between. Returns only if the command could not be started.
#[cfg(unix)]
fn launch(mut command: std::process::Command) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    command.exec()
}

#[cfg(not(unix))]
fn launch(mut command: std::process::Command) -> std::io::Error {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => error,
    }
}

pub fn login(app: &App, name: Option<&str>, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let targets = match name {
        Some(name) => vec![name.to_string()],
        None => app.store.load().keep,
    };
    if targets.is_empty() {
        return fail(
            err,
            "no session named and none are kept alive — try `stayin login <session>`",
        );
    }

    let mut failed = false;
    for target in &targets {
        // Kept sessions are stored as `provider:name`; show the name people type.
        let label = locate(app, target)
            .map(|(id, _)| id.name)
            .unwrap_or_else(|_| target.clone());
        let target = &label;
        match credentials(app, target, Mode::Refresh) {
            Ok((_, material)) => {
                let _ = writeln!(
                    out,
                    "✓ {target} · valid for {}",
                    time_left(material.expires_at, Timestamp::now())
                );
            }
            Err(error) => {
                let _ = writeln!(err, "✗ {error}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

pub fn keep(app: &App, name: &str, keep: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let id = match locate(app, name) {
        Ok((id, _)) => id,
        // Dropping must work for a session that no longer exists, or a
        // deleted profile could never be removed from the list.
        Err(_) if !keep && app.store.load().keeps(name) => {
            return save_keep(app, name, name, false, out, err);
        }
        Err(error) => return fail(err, &error),
    };
    save_keep(app, &id.key(), &id.name, keep, out, err)
}

fn save_keep(
    app: &App,
    key: &str,
    label: &str,
    keep: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut settings = app.store.load();
    settings.set_keep(key, keep);
    if let Err(error) = app.store.save(&settings) {
        return fail(
            err,
            &format!("could not save {}: {error}", app.store.path().display()),
        );
    }
    let _ = if keep {
        writeln!(
            out,
            "{KEPT_MARKER} {label} is kept alive while the dashboard or `stayin watch` runs"
        )
    } else {
        writeln!(out, "{label} is no longer kept alive")
    };
    0
}

/// The lines one `watch` pass has to say. Failures are remembered so the same
/// error is printed once, not every thirty seconds.
pub fn watch_report(
    pass: &Pass,
    now: Timestamp,
    reported: &mut HashMap<SessionId, String>,
) -> Vec<String> {
    let mut lines = Vec::new();
    for id in &pass.renewed {
        reported.remove(id);
        let expires_at = pass
            .sessions
            .iter()
            .find(|s| &s.id == id)
            .and_then(|s| s.expires_at);
        lines.push(format!(
            "✓ renewed {} · valid for {}",
            id.name,
            time_left(expires_at, now)
        ));
    }
    for label in &pass.logins_due {
        lines.push(format!(
            "⚠ {label} needs a login — run: stayin login {label}"
        ));
    }
    for session in pass
        .sessions
        .iter()
        .filter(|s| s.kept && s.status == Status::Error)
    {
        let error = session.error.clone().unwrap_or_default();
        if reported.get(&session.id) != Some(&error) {
            lines.push(format!("✗ {}: {error}", session.id.name));
            reported.insert(session.id.clone(), error);
        }
    }
    lines
}

/// With `wait`, an empty keep list is not an error: a service started at
/// login has to stay up until `stayin keep` gives it something to do.
pub fn watch(app: &App, wait: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let kept = app.store.load().keep;
    if kept.is_empty() && !wait {
        return fail(
            err,
            "nothing to keep alive yet — run `stayin keep <session>` first",
        );
    }
    let _ = if kept.is_empty() {
        writeln!(
            out,
            "nothing to keep alive yet — waiting for `stayin keep <session>`"
        )
    } else {
        writeln!(out, "keeping {} alive — Ctrl-C to stop", kept.join(", "))
    };

    let mut reported = HashMap::new();
    loop {
        // Settings are read on every pass, so `stayin keep` in another
        // terminal takes effect without restarting this one.
        let settings = app.store.load();
        let now = Timestamp::now();
        let pass = app.keeper.tick(&settings, now);
        if settings.notifications {
            for label in &pass.logins_due {
                os::notify("stayin", &format!("{label} needs a login"));
            }
        }
        for line in watch_report(&pass, now, &mut reported) {
            let _ = writeln!(
                out,
                "{} {line}",
                jiff::ZonedDateTime::now().strftime("%H:%M:%S")
            );
        }
        let _ = out.flush();
        std::thread::sleep(WATCH_INTERVAL);
    }
}

fn fail(err: &mut dyn Write, message: &str) -> i32 {
    let _ = writeln!(err, "{message}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::session::Login;
    use crate::core::settings::SettingsStore;
    use crate::providers::aws::AwsProvider;
    use crate::providers::aws::paths::AwsPaths;
    use crate::providers::aws::testing::FakeApi;
    use jiff::SignedDuration;

    fn now() -> Timestamp {
        "2026-06-11T12:00:00Z".parse().unwrap()
    }

    fn session(
        provider: &str,
        name: &str,
        status: Status,
        minutes: Option<i64>,
        kept: bool,
    ) -> Session {
        Session {
            id: SessionId::new(provider, name),
            kind: "sso",
            status,
            expires_at: minutes.map(|m| now() + SignedDuration::from_mins(m)),
            login: Login::NotNeeded,
            scope: Some("111111111111".into()),
            facts: Vec::new(),
            error: None,
            kept,
        }
    }

    #[test]
    fn the_list_is_aligned_and_marks_kept_sessions() {
        let rows = [
            session("aws", "prod", Status::Valid, Some(60), true),
            session("aws", "staging-eu", Status::NeedsLogin, None, false),
        ];
        assert_eq!(
            format_list(&rows, now()),
            "⟳ prod        valid        1h 00m\n  staging-eu  needs-login  —"
        );
    }

    #[test]
    fn names_are_qualified_only_when_two_providers_have_sessions() {
        let rows = [
            session("aws", "prod", Status::Valid, None, false),
            session("gcp", "prod", Status::Valid, None, false),
        ];
        let text = format_list(&rows, now());
        assert!(text.contains("aws:prod") && text.contains("gcp:prod"));
    }

    #[test]
    fn an_empty_list_says_where_sessions_come_from() {
        assert!(format_list(&[], now()).contains("~/.aws/config"));
    }

    #[test]
    fn the_json_list_is_stable_for_scripts() {
        let parsed: serde_json::Value = serde_json::from_str(&list_json(&[session(
            "aws",
            "prod",
            Status::Valid,
            Some(60),
            true,
        )]))
        .unwrap();
        assert_eq!(parsed[0]["id"], "aws:prod");
        assert_eq!(parsed[0]["status"], "valid");
        assert_eq!(parsed[0]["kept"], true);
        assert_eq!(parsed[0]["expires_at"], "2026-06-11T13:00:00+00:00");
    }

    fn sandbox() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path().join("aws"));
        std::fs::create_dir_all(dir.path().join("aws")).unwrap();
        std::fs::write(
            &paths.config,
            "[profile dev]\nsso_start_url = https://acme.awsapps.com/start\nsso_account_id = 1\nsso_role_name = Dev\n",
        )
        .unwrap();
        let provider: Arc<dyn Provider> =
            Arc::new(AwsProvider::new(paths, Arc::new(FakeApi::default())));
        let store = SettingsStore::new(dir.path().join("config.toml"), None);
        (dir, App::new(vec![provider], store))
    }

    #[test]
    fn a_command_inherits_everything_but_stale_credentials() {
        let (_dir, app) = sandbox();
        let provider = app.keeper.provider("aws").unwrap();
        let material = Material {
            export: vec![("AWS_ACCESS_KEY_ID".into(), "NEW".into())],
            context: vec![("AWS_REGION".into(), "eu-west-3".into())],
            expires_at: None,
        };
        let inherited = [
            ("PATH", "/bin"),
            ("AWS_PROFILE", "old"),
            ("AWS_ACCESS_KEY_ID", "OLD"),
            ("AWS_SESSION_TOKEN", "old"),
            ("AWS_REGION", "us-east-1"),
        ];
        let env = command_env(
            provider.as_ref(),
            &material,
            inherited
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        assert_eq!(env["PATH"], "/bin");
        assert_eq!(env["AWS_ACCESS_KEY_ID"], "NEW");
        assert_eq!(env["AWS_REGION"], "eu-west-3");
        assert!(!env.contains_key("AWS_PROFILE") && !env.contains_key("AWS_SESSION_TOKEN"));
    }

    #[test]
    fn keep_and_drop_persist_and_reject_unknown_sessions() {
        let (_dir, app) = sandbox();
        let (mut out, mut err) = (Vec::new(), Vec::new());

        assert_eq!(keep(&app, "dev", true, &mut out, &mut err), 0);
        assert_eq!(app.store.load().keep, ["aws:dev"]);
        assert_eq!(keep(&app, "aws:dev", false, &mut out, &mut err), 0);
        assert!(app.store.load().keep.is_empty());

        assert_eq!(keep(&app, "nope", true, &mut out, &mut err), 1);
        assert_eq!(String::from_utf8(err).unwrap(), "unknown session: nope\n");
    }

    #[test]
    fn a_session_that_no_longer_exists_can_still_be_dropped() {
        let (_dir, app) = sandbox();
        let mut settings = Settings::default();
        settings.set_keep("aws:deleted", true);
        app.store.save(&settings).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(keep(&app, "aws:deleted", false, &mut out, &mut err), 0);
        assert!(app.store.load().keep.is_empty());
    }

    #[test]
    fn use_typed_without_the_hook_explains_the_hook_and_prints_no_shell_lines() {
        let (_dir, app) = sandbox();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(use_session(&app, "dev", false, &mut out, &mut err), 1);
        assert!(out.is_empty());
        let message = String::from_utf8(err).unwrap();
        assert!(message.contains("stayin init zsh"), "{message}");
        assert!(message.contains("eval \"$(stayin use dev)\""), "{message}");
    }

    #[test]
    fn env_for_a_session_needing_a_login_fails_cleanly_when_nobody_can_answer() {
        struct Nobody;
        impl Prompts for Nobody {
            fn interactive(&self) -> bool {
                false
            }
            fn login(&mut self, _: &crate::core::provider::LoginRequest) -> bool {
                unreachable!("never prompts without a terminal")
            }
            fn ask_code(&mut self, _: &crate::core::provider::CodeRequest) -> Option<String> {
                unreachable!("never prompts without a terminal")
            }
        }
        let (_dir, app) = sandbox();
        let error = obtain_with(
            &app,
            &SessionId::new("aws", "dev"),
            Mode::Ensure,
            &mut Nobody,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "login required for dev — run `stayin login dev` in a terminal first"
        );
    }

    #[test]
    fn watch_reports_renewals_logins_and_each_error_once() {
        let mut failing = session("aws", "broken", Status::Error, None, true);
        failing.error = Some("network unreachable".into());
        let pass = Pass {
            sessions: vec![
                session("aws", "prod", Status::Valid, Some(59), true),
                failing,
            ],
            renewed: vec![SessionId::new("aws", "prod")],
            logins_due: vec!["dev".into()],
        };
        let mut reported = HashMap::new();
        assert_eq!(
            watch_report(&pass, now(), &mut reported),
            [
                "✓ renewed prod · valid for 59m",
                "⚠ dev needs a login — run: stayin login dev",
                "✗ broken: network unreachable"
            ]
        );
        let quiet = Pass {
            sessions: pass.sessions.clone(),
            ..Pass::default()
        };
        assert!(watch_report(&quiet, now(), &mut reported).is_empty());
    }
}
