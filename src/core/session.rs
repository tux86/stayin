//! A session: one thing that expires and can be renewed.

use chrono::{DateTime, Utc};

/// Marks a session that is kept alive automatically, wherever one is listed.
pub const KEPT_MARKER: &str = "⟳";

/// Which session, across all providers. Written `provider:name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId {
    pub provider: String,
    pub name: String,
}

impl SessionId {
    pub fn new(provider: &str, name: &str) -> Self {
        Self {
            provider: provider.to_string(),
            name: name.to_string(),
        }
    }

    /// The form stored in settings and accepted on the command line.
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider, self.name)
    }
}

/// What a session needs before it can be used, most blocking first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The credentials on disk work right now.
    Valid,
    /// The login behind it is fine; the short-lived credentials are not. This
    /// is the resting state of a session nobody keeps alive.
    Expired,
    /// An interactive login is due.
    NeedsLogin,
    /// A one-time code (MFA) is due.
    NeedsCode,
    /// The last renewal failed for a reason the user has to read.
    Error,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Valid => "valid",
            Status::Expired => "expired",
            Status::NeedsLogin => "needs-login",
            Status::NeedsCode => "needs-code",
            Status::Error => "error",
        }
    }

    /// States only a human can clear.
    pub fn needs_attention(self) -> bool {
        matches!(self, Status::NeedsLogin | Status::NeedsCode | Status::Error)
    }
}

/// The interactive login a session ultimately rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    /// Nothing interactive behind it (long-lived keys at the root).
    NotNeeded,
    /// Renews itself without a browser; its real end is the provider's to decide.
    Renewable,
    /// Good until this time, then a browser login is due.
    Until(DateTime<Utc>),
    Required,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Warning,
    Link,
}

/// One row of the details panel. Providers decide what is worth showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub label: &'static str,
    pub value: String,
    pub tone: Tone,
}

impl Fact {
    pub fn plain(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            tone: Tone::Plain,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: SessionId,
    /// The provider's short word for what kind of session this is.
    pub kind: &'static str,
    pub status: Status,
    /// When the credentials stop working. Strictly their own clock, never the
    /// login's: mixing the two is how a row ends up reading "valid · expired".
    pub expires_at: Option<DateTime<Utc>>,
    pub login: Login,
    /// What the session gives access to, in a few characters (an account id).
    pub scope: Option<String>,
    pub facts: Vec<Fact>,
    pub error: Option<String>,
    /// Kept alive automatically. Set from settings, not by the provider.
    pub kept: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_written_provider_colon_name() {
        assert_eq!(SessionId::new("aws", "prod").key(), "aws:prod");
    }

    #[test]
    fn only_states_a_human_must_clear_need_attention() {
        assert!(!Status::Valid.needs_attention());
        assert!(!Status::Expired.needs_attention());
        assert!(Status::NeedsLogin.needs_attention());
        assert!(Status::NeedsCode.needs_attention());
        assert!(Status::Error.needs_attention());
    }
}
