//! The contract a provider fulfils.
//!
//! Small on purpose: list what exists, obtain usable credentials for one
//! session, and run an interactive login when that is what stands in the way.
//! Everything optional has a default, so a new provider starts with three
//! methods and grows only where it has something to offer.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::session::Session;

/// Whether to reuse credentials that are still good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Reuse them; fetch only when missing or about to expire.
    Ensure,
    /// Fetch new ones regardless.
    Refresh,
}

/// Usable credentials, in the one form every tool understands: environment
/// variables.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Material {
    /// The secrets themselves — what `stayin env` prints.
    pub export: Vec<(String, String)>,
    /// Extra variables for a command run with these credentials (a region, an
    /// expiry). Not secrets, and not worth exporting into a shell.
    pub context: Vec<(String, String)>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Wrap a value for a POSIX shell only when it needs it.
pub fn shell_quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

impl Material {
    /// `export NAME=value` lines, for `eval "$(stayin env <session>)"`.
    pub fn export_block(&self) -> String {
        self.export
            .iter()
            .map(|(name, value)| format!("export {name}={}", shell_quote(value)))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// What a shell changes to make one session the current one: every command
/// typed afterwards uses it, and keeps working as stayin renews it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    pub set: Vec<(String, String)>,
    /// Variables that would override the selection if left in place.
    pub unset: Vec<String>,
}

impl Selection {
    /// Shell lines for `eval`, in POSIX syntax.
    pub fn shell_block(&self) -> String {
        let mut lines = Vec::new();
        if !self.unset.is_empty() {
            lines.push(format!("unset {}", self.unset.join(" ")));
        }
        lines.extend(
            self.set
                .iter()
                .map(|(name, value)| format!("export {name}={}", shell_quote(value))),
        );
        lines.join("\n")
    }
}

/// An interactive login that has to happen before credentials can be fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginRequest {
    /// Opaque to everything but the provider that issued it.
    pub key: String,
    /// What to call it on screen.
    pub label: String,
}

/// A one-time code that has to be supplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeRequest {
    /// The session the code is for, which may be further up a chain than the
    /// one that was asked for.
    pub session: String,
    /// The device or method the code comes from, when known.
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acquired {
    Ready(Material),
    NeedsLogin(LoginRequest),
    NeedsCode(CodeRequest),
    Failed(String),
}

impl Acquired {
    /// A one-line explanation, for the command line and the status line.
    pub fn describe(&self) -> String {
        match self {
            Acquired::Ready(_) => "ok".to_string(),
            Acquired::NeedsLogin(request) => format!("login required for {}", request.label),
            Acquired::NeedsCode(request) => format!("MFA code required for {}", request.session),
            Acquired::Failed(error) => error.clone(),
        }
    }
}

/// What to show the user while a login waits for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginPrompt {
    pub url: String,
    pub code: String,
    pub expires_at: DateTime<Utc>,
}

/// Sleeps for the given time; returns false if the login was cancelled.
pub type Wait<'a> = &'a mut dyn FnMut(Duration) -> bool;

/// Blocks until the login is approved, fails, or `wait` says to stop.
pub type LoginCompletion = Box<dyn FnOnce(Wait<'_>) -> Result<(), String> + Send>;

/// One-time codes by session name. Keyed, because a chain can cross two gated
/// sessions and a code is single-use.
pub type Codes = HashMap<String, String>;

pub trait Provider: Send + Sync {
    /// Short, stable, lowercase: the prefix in `aws:prod`.
    fn id(&self) -> &'static str;

    /// Every session this provider knows of, as read from disk. No network.
    fn sessions(&self, now: DateTime<Utc>) -> Vec<Session>;

    /// Usable credentials for one session.
    fn acquire(&self, name: &str, mode: Mode, codes: &Codes, now: DateTime<Utc>) -> Acquired;

    /// Start an interactive login: what to show, and how to wait for it.
    fn begin_login(
        &self,
        request: &LoginRequest,
        now: DateTime<Utc>,
    ) -> Result<(LoginPrompt, LoginCompletion), String>;

    /// Whether an inherited environment variable may reach a command run with
    /// this provider's credentials. Stale ones that would override or clash
    /// with the fresh credentials must not.
    fn inherits(&self, _variable: &str) -> bool {
        true
    }

    /// How a shell makes this session its current one, where the provider's
    /// tools have such a notion (an AWS profile, a Kubernetes context).
    fn selection(&self, _name: &str) -> Option<Selection> {
        None
    }

    /// The payload for tools that fetch credentials themselves by running a
    /// helper (AWS `credential_process`), where the provider has such a thing.
    fn helper_output(&self, _material: &Material) -> Option<String> {
        None
    }

    /// A URL that opens the provider's web console signed in as this session.
    fn console_url(&self, _material: &Material) -> Option<Result<String, String>> {
        None
    }

    /// A guided way to add a session, where the provider can offer one.
    fn add_flow(&self) -> Option<Box<dyn AddFlow>> {
        None
    }
}

/// One choice in a picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub hint: Option<String>,
}

/// What a guided flow wants next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Choose {
        title: String,
        choices: Vec<Choice>,
    },
    Input {
        title: String,
        default: String,
        /// Read-only rows shown under the field, for context.
        summary: Vec<(String, String)>,
    },
    /// A login has to happen first; call `step` again once it has.
    NeedsLogin(LoginRequest),
    Done(String),
    Failed(String),
}

/// A guided, multi-step way to add a session: a small state machine the
/// dashboard drives without knowing what the steps mean.
pub trait AddFlow: Send {
    /// The current step. May reach the network, so call it off the UI thread.
    fn step(&mut self, now: DateTime<Utc>) -> Step;

    /// Answer the current step. An `Err` is a validation message: the step
    /// stays where it is.
    fn answer(&mut self, value: &str) -> Result<(), String>;

    /// Check an input as it is typed. `Err` blocks; `Ok(Some(_))` only warns.
    fn check(&self, _value: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Go back one step. False when there is nowhere left to go back to.
    fn back(&mut self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_lines_quote_only_what_a_shell_would_mangle() {
        let material = Material {
            export: vec![
                ("A".into(), "abc+/=".into()),
                ("B".into(), "it's a $value".into()),
                ("C".into(), String::new()),
            ],
            ..Material::default()
        };
        assert_eq!(
            material.export_block(),
            "export A=abc+/=\nexport B='it'\\''s a $value'\nexport C=''"
        );
    }

    #[test]
    fn a_selection_unsets_first_then_exports_quoted_values() {
        let selection = Selection {
            set: vec![("AWS_PROFILE".into(), "my prod".into())],
            unset: vec!["AWS_ACCESS_KEY_ID".into(), "AWS_SESSION_TOKEN".into()],
        };
        assert_eq!(
            selection.shell_block(),
            "unset AWS_ACCESS_KEY_ID AWS_SESSION_TOKEN\nexport AWS_PROFILE='my prod'"
        );
    }
}
