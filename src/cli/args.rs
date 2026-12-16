//! Command-line parsing. Small enough to do by hand, which keeps the binary
//! lean and the error messages ours.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Dashboard,
    List {
        json: bool,
    },
    Login {
        session: Option<String>,
    },
    Run {
        session: String,
        command: Vec<String>,
    },
    Env {
        session: String,
        json: bool,
    },
    Keep {
        session: String,
        keep: bool,
    },
    Watch {
        /// Stay up with nothing kept yet: what a service needs.
        wait: bool,
    },
    Service {
        action: ServiceAction,
    },
    Use {
        session: String,
    },
    Init {
        shell: String,
    },
    Update {
        check: bool,
    },
    Version,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Install,
    Status,
    Uninstall,
}

pub const HELP: &str = "\
stayin — keep your credentials alive

Usage:
  stayin                          open the dashboard
  stayin ls [--json]              list sessions and what each one needs
  stayin login [session]          sign in or renew now (all kept sessions if none is named)
  stayin run <session> -- <cmd>   run a command with the session's credentials
  stayin use <session>            make a session the current one in this shell (needs the hook below)
  stayin env <session>            print export lines, for eval \"$(stayin env <session>)\"
  stayin env <session> --json     print the credential_process payload
  stayin keep <session>           keep a session alive automatically
  stayin drop <session>           stop keeping it alive
  stayin watch                    keep sessions alive without the dashboard
  stayin service install          run `watch` in the background, from login on
  stayin service status           is it running, and what is waiting for you
  stayin service uninstall        stop it and remove it
  stayin init bash|zsh            print the shell hook that `stayin use` needs
  stayin update [--check]         install the latest release (--check only looks)
  stayin --version | --help

Examples:
  stayin run prod -- terraform plan
  eval \"$(stayin env prod)\"

  # let every AWS SDK and the AWS CLI fetch credentials themselves,
  # in ~/.aws/config:
  #   [profile prod-auto]
  #   credential_process = stayin env prod --json

Shell hook, once, in ~/.zshrc or ~/.bashrc:
  eval \"$(stayin init zsh)\"

Environment:
  STAYIN_DEMO=1   run against built-in sample data, fully offline
  STAYIN_DEBUG=1  print failed AWS calls (error names only, never tokens)
";

/// The shells `stayin init` has a hook for. They share one.
pub const SHELLS: &[&str] = &["bash", "zsh"];

/// A shell function in front of the binary. A program cannot change the
/// environment of the shell that started it, so `use` prints shell lines and
/// this evaluates them; every other command passes straight through.
pub const SHELL_HOOK: &str = "\
stayin() {
  if [ \"$1\" = use ]; then
    __stayin_lines=\"$(command stayin \"$@\")\" || return
    eval \"$__stayin_lines\"
    unset __stayin_lines
  else
    command stayin \"$@\"
  fi
}
";

pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else {
        return Ok(Command::Dashboard);
    };
    match command.as_str() {
        "--version" | "-V" | "-v" | "version" => Ok(Command::Version),
        "--help" | "-h" | "help" => Ok(Command::Help),
        "ls" | "list" | "status" => {
            let (flags, positional) = split_flags(rest, &["--json"])?;
            no_more("ls", &positional)?;
            Ok(Command::List {
                json: flags.contains(&"--json"),
            })
        }
        "login" | "refresh" => {
            let (_, mut positional) = split_flags(rest, &[])?;
            let session = (!positional.is_empty()).then(|| positional.remove(0));
            no_more("login", &positional)?;
            Ok(Command::Login { session })
        }
        "env" | "export" => {
            let (flags, mut positional) = split_flags(rest, &["--json"])?;
            if positional.is_empty() {
                return Err("env needs a session name".to_string());
            }
            let session = positional.remove(0);
            no_more("env", &positional)?;
            Ok(Command::Env {
                session,
                json: flags.contains(&"--json"),
            })
        }
        "run" | "exec" => parse_run(rest),
        "keep" | "drop" => {
            let (_, mut positional) = split_flags(rest, &[])?;
            if positional.is_empty() {
                return Err(format!("{command} needs a session name"));
            }
            let session = positional.remove(0);
            no_more(command, &positional)?;
            Ok(Command::Keep {
                session,
                keep: command == "keep",
            })
        }
        "use" => {
            let (_, mut positional) = split_flags(rest, &[])?;
            if positional.is_empty() {
                return Err("use needs a session name".to_string());
            }
            let session = positional.remove(0);
            no_more("use", &positional)?;
            Ok(Command::Use { session })
        }
        "init" => match rest {
            [shell] if SHELLS.contains(&shell.as_str()) => Ok(Command::Init {
                shell: shell.clone(),
            }),
            _ => Err(format!("init needs a shell: {}", SHELLS.join(" or "))),
        },
        "watch" => {
            let (flags, positional) = split_flags(rest, &["--wait"])?;
            no_more("watch", &positional)?;
            Ok(Command::Watch {
                wait: flags.contains(&"--wait"),
            })
        }
        "service" => {
            let action = match rest {
                [action] => match action.as_str() {
                    "install" => Some(ServiceAction::Install),
                    "status" => Some(ServiceAction::Status),
                    "uninstall" => Some(ServiceAction::Uninstall),
                    _ => None,
                },
                _ => None,
            };
            action
                .map(|action| Command::Service { action })
                .ok_or_else(|| "service needs one of: install, status, uninstall".to_string())
        }
        "update" | "upgrade" => {
            let (flags, positional) = split_flags(rest, &["--check"])?;
            no_more("update", &positional)?;
            Ok(Command::Update {
                check: flags.contains(&"--check"),
            })
        }
        other => Err(format!("unknown command: {other}")),
    }
}

/// `run <session> [--] <command...>`. Everything after the session belongs to
/// the command, its own flags included, which is why `--` is accepted but not
/// required.
fn parse_run(rest: &[String]) -> Result<Command, String> {
    let Some((session, tail)) = rest.split_first() else {
        return Err("run needs a session name".to_string());
    };
    if session.starts_with('-') {
        return Err("run needs a session name before the command".to_string());
    }
    let command = match tail.first().map(String::as_str) {
        Some("--") => &tail[1..],
        _ => tail,
    };
    if command.is_empty() {
        return Err("run needs a command, for example: stayin run prod -- aws s3 ls".to_string());
    }
    Ok(Command::Run {
        session: session.clone(),
        command: command.to_vec(),
    })
}

/// Separate known flags from positional arguments, wherever the flags appear.
fn split_flags<'a>(
    args: &[String],
    known: &[&'a str],
) -> Result<(Vec<&'a str>, Vec<String>), String> {
    let mut flags = Vec::new();
    let mut positional = Vec::new();
    for arg in args {
        match known.iter().find(|flag| *flag == arg) {
            Some(flag) => flags.push(*flag),
            None if arg.starts_with('-') => return Err(format!("unknown option: {arg}")),
            None => positional.push(arg.clone()),
        }
    }
    Ok((flags, positional))
}

