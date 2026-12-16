use std::io::{IsTerminal, stderr, stdout};
use std::path::PathBuf;
use std::process::ExitCode;

use stayin::app::{self, App};
use stayin::cli::args::{self, Command, ServiceAction};
use stayin::cli::commands;
use stayin::service::{self, Manager, Service, State};
use stayin::update;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = match args::parse(&arguments) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n\n{}", args::HELP);
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Version => println!("stayin {}", env!("CARGO_PKG_VERSION")),
        Command::Help => print!("{}", args::HELP),
        Command::Init { .. } => print!("{}", args::SHELL_HOOK),
        Command::Update { check } => {
            return ExitCode::from(u8::try_from(self_update(check)).unwrap_or(1));
        }
        command => return ExitCode::from(u8::try_from(run(command)).unwrap_or(1)),
    }
    ExitCode::SUCCESS
}

/// Needs no provider and no settings: it only replaces this binary.
fn self_update(check: bool) -> i32 {
    let exe = match std::env::current_exe().and_then(|exe| exe.canonicalize()) {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("stayin update: cannot tell where stayin is installed: {error}");
            return 1;
        }
    };
    let releases: Box<dyn update::Releases> = if app::demo_mode() {
        Box::new(update::NoNewRelease)
    } else {
        Box::new(update::GitHub::new())
    };
    let outcome = update::run(
        releases.as_ref(),
        env!("CARGO_PKG_VERSION"),
        update::target(),
        &exe,
        check,
        &mut stdout(),
        &mut stderr(),
    );
    // A background service would go on running the binary it started with.
    if outcome == update::Outcome::Updated
        && let Some(service) = this_service(&service::RealSystem)
        && service.installed()
    {
        match service.restart() {
            Ok(()) => println!("Restarted the background service on the new version"),
            Err(error) => eprintln!(
                "stayin update: the background service still runs the old version ({error}). Restart it with: stayin service install"
            ),
        }
    }
    outcome.code()
}

/// The service for this user on this system, or `None` where stayin knows no
/// service manager. The environment is read here, at the entry point.
fn this_service(system: &dyn service::System) -> Option<Service<'_>> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    Some(Service {
        manager: Manager::current()?,
        home,
        config,
        system,
    })
}

fn service_command(app: &App, action: ServiceAction) -> i32 {
    // The demo touches nothing real, and a service is as real as it gets.
    if app::demo_mode() {
        eprintln!("stayin service: not available in demo mode");
        return 1;
    }
    let system = service::RealSystem;
    let Some(service) = this_service(&system) else {
        eprintln!(
            "stayin service: needs systemd (Linux) or launchd (macOS). Elsewhere, run `stayin watch` in a terminal you keep open."
        );
        return 1;
    };
    let result = match action {
        ServiceAction::Install => std::env::current_exe()
            .and_then(|exe| exe.canonicalize())
            .map_err(|error| format!("cannot tell where stayin is installed: {error}"))
            .and_then(|exe| service.install(&exe)),
        ServiceAction::Uninstall => service.uninstall(),
        ServiceAction::Status => {
            let settings = app.store.load();
            let waiting: Vec<String> = app
                .keeper
                .snapshot(&settings, jiff::Timestamp::now())
                .iter()
                .filter(|session| session.kept && session.status.needs_attention())
                .map(|session| format!("{} ({})", session.id.name, session.status.label()))
                .collect();
            let (state, message) = service.status(&settings.keep, &waiting);
            println!("{message}");
            return i32::from(state != State::Running);
        }
    };
    match result {
        Ok(message) => {
            println!("{message}");
            0
        }
        Err(error) => {
            eprintln!("stayin service: {error}");
            1
        }
    }
}

/// Everything that needs the providers and the settings.
fn run(command: Command) -> i32 {
    let app = match App::from_env() {
        Ok(app) => app,
        Err(error) => {
            eprintln!("stayin: could not start: {error}");
            return 1;
        }
    };
    let (mut out, mut err) = (stdout(), stderr());
    match command {
        Command::Version | Command::Help | Command::Init { .. } | Command::Update { .. } => 0,
        Command::Dashboard => match stayin::tui::run(app) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("stayin: the dashboard needs a terminal: {error}");
                1
            }
        },
        Command::List { json } => commands::list(&app, json, &mut out),
        Command::Login { session } => commands::login(&app, session.as_deref(), &mut out, &mut err),
        Command::Env { session, json } => commands::env(&app, &session, json, &mut out, &mut err),
        Command::Run { session, command } => commands::run(app, &session, &command, &mut err),
        Command::Keep { session, keep } => commands::keep(&app, &session, keep, &mut out, &mut err),
        Command::Use { session } => {
            let captured = !out.is_terminal();
            commands::use_session(&app, &session, captured, &mut out, &mut err)
        }
        Command::Watch { wait } => commands::watch(&app, wait, &mut out, &mut err),
        Command::Service { action } => service_command(&app, action),
    }
}
