//! Keeping sessions alive: the one pass shared by the dashboard and `watch`.
//!
//! Every view of the sessions is derived from disk through the providers, so
//! the periodic pass and an on-demand reload can never disagree about when
//! something expires.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};

use super::provider::{Acquired, Codes, Mode, Provider};
use super::session::{Session, SessionId, Status};
use super::settings::Settings;

/// Whether credentials are due for renewal. An unknown expiry is always due.
pub fn is_due(expires_at: Option<DateTime<Utc>>, now: DateTime<Utc>, lead: Duration) -> bool {
    expires_at.is_none_or(|at| at - now <= lead)
}

/// What one pass over the kept sessions found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pass {
    pub sessions: Vec<Session>,
    /// Sessions renewed during this pass.
    pub renewed: Vec<SessionId>,
    /// Logins that became due since the last pass, by what to call them. Each
    /// is reported once, then stays quiet until the session works again.
    pub logins_due: Vec<String>,
}

/// Shared between the dashboard's worker threads, so every method takes
/// `&self` and no lock is held across a network call.
pub struct Keeper {
    providers: Vec<Arc<dyn Provider>>,
    notified: Mutex<HashSet<String>>,
}

impl Keeper {
    pub fn new(providers: Vec<Arc<dyn Provider>>) -> Self {
        Self {
            providers,
            notified: Mutex::default(),
        }
    }

    pub fn provider(&self, id: &str) -> Option<&Arc<dyn Provider>> {
        self.providers.iter().find(|p| p.id() == id)
    }

    pub fn providers(&self) -> &[Arc<dyn Provider>] {
        &self.providers
    }

    /// Every session as it stands on disk. No network.
    pub fn snapshot(&self, settings: &Settings, now: DateTime<Utc>) -> Vec<Session> {
        let mut sessions: Vec<Session> = self
            .providers
            .iter()
            .flat_map(|p| p.sessions(now))
            .collect();
        for session in &mut sessions {
            session.kept = settings.keeps(&session.id.key());
        }
        sessions
    }

    /// Renew the kept sessions that are due, and report what changed.
    ///
    /// Only kept sessions are touched, and only when actually due. One waiting
    /// on a login or a code cannot be renewed silently, so it is left alone
    /// until the user acts on it.
    pub fn tick(&self, settings: &Settings, now: DateTime<Utc>) -> Pass {
        let lead = Duration::minutes(i64::from(settings.lead_minutes));
        let mut pass = Pass::default();
        let mut failures: Vec<(SessionId, String)> = Vec::new();

        for session in self.snapshot(settings, now).into_iter().filter(|s| s.kept) {
            match session.status {
                Status::NeedsLogin => self.report_login(&session.id.name, &mut pass),
                // "Expired" is the state a due session is usually in: renewing
                // only the ones still reported valid would mean never renewing.
                Status::Valid | Status::Expired if is_due(session.expires_at, now, lead) => {
                    match self.acquire(&session.id, Mode::Refresh, &Codes::new(), now) {
                        Acquired::Ready(_) => pass.renewed.push(session.id),
                        Acquired::NeedsLogin(request) => {
                            self.report_login(&request.label, &mut pass)
                        }
                        Acquired::NeedsCode(_) => {}
                        Acquired::Failed(error) => failures.push((session.id, error)),
                    }
                }
                _ => {}
            }
        }

        // Read back after the renewals, so the view reflects what is on disk.
        pass.sessions = self.snapshot(settings, now);
        for (id, error) in failures {
            if let Some(session) = pass.sessions.iter_mut().find(|s| s.id == id) {
                session.status = Status::Error;
                session.error = Some(error);
            }
        }
        pass
    }

