//! Getting usable credentials for a session from a terminal.
//!
//! Shared by `env`, `run` and `login`, so all three handle an expired login
//! and a gated session the same way — and all three refuse to hang waiting
//! for a human when nothing is attached to stdin, which is exactly how a
//! `credential_process` helper is invoked.

use std::collections::HashSet;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Arc;

use jiff::Timestamp;

use crate::core::provider::{Acquired, CodeRequest, Codes, LoginRequest, Material, Provider};
use crate::os;

/// The effects the flow needs, injected so the decisions — how many times to
/// prompt, when to refuse — can be tested without a terminal.
pub trait Prompts {
    /// Whether there is a human to answer at all.
    fn interactive(&self) -> bool;
    /// Run an interactive login; true if it worked.
    fn login(&mut self, request: &LoginRequest) -> bool;
    fn ask_code(&mut self, request: &CodeRequest) -> Option<String>;
}

/// Fetch credentials, logging in or asking for a code when that is what stands
/// in the way — at most one login, and one code per session. If the
/// credentials still are not usable after those, asking again would only loop.
pub fn obtain(
    name: &str,
    fetch: &mut dyn FnMut(&Codes) -> Acquired,
    prompts: &mut dyn Prompts,
) -> Result<Material, String> {
    let mut codes = Codes::new();
    let mut asked: HashSet<String> = HashSet::new();
    let mut attempted_login = false;

    loop {
        let acquired = fetch(&codes);
        match &acquired {
            Acquired::Ready(material) => return Ok(material.clone()),
            Acquired::NeedsLogin(request) if prompts.interactive() && !attempted_login => {
                attempted_login = true;
                if prompts.login(request) {
                    continue;
                }
                return Err(format!("{name}: login failed"));
            }
            // Each session in a chain gets one prompt: a second for the same
            // one would only mean the first code was wrong.
            Acquired::NeedsCode(request)
                if prompts.interactive() && asked.insert(request.session.clone()) =>
            {
                if let Some(code) = prompts.ask_code(request) {
                    codes.insert(request.session.clone(), code);
                    continue;
                }
            }
            // Nothing is attached to answer: say what is missing and how to
            // supply it once, by hand, rather than a bare "access denied".
            Acquired::NeedsLogin(_) | Acquired::NeedsCode(_) if !prompts.interactive() => {
                return Err(format!(
                    "{} — run `stayin login {name}` in a terminal first",
                    acquired.describe()
                ));
            }
            _ => {}
        }
        return Err(format!("{name}: {}", acquired.describe()));
    }
}

/// Prompts on a real terminal.
///
/// Everything goes to stderr, never stdout: `eval "$(stayin env …)"` and
/// `credential_process` both parse stdout, and a stray prompt in there breaks
/// them.
pub struct TerminalPrompts {
    pub provider: Arc<dyn Provider>,
}

