//! The credential shape every AWS source produces, and why a fetch failed.

use chrono::{DateTime, Duration, SecondsFormat, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    /// Absent for a long-lived IAM key pair, which a chained role may be signed with.
    pub session_token: Option<String>,
    /// When these stop working. `None` means unknown, which is never trusted.
    pub expires_at: Option<DateTime<Utc>>,
}

impl Credentials {
    /// Usable for at least `lead` longer. An unknown expiry is not fresh:
    /// handing out credentials that may already be dead is worse than a fetch.
    pub fn fresh_for(&self, lead: Duration, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|at| at - now > lead)
    }
}

/// ISO 8601 with milliseconds and `Z`, the form other tools write and read.
pub fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn parse_iso(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text.trim())
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Why a credential fetch failed. Only `ExpiredToken` is something a browser
/// login fixes; lumping the rest in with it marches the user through a
/// pointless login that then fails the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    ExpiredToken(String),
    MfaRequired(String),
    Denied(String),
    Unavailable(String),
}

impl Failure {
    pub fn message(&self) -> &str {
        match self {
            Failure::ExpiredToken(m)
            | Failure::MfaRequired(m)
            | Failure::Denied(m)
            | Failure::Unavailable(m) => m,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(expires_at: Option<DateTime<Utc>>) -> Credentials {
        Credentials {
            access_key_id: "A".into(),
            secret_access_key: "s".into(),
            session_token: None,
            expires_at,
        }
    }

    #[test]
    fn freshness_needs_a_known_expiry_beyond_the_lead() {
        let now = parse_iso("2026-06-11T12:00:00Z").unwrap();
        let minute = Duration::minutes(1);
        assert!(!creds(None).fresh_for(minute, now));
        assert!(creds(Some(now + Duration::minutes(5))).fresh_for(minute, now));
        assert!(!creds(Some(now + Duration::seconds(60))).fresh_for(minute, now));
        assert!(!creds(Some(now - Duration::seconds(1))).fresh_for(Duration::zero(), now));
    }

    #[test]
    fn iso_round_trips_in_the_shared_format() {
        let at = parse_iso("2026-06-11T13:00:00.000Z").unwrap();
        assert_eq!(iso(at), "2026-06-11T13:00:00.000Z");
        assert_eq!(parse_iso("2026-06-11T15:00:00+02:00"), Some(at));
        assert_eq!(parse_iso("soon"), None);
    }
}