    fn notified(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.notified
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn report_login(&self, label: &str, pass: &mut Pass) {
        if self.notified().insert(label.to_string()) {
            pass.logins_due.push(label.to_string());
        }
    }

    /// Credentials for one session. A success re-arms its login notification.
    pub fn acquire(
        &self,
        id: &SessionId,
        mode: Mode,
        codes: &Codes,
        now: DateTime<Utc>,
    ) -> Acquired {
        let Some(provider) = self.provider(&id.provider).cloned() else {
            return Acquired::Failed(format!("unknown provider: {}", id.provider));
        };
        let acquired = provider.acquire(&id.name, mode, codes, now);
        if matches!(acquired, Acquired::Ready(_)) {
            self.notified().remove(&id.name);
        }
        acquired
    }
}

/// The session a name on the command line stands for: `provider:name`, or the
/// bare name when only one provider has it.
pub fn resolve<'a>(sessions: &'a [Session], text: &str) -> Result<&'a Session, String> {
    if let Some(exact) = sessions.iter().find(|s| s.id.key() == text) {
        return Ok(exact);
    }
    let matches: Vec<&Session> = sessions.iter().filter(|s| s.id.name == text).collect();
    match matches.as_slice() {
        [] => Err(format!("unknown session: {text}")),
        [only] => Ok(only),
        several => Err(format!(
            "'{text}' is ambiguous: {}",
            several
                .iter()
                .map(|s| s.id.key())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::provider::{LoginCompletion, LoginPrompt, LoginRequest, Material};
    use crate::core::session::Login;
    use std::sync::Mutex;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-11T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn session(provider: &str, name: &str, status: Status, minutes_left: Option<i64>) -> Session {
        Session {
            id: SessionId::new(provider, name),
            kind: "test",
            status,
            expires_at: minutes_left.map(|m| now() + Duration::minutes(m)),
            login: Login::NotNeeded,
            scope: None,
            facts: Vec::new(),
            error: None,
            kept: false,
        }
    }

    /// A provider whose sessions and answers are scripted.
    struct Scripted {
        id: &'static str,
        sessions: Vec<Session>,
        answers: Mutex<Vec<(String, Acquired)>>,
        acquired: Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(id: &'static str, sessions: Vec<Session>) -> Arc<Self> {
            Arc::new(Self {
                id,
                sessions,
                answers: Mutex::default(),
                acquired: Mutex::default(),
            })
        }

        fn answer(&self, name: &str, acquired: Acquired) {
            self.answers
                .lock()
                .unwrap()
                .push((name.to_string(), acquired));
        }
    }

    impl Provider for Scripted {
        fn id(&self) -> &'static str {
            self.id
        }

        fn sessions(&self, _now: DateTime<Utc>) -> Vec<Session> {
            self.sessions.clone()
        }

        fn acquire(
            &self,
            name: &str,
            _mode: Mode,
            _codes: &Codes,
            _now: DateTime<Utc>,
        ) -> Acquired {
            self.acquired.lock().unwrap().push(name.to_string());
            let mut answers = self.answers.lock().unwrap();
            match answers.iter().position(|(n, _)| n == name) {
                Some(at) => answers.remove(at).1,
                None => Acquired::Failed(format!("no answer scripted for {name}")),
            }
        }

        fn begin_login(
            &self,
            _request: &LoginRequest,
            _now: DateTime<Utc>,
        ) -> Result<(LoginPrompt, LoginCompletion), String> {
            Err("not scripted".to_string())
        }
    }

    fn keeping(keys: &[&str]) -> Settings {
        Settings {
            keep: keys.iter().map(|k| k.to_string()).collect(),
            ..Settings::default()
        }
    }

    #[test]
    fn due_means_inside_the_lead_or_unknown() {
        let lead = Duration::minutes(5);
        assert!(is_due(None, now(), lead));
        assert!(is_due(Some(now() + Duration::minutes(5)), now(), lead));
        assert!(is_due(Some(now() - Duration::minutes(1)), now(), lead));
        assert!(!is_due(Some(now() + Duration::minutes(6)), now(), lead));
    }

    #[test]
    fn only_kept_sessions_that_are_due_are_renewed() {
        let provider = Scripted::new(
            "aws",
            vec![
                session("aws", "due", Status::Valid, Some(3)),
                session("aws", "lapsed", Status::Expired, Some(-10)),
                session("aws", "plenty", Status::Valid, Some(50)),
                session("aws", "not-kept", Status::Expired, None),
                session("aws", "gated", Status::NeedsCode, None),
            ],
        );
        provider.answer("due", Acquired::Ready(Material::default()));
        provider.answer("lapsed", Acquired::Ready(Material::default()));
        let keeper = Keeper::new(vec![provider.clone()]);

        let pass = keeper.tick(
            &keeping(&["aws:due", "aws:lapsed", "aws:plenty", "aws:gated"]),
            now(),
        );

        assert_eq!(*provider.acquired.lock().unwrap(), ["due", "lapsed"]);
        assert_eq!(
            pass.renewed,
            [
                SessionId::new("aws", "due"),
                SessionId::new("aws", "lapsed")
            ]
        );
        assert_eq!(pass.sessions.iter().filter(|s| s.kept).count(), 4);
        assert!(pass.logins_due.is_empty());
    }

    #[test]
    fn a_login_is_reported_once_until_the_session_works_again() {
        let provider = Scripted::new(
            "aws",
            vec![session("aws", "prod", Status::NeedsLogin, None)],
        );
        let keeper = Keeper::new(vec![provider.clone()]);
        let settings = keeping(&["aws:prod"]);

        assert_eq!(keeper.tick(&settings, now()).logins_due, ["prod"]);
        assert!(keeper.tick(&settings, now()).logins_due.is_empty());

        provider.answer("prod", Acquired::Ready(Material::default()));
        keeper.acquire(
            &SessionId::new("aws", "prod"),
            Mode::Refresh,
            &Codes::new(),
            now(),
        );
        assert_eq!(keeper.tick(&settings, now()).logins_due, ["prod"]);
    }

    #[test]
    fn a_login_needed_up_a_chain_is_reported_under_its_own_name() {
        let provider = Scripted::new(
            "aws",
            vec![session("aws", "prod-admin", Status::Expired, None)],
        );
        provider.answer(
            "prod-admin",
            Acquired::NeedsLogin(LoginRequest {
                key: "k".into(),
                label: "dev".into(),
            }),
        );
        let keeper = Keeper::new(vec![provider]);
        assert_eq!(
            keeper.tick(&keeping(&["aws:prod-admin"]), now()).logins_due,
            ["dev"]
        );
    }

    #[test]
    fn a_failed_renewal_marks_the_session_with_its_reason() {
        let provider = Scripted::new("aws", vec![session("aws", "prod", Status::Expired, None)]);
        provider.answer("prod", Acquired::Failed("network unreachable".into()));
        let keeper = Keeper::new(vec![provider]);
        let pass = keeper.tick(&keeping(&["aws:prod"]), now());
        assert_eq!(pass.sessions[0].status, Status::Error);
        assert_eq!(
            pass.sessions[0].error.as_deref(),
            Some("network unreachable")
        );
        assert!(pass.renewed.is_empty());
    }

    #[test]
    fn names_resolve_bare_when_unambiguous_and_by_key_otherwise() {
        let sessions = vec![
            session("aws", "prod", Status::Valid, None),
            session("gcp", "prod", Status::Valid, None),
            session("aws", "dev", Status::Valid, None),
        ];
        assert_eq!(resolve(&sessions, "dev").unwrap().id.key(), "aws:dev");
        assert_eq!(resolve(&sessions, "gcp:prod").unwrap().id.key(), "gcp:prod");
        assert_eq!(
            resolve(&sessions, "prod").unwrap_err(),
            "'prod' is ambiguous: aws:prod, gcp:prod"
        );
        assert_eq!(
            resolve(&sessions, "nope").unwrap_err(),
            "unknown session: nope"
        );
    }
}