impl Prompts for TerminalPrompts {
    fn interactive(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn login(&mut self, request: &LoginRequest) -> bool {
        let (prompt, complete) = match self.provider.begin_login(request, Timestamp::now()) {
            Ok(started) => started,
            Err(error) => {
                eprintln!("✗ {}: {error}", request.label);
                return false;
            }
        };
        eprintln!(
            "\n{} needs a login. Open this URL in your browser:",
            request.label
        );
        eprintln!("  {}", prompt.url);
        eprintln!("\nand confirm the code:  {}\n", prompt.code);
        os::open_browser(&prompt.url);
        eprintln!("Waiting for authorization…");

        let mut wait = |pause| {
            std::thread::sleep(pause);
            true
        };
        match complete(&mut wait) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("✗ {}: {error}", request.label);
                false
            }
        }
    }

    fn ask_code(&mut self, request: &CodeRequest) -> Option<String> {
        eprint!("MFA code for {}: ", request.session);
        std::io::stderr().flush().ok()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer).ok()?;
        let answer = answer.trim();
        (!answer.is_empty()).then(|| answer.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Acquired {
        Acquired::Ready(Material::default())
    }

    fn needs_login() -> Acquired {
        Acquired::NeedsLogin(LoginRequest {
            key: "k".into(),
            label: "dev".into(),
        })
    }

    fn needs_code() -> Acquired {
        Acquired::NeedsCode(CodeRequest {
            session: "locked".into(),
            hint: None,
        })
    }

    /// Prompts whose effects are all recorded, so each test asserts what was
    /// asked of the user.
    struct Spy {
        interactive: bool,
        login_works: bool,
        code: Option<&'static str>,
        logins: Vec<String>,
        code_prompts: Vec<String>,
    }

    impl Spy {
        fn new() -> Self {
            Self {
                interactive: true,
                login_works: true,
                code: Some("123456"),
                logins: Vec::new(),
                code_prompts: Vec::new(),
            }
        }
    }

    impl Prompts for Spy {
        fn interactive(&self) -> bool {
            self.interactive
        }

        fn login(&mut self, request: &LoginRequest) -> bool {
            self.logins.push(request.label.clone());
            self.login_works
        }

        fn ask_code(&mut self, request: &CodeRequest) -> Option<String> {
            self.code_prompts.push(request.session.clone());
            self.code.map(str::to_string)
        }
    }

    /// Runs the flow against scripted outcomes; returns the result and the
    /// codes each fetch was given.
    fn run(
        name: &str,
        outcomes: Vec<Acquired>,
        spy: &mut Spy,
    ) -> (Result<Material, String>, Vec<Codes>) {
        let mut fetches: Vec<Codes> = Vec::new();
        let result = obtain(
            name,
            &mut |codes| {
                fetches.push(codes.clone());
                outcomes[(fetches.len() - 1).min(outcomes.len() - 1)].clone()
            },
            spy,
        );
        (result, fetches)
    }

    #[test]
    fn credentials_that_are_already_usable_ask_for_nothing() {
        let mut spy = Spy::new();
        let (result, fetches) = run("dev", vec![ready()], &mut spy);
        assert!(result.is_ok());
        assert_eq!(fetches.len(), 1);
        assert!(spy.logins.is_empty() && spy.code_prompts.is_empty());
    }

    #[test]
    fn an_expired_login_logs_in_once_then_retries() {
        let mut spy = Spy::new();
        // Asked for prod-admin; the login is for dev, further up its chain.
        let (result, fetches) = run("prod-admin", vec![needs_login(), ready()], &mut spy);
        assert!(result.is_ok());
        assert_eq!(spy.logins, ["dev"]);
        assert_eq!(fetches.len(), 2);
    }

    #[test]
    fn a_login_that_does_not_help_is_not_attempted_twice() {
        let mut spy = Spy::new();
        let (result, fetches) = run("dev", vec![needs_login(), needs_login()], &mut spy);
        assert_eq!(spy.logins.len(), 1);
        assert_eq!(fetches.len(), 2);
        assert_eq!(result.unwrap_err(), "dev: login required for dev");
    }

    #[test]
    fn a_failed_login_stops_rather_than_retrying_the_fetch() {
        let mut spy = Spy {
            login_works: false,
            ..Spy::new()
        };
        let (result, fetches) = run("dev", vec![needs_login()], &mut spy);
        assert_eq!(result.unwrap_err(), "dev: login failed");
        assert_eq!(fetches.len(), 1);
    }

    #[test]
    fn a_code_is_collected_once_and_passed_to_the_retry() {
        let mut spy = Spy::new();
        let (result, fetches) = run("locked", vec![needs_code(), ready()], &mut spy);
        assert!(result.is_ok());
        assert_eq!(spy.code_prompts, ["locked"]);
        assert!(fetches[0].is_empty());
        assert_eq!(fetches[1].get("locked").map(String::as_str), Some("123456"));
    }

    #[test]
    fn a_rejected_code_is_not_re_prompted_in_a_loop() {
        let mut spy = Spy::new();
        let (result, _) = run("locked", vec![needs_code(), needs_code()], &mut spy);
        assert_eq!(spy.code_prompts.len(), 1);
        assert_eq!(result.unwrap_err(), "locked: MFA code required for locked");
    }

    #[test]
    fn an_empty_answer_at_the_code_prompt_gives_up() {
        let mut spy = Spy {
            code: None,
            ..Spy::new()
        };
        let (result, fetches) = run("locked", vec![needs_code()], &mut spy);
        assert!(result.is_err());
        assert_eq!(fetches.len(), 1);
    }

    #[test]
    fn with_nobody_to_answer_it_says_how_to_fix_it_by_hand() {
        for outcome in [needs_login(), needs_code()] {
            let mut spy = Spy {
                interactive: false,
                ..Spy::new()
            };
            let (result, _) = run("prod", vec![outcome], &mut spy);
            assert!(
                result
                    .unwrap_err()
                    .ends_with("run `stayin login prod` in a terminal first")
            );
            // The credential_process case: never block a caller that cannot answer.
            assert!(spy.logins.is_empty() && spy.code_prompts.is_empty());
        }
    }

    #[test]
    fn a_plain_failure_is_reported_as_is() {
        let mut spy = Spy::new();
        let (result, _) = run(
            "dev",
            vec![Acquired::Failed("network unreachable".into())],
            &mut spy,
        );
        assert_eq!(result.unwrap_err(), "dev: network unreachable");
        assert!(spy.logins.is_empty());
    }
}
