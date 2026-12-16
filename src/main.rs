use std::io::{IsTerminal, stderr, stdout};
use std::process::ExitCode;

use stayin::app::App;
use stayin::cli::args::{self, Command};
use stayin::cli::commands;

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
        command => return ExitCode::from(u8::try_from(run(command)).unwrap_or(1)),
    }
    ExitCode::SUCCESS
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
        Command::Version | Command::Help | Command::Init { .. } => 0,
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
        Command::Watch => commands::watch(&app, &mut out, &mut err),
    }
}
