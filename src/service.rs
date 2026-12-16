//! `stayin service`: run `stayin watch` in the background, from login on.
//!
//! Kept sessions are only renewed while something runs the keep-alive pass.
//! Rather than detach a process and look after it, stayin hands `watch` to
//! the service manager the system already has: systemd's user instance on
//! Linux, launchd on macOS. That starts it with the session, restarts it if
//! it fails and keeps its output.
//!
//! This module writes one unit file and runs the manager's own commands. The
//! commands go through [`System`], and every path is passed in, so tests need
//! neither a service manager nor a home directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SYSTEMD_UNIT: &str = "stayin.service";
const LAUNCHD_LABEL: &str = "io.github.tux86.stayin";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Systemd,
    Launchd,
}

impl Manager {
    /// The service manager of this system, if stayin knows it.
    pub fn current() -> Option<Self> {
        match std::env::consts::OS {
            "linux" => Some(Manager::Systemd),
            "macos" => Some(Manager::Launchd),
            _ => None,
        }
    }
}

/// What a command answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ran {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Running the service manager's commands.
pub trait System {
    fn run(&self, program: &str, args: &[&str]) -> Ran;
}

pub struct RealSystem;

impl System for RealSystem {
    fn run(&self, program: &str, args: &[&str]) -> Ran {
        match Command::new(program).args(args).output() {
            Ok(output) => Ran {
                ok: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            },
            Err(error) => Ran {
                ok: false,
                stdout: String::new(),
                stderr: format!("{program}: {error}"),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    Stopped,
    Running,
}

pub struct Service<'a> {
    pub manager: Manager,
    /// The user's home directory.
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME`, or `~/.config`.
    pub config: PathBuf,
    pub system: &'a dyn System,
}

impl Service<'_> {
    /// The one file stayin writes for the service.
    pub fn file(&self) -> PathBuf {
        match self.manager {
            Manager::Systemd => self.config.join("systemd/user").join(SYSTEMD_UNIT),
            Manager::Launchd => self
                .home
                .join("Library/LaunchAgents")
                .join(format!("{LAUNCHD_LABEL}.plist")),
        }
    }

    fn log(&self) -> PathBuf {
        self.home.join("Library/Logs/stayin.log")
    }

    /// How to read what the service printed.
    pub fn logs_hint(&self) -> String {
        match self.manager {
            Manager::Systemd => "journalctl --user -u stayin -f".to_string(),
            Manager::Launchd => format!("tail -f {}", self.log().display()),
        }
    }

    pub fn installed(&self) -> bool {
        self.file().exists()
    }

    /// launchd addresses a user's services by numeric id.
    fn launchd_domain(&self) -> Result<String, String> {
        let id = self.system.run("id", &["-u"]);
        if id.ok && !id.stdout.is_empty() {
            Ok(format!("gui/{}", id.stdout))
        } else {
            Err(format!("cannot tell who you are: {}", id.stderr))
        }
    }

    /// Install the service for the binary at `exe` and start it. Installing
    /// again is how a moved or updated binary is picked up.
    pub fn install(&self, exe: &Path) -> Result<String, String> {
        let Some(exe_text) = exe.to_str().filter(|text| !text.contains('\n')) else {
            return Err(format!("{} cannot be named in a service", exe.display()));
        };
        let file = self.file();
        let content = match self.manager {
            Manager::Systemd => systemd_unit(exe_text),
            Manager::Launchd => launchd_plist(exe_text, &self.log().to_string_lossy()),
        };
        let write = || -> std::io::Result<()> {
            if let Some(directory) = file.parent() {
                fs::create_dir_all(directory)?;
            }
            fs::write(&file, &content)
        };
        write().map_err(|error| format!("cannot write {}: {error}", file.display()))?;

        let started = match self.manager {
            Manager::Systemd => self.start_systemd(),
            Manager::Launchd => self.start_launchd(&file),
        };
        if let Err(error) = started {
            // A unit that could not be started is not left behind to be
            // mistaken for an installed service.
            let _ = fs::remove_file(&file);
            return Err(error);
        }

        let mut message = format!(
            "stayin now keeps your sessions alive in the background, and starts when you log in.\n  status  stayin service status\n  logs    {}\n  remove  stayin service uninstall",
            self.logs_hint()
        );
        if self.manager == Manager::Systemd && self.stops_at_logout() {
            message.push_str(
                "\n\nIt stops when you log out of this machine. To keep it running after that:\n  loginctl enable-linger",
            );
        }
        Ok(message)
    }

    fn start_systemd(&self) -> Result<(), String> {
        for args in [
            &["--user", "daemon-reload"][..],
            &["--user", "enable", SYSTEMD_UNIT],
            // Restart, not start: an install over a running service must
            // switch it to the binary just named.
            &["--user", "restart", SYSTEMD_UNIT],
        ] {
            let ran = self.system.run("systemctl", args);
            if !ran.ok {
                return Err(format!(
                    "systemd did not accept the service (systemctl {}): {}\nWithout systemd for your user, run `stayin watch` in a terminal you keep open.",
                    args.join(" "),
                    ran.stderr
                ));
            }
        }
        Ok(())
    }

    fn start_launchd(&self, file: &Path) -> Result<(), String> {
        let domain = self.launchd_domain()?;
        // Loaded already when installing again; an error here only says it was not.
        self.system.run(
            "launchctl",
            &["bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
        );
        let ran = self.system.run(
            "launchctl",
            &["bootstrap", &domain, &file.to_string_lossy()],
        );
        if ran.ok {
            Ok(())
        } else {
            Err(format!(
                "launchd did not accept the service: {}",
                ran.stderr
            ))
        }
    }

    /// A systemd user instance ends with the user's last session unless the
    /// user lingers. Unknown counts as fine: the note would only be a guess.
    fn stops_at_logout(&self) -> bool {
        let user = self.system.run("id", &["-un"]);
        if !user.ok {
            return false;
        }
        let linger = self.system.run(
            "loginctl",
            &["show-user", &user.stdout, "--property=Linger"],
        );
        linger.ok && linger.stdout == "Linger=no"
    }

    pub fn state(&self) -> State {
        if !self.installed() {
            return State::NotInstalled;
        }
        let running = match self.manager {
            Manager::Systemd => {
                self.system
                    .run("systemctl", &["--user", "is-active", SYSTEMD_UNIT])
                    .stdout
                    == "active"
            }
            Manager::Launchd => self.launchd_domain().is_ok_and(|domain| {
                let printed = self.system.run(
                    "launchctl",
                    &["print", &format!("{domain}/{LAUNCHD_LABEL}")],
                );
                printed.ok && printed.stdout.contains("state = running")
            }),
        };
        if running {
            State::Running
        } else {
            State::Stopped
        }
    }

    /// The state, and a few lines about it: the sessions it keeps, and the
    /// kept ones that `waiting` says only their owner can bring back. A
    /// machine with no desktop shows no notification, so this is where a
    /// login that ran out is found.
    pub fn status(&self, kept: &[String], waiting: &[String]) -> (State, String) {
        let state = self.state();
        let mut message = match state {
            State::NotInstalled => {
                "not installed — sessions are kept alive only while the dashboard or `stayin watch` runs.\nInstall it with: stayin service install".to_string()
            }
            State::Stopped => format!(
                "installed but not running. Start it again with: stayin service install\nlogs: {}",
                self.logs_hint()
            ),
            State::Running if kept.is_empty() => {
                "running, with nothing to keep alive yet — run: stayin keep <session>".to_string()
            }
            State::Running => format!(
                "running — keeping {} alive\nlogs: {}",
                kept.join(", "),
                self.logs_hint()
            ),
        };
        if state != State::NotInstalled && !waiting.is_empty() {
            message.push_str(&format!(
                "\n⚠ waiting for you: {} — run: stayin login <session>",
                waiting.join(", ")
            ));
        }
        (state, message)
    }

    /// Make a running service start the binary again, after an update.
    pub fn restart(&self) -> Result<(), String> {
        let ran = match self.manager {
            Manager::Systemd => self
                .system
                .run("systemctl", &["--user", "restart", SYSTEMD_UNIT]),
            Manager::Launchd => {
                let domain = self.launchd_domain()?;
                self.system.run(
                    "launchctl",
                    &["kickstart", "-k", &format!("{domain}/{LAUNCHD_LABEL}")],
                )
            }
        };
        if ran.ok { Ok(()) } else { Err(ran.stderr) }
    }

    pub fn uninstall(&self) -> Result<String, String> {
        let file = self.file();
        if !file.exists() {
            return Ok("the service is not installed".to_string());
        }
        // Stopping is best effort: the file is what makes it come back.
        match self.manager {
            Manager::Systemd => {
                self.system
                    .run("systemctl", &["--user", "disable", "--now", SYSTEMD_UNIT]);
            }
            Manager::Launchd => {
                if let Ok(domain) = self.launchd_domain() {
                    self.system.run(
                        "launchctl",
                        &["bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
                    );
                }
            }
        }
        fs::remove_file(&file)
            .map_err(|error| format!("cannot remove {}: {error}", file.display()))?;
        if self.manager == Manager::Systemd {
            self.system.run("systemctl", &["--user", "daemon-reload"]);
        }
        Ok(
            "the service is removed — sessions are kept alive only while the dashboard or `stayin watch` runs"
                .to_string(),
        )
    }
}

/// `--wait`: a service must stay up when nothing is kept yet, rather than
/// fail and be restarted in a loop.
pub fn systemd_unit(exe: &str) -> String {
    // Inside double quotes systemd still reads `\`, `"`, `%` and `$`.
    let quoted: String = exe
        .chars()
        .map(|c| match c {
            '\\' => "\\\\".to_string(),
            '"' => "\\\"".to_string(),
            '%' => "%%".to_string(),
            '$' => "$$".to_string(),
            other => other.to_string(),
        })
        .collect();
    format!(
        "\
# Written by `stayin service install`. Remove it with `stayin service uninstall`.
[Unit]
Description=stayin: keep credentials alive
Documentation=https://github.com/tux86/stayin

[Service]
ExecStart=\"{quoted}\" watch --wait
Restart=on-failure
RestartSec=30

[Install]
WantedBy=default.target
"
    )
}

pub fn launchd_plist(exe: &str, log: &str) -> String {
    let xml = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let (exe, log) = (xml(exe), xml(log));
    format!(
        "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<!-- Written by `stayin service install`. Remove it with `stayin service uninstall`. -->
<plist version=\"1.0\">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>watch</string>
    <string>--wait</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>30</integer>
  <key>ProcessType</key>
  <string>Background</string>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Records every command and answers from a script; anything unscripted
    /// succeeds with no output.
    #[derive(Default)]
    struct FakeSystem {
        ran: RefCell<Vec<String>>,
        answers: Vec<(&'static str, Ran)>,
    }

    impl FakeSystem {
        fn answering(answers: &[(&'static str, bool, &str)]) -> Self {
            Self {
                ran: RefCell::default(),
                answers: answers
                    .iter()
                    .map(|(command, ok, stdout)| {
                        (
                            *command,
                            Ran {
                                ok: *ok,
                                stdout: stdout.to_string(),
                                stderr: if *ok { "" } else { "refused" }.to_string(),
                            },
                        )
                    })
                    .collect(),
            }
        }

        fn ran(&self) -> Vec<String> {
            self.ran.borrow().clone()
        }
    }

    impl System for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Ran {
            let line = format!("{program} {}", args.join(" "));
            let answer = self
                .answers
                .iter()
                .find(|(command, _)| line.starts_with(command))
                .map(|(_, ran)| ran.clone())
                .unwrap_or(Ran {
                    ok: true,
                    ..Ran::default()
                });
            self.ran.borrow_mut().push(line);
            answer
        }
    }

    fn service<'a>(
        manager: Manager,
        home: &tempfile::TempDir,
        system: &'a FakeSystem,
    ) -> Service<'a> {
        Service {
            manager,
            home: home.path().to_path_buf(),
            config: home.path().join(".config"),
            system,
        }
    }

    const EXE: &str = "/home/someone/.local/bin/stayin";

    #[test]
    fn installing_on_systemd_writes_the_unit_enables_it_and_restarts_it() {
        let (home, system) = (tempfile::tempdir().unwrap(), FakeSystem::default());
        let service = service(Manager::Systemd, &home, &system);
        let message = service.install(Path::new(EXE)).unwrap();

        let unit =
            fs::read_to_string(home.path().join(".config/systemd/user/stayin.service")).unwrap();
        assert!(unit.contains("ExecStart=\"/home/someone/.local/bin/stayin\" watch --wait"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        assert_eq!(
            system.ran()[..3],
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable stayin.service",
                "systemctl --user restart stayin.service",
            ]
        );
        assert!(message.contains("journalctl --user -u stayin -f"));
        assert!(!message.contains("enable-linger"));
    }

    #[test]
    fn a_user_who_does_not_linger_is_told_the_service_stops_at_logout() {
        let home = tempfile::tempdir().unwrap();
        let system = FakeSystem::answering(&[
            ("id -un", true, "someone"),
            ("loginctl show-user someone", true, "Linger=no"),
        ]);
        let message = service(Manager::Systemd, &home, &system)
            .install(Path::new(EXE))
            .unwrap();
        assert!(message.contains("loginctl enable-linger"), "{message}");
    }

    #[test]
    fn a_machine_without_user_systemd_is_left_without_a_unit() {
        let home = tempfile::tempdir().unwrap();
        let system = FakeSystem::answering(&[("systemctl --user daemon-reload", false, "")]);
        let service = service(Manager::Systemd, &home, &system);
        let error = service.install(Path::new(EXE)).unwrap_err();
        assert!(error.contains("systemd did not accept the service"));
        assert!(error.contains("stayin watch"));
        assert!(!service.installed());
    }

    #[test]
    fn the_unit_quotes_a_path_systemd_would_misread() {
        let unit = systemd_unit("/opt/my tools/100%/sta\"yin$");
        assert!(unit.contains("ExecStart=\"/opt/my tools/100%%/sta\\\"yin$$\" watch --wait"));
    }

    #[test]
    fn installing_on_launchd_writes_the_agent_and_loads_it_again() {
        let home = tempfile::tempdir().unwrap();
        let system = FakeSystem::answering(&[("id -u", true, "501")]);
        let service = service(Manager::Launchd, &home, &system);
        let message = service.install(Path::new("/Users/a&b/stayin")).unwrap();

        let file = home
            .path()
            .join("Library/LaunchAgents/io.github.tux86.stayin.plist");
        let plist = fs::read_to_string(&file).unwrap();
        assert!(plist.contains("<string>/Users/a&amp;b/stayin</string>"));
        assert!(plist.contains("<string>--wait</string>"));
        assert!(plist.contains("Library/Logs/stayin.log"));
        assert_eq!(
            system.ran(),
            [
                "id -u".to_string(),
                "launchctl bootout gui/501/io.github.tux86.stayin".to_string(),
                format!("launchctl bootstrap gui/501 {}", file.display()),
            ]
        );
        assert!(message.contains("tail -f"));
    }

    #[test]
    fn status_tells_not_installed_stopped_and_running_apart() {
        let home = tempfile::tempdir().unwrap();
        let stopped = FakeSystem::answering(&[("systemctl --user is-active", false, "inactive")]);
        let kept = ["prod".to_string(), "dev".to_string()];

        let waiting = ["prod (needs-login)".to_string()];
        let (state, message) = service(Manager::Systemd, &home, &stopped).status(&kept, &waiting);
        assert_eq!(state, State::NotInstalled);
        assert!(!message.contains("waiting for you"));
        assert!(message.contains("stayin service install"));
        // Nothing was asked of systemd about a service that is not there.
        assert!(stopped.ran().is_empty());

        service(Manager::Systemd, &home, &FakeSystem::default())
            .install(Path::new(EXE))
            .unwrap();
        let (state, message) = service(Manager::Systemd, &home, &stopped).status(&kept, &[]);
        assert_eq!(state, State::Stopped);
        assert!(message.contains("installed but not running"));

        let running = FakeSystem::answering(&[("systemctl --user is-active", true, "active")]);
        let (state, message) = service(Manager::Systemd, &home, &running).status(&kept, &waiting);
        assert_eq!(state, State::Running);
        assert!(message.contains("keeping prod, dev alive"));
        assert!(message.contains("⚠ waiting for you: prod (needs-login) — run: stayin login"));
        let (_, message) = service(Manager::Systemd, &home, &running).status(&[], &[]);
        assert!(message.contains("nothing to keep alive yet"));
    }

    #[test]
    fn launchd_reports_running_from_the_printed_state() {
        let home = tempfile::tempdir().unwrap();
        let system = FakeSystem::answering(&[
            ("id -u", true, "501"),
            ("launchctl print", true, "\tstate = running\n\tpid = 42"),
        ]);
        let service = service(Manager::Launchd, &home, &system);
        service.install(Path::new(EXE)).unwrap();
        assert_eq!(service.state(), State::Running);
    }

    #[test]
    fn uninstalling_stops_the_service_and_removes_its_file() {
        let (home, system) = (tempfile::tempdir().unwrap(), FakeSystem::default());
        let service = service(Manager::Systemd, &home, &system);
        assert_eq!(service.uninstall().unwrap(), "the service is not installed");
        assert!(system.ran().is_empty());

        service.install(Path::new(EXE)).unwrap();
        system.ran.borrow_mut().clear();
        assert!(service.uninstall().unwrap().contains("removed"));
        assert!(!service.installed());
        assert_eq!(
            system.ran(),
            [
                "systemctl --user disable --now stayin.service",
                "systemctl --user daemon-reload",
            ]
        );
    }

    #[test]
    fn restarting_asks_the_manager_and_reports_a_refusal() {
        let home = tempfile::tempdir().unwrap();
        let system = FakeSystem::answering(&[("id -u", true, "501")]);
        service(Manager::Launchd, &home, &system).restart().unwrap();
        assert_eq!(
            system.ran()[1],
            "launchctl kickstart -k gui/501/io.github.tux86.stayin"
        );

        let refusing = FakeSystem::answering(&[("systemctl --user restart", false, "")]);
        assert_eq!(
            service(Manager::Systemd, &home, &refusing).restart(),
            Err("refused".to_string())
        );
    }
}