fn no_more(command: &str, extra: &[String]) -> Result<(), String> {
    match extra.first() {
        Some(unexpected) => Err(format!("{command}: unexpected argument '{unexpected}'")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<Command, String> {
        let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        parse(&args)
    }

    #[test]
    fn no_arguments_opens_the_dashboard() {
        assert_eq!(parsed(""), Ok(Command::Dashboard));
    }

    #[test]
    fn short_commands_and_their_awssesh_names_mean_the_same() {
        assert_eq!(parsed("ls"), parsed("status"));
        assert_eq!(parsed("login prod"), parsed("refresh prod"));
        assert_eq!(parsed("env prod --json"), parsed("export --json prod"));
        assert_eq!(
            parsed("run prod -- aws s3 ls"),
            parsed("exec prod aws s3 ls")
        );
    }

    #[test]
    fn use_takes_one_session_and_init_a_known_shell() {
        assert_eq!(
            parsed("use prod"),
            Ok(Command::Use {
                session: "prod".into()
            })
        );
        assert!(parsed("use").unwrap_err().contains("session name"));
        assert_eq!(
            parsed("init zsh"),
            Ok(Command::Init {
                shell: "zsh".into()
            })
        );
        assert!(parsed("init fish").unwrap_err().contains("bash or zsh"));
        assert!(parsed("init").unwrap_err().contains("bash or zsh"));
    }

    #[test]
    fn run_keeps_the_commands_own_flags() {
        assert_eq!(
            parsed("run prod -- terraform plan -out=x --json"),
            Ok(Command::Run {
                session: "prod".into(),
                command: vec![
                    "terraform".into(),
                    "plan".into(),
                    "-out=x".into(),
                    "--json".into()
                ]
            })
        );
        assert!(parsed("run").unwrap_err().contains("session name"));
        assert!(parsed("run prod").unwrap_err().contains("needs a command"));
        assert!(
            parsed("run prod --")
                .unwrap_err()
                .contains("needs a command")
        );
        assert!(
            parsed("run -- ls")
                .unwrap_err()
                .contains("before the command")
        );
    }

    #[test]
    fn login_may_name_a_session_or_not() {
        assert_eq!(parsed("login"), Ok(Command::Login { session: None }));
        assert_eq!(
            parsed("login prod"),
            Ok(Command::Login {
                session: Some("prod".into())
            })
        );
        assert!(
            parsed("login a b")
                .unwrap_err()
                .contains("unexpected argument 'b'")
        );
    }

    #[test]
    fn keep_and_drop_are_one_command_with_two_directions() {
        assert_eq!(
            parsed("keep prod"),
            Ok(Command::Keep {
                session: "prod".into(),
                keep: true
            })
        );
        assert_eq!(
            parsed("drop prod"),
            Ok(Command::Keep {
                session: "prod".into(),
                keep: false
            })
        );
        assert!(
            parsed("drop")
                .unwrap_err()
                .contains("drop needs a session name")
        );
    }

    #[test]
    fn watch_may_wait_and_service_takes_one_action() {
        assert_eq!(parsed("watch"), Ok(Command::Watch { wait: false }));
        assert_eq!(parsed("watch --wait"), Ok(Command::Watch { wait: true }));
        assert_eq!(
            parsed("service install"),
            Ok(Command::Service {
                action: ServiceAction::Install
            })
        );
        assert_eq!(
            parsed("service status"),
            Ok(Command::Service {
                action: ServiceAction::Status
            })
        );
        assert_eq!(
            parsed("service uninstall"),
            Ok(Command::Service {
                action: ServiceAction::Uninstall
            })
        );
        for wrong in ["service", "service start", "service install now"] {
            assert!(
                parsed(wrong)
                    .unwrap_err()
                    .contains("install, status, uninstall")
            );
        }
    }

    #[test]
    fn update_takes_only_check() {
        assert_eq!(parsed("update"), Ok(Command::Update { check: false }));
        assert_eq!(
            parsed("upgrade --check"),
            Ok(Command::Update { check: true })
        );
        assert!(parsed("update v0.1.0").is_err());
    }

    #[test]
    fn mistakes_are_named() {
        assert_eq!(
            parsed("frobnicate"),
            Err("unknown command: frobnicate".into())
        );
        assert_eq!(parsed("env"), Err("env needs a session name".into()));
        assert_eq!(
            parsed("env prod --yaml"),
            Err("unknown option: --yaml".into())
        );
        assert_eq!(parsed("ls --json"), Ok(Command::List { json: true }));
        assert_eq!(parsed("--version"), Ok(Command::Version));
        assert_eq!(parsed("-h"), Ok(Command::Help));
    }
}
