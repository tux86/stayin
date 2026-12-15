//! A self-contained AWS for `STAYIN_DEMO`: sample profiles in a throwaway
//! directory and an `Api` that answers from memory.
//!
//! Nothing here reaches the network or the real `~/.aws`, so the dashboard
//! can be tried, recorded and screenshotted anywhere.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use chrono::{DateTime, Duration, Utc};

use super::api::*;
use super::creds::Credentials;
use super::paths::AwsPaths;
use super::profiles::discover_named_portals;
use super::provider::AwsProvider;
use super::{credfile, sso};

/// The sessions the demo starts out keeping alive.
pub const KEPT: [&str; 2] = ["aws:acme-dev", "aws:acme-staging"];

const CONFIG: &str = "\
[sso-session acme]
sso_start_url = https://acme.awsapps.com/start
sso_region = eu-west-1
sso_registration_scopes = sso:account:access

[sso-session analytics]
sso_start_url = https://acme-analytics.awsapps.com/start
sso_region = us-east-1

[profile acme-dev]
sso_session = acme
sso_account_id = 111111111111
sso_role_name = Developer
region = eu-west-1

[profile acme-staging]
sso_session = acme
sso_account_id = 222222222222
sso_role_name = Developer
region = eu-west-1

[profile acme-prod-readonly]
sso_session = acme
sso_account_id = 333333333333
sso_role_name = ReadOnly
region = eu-west-1

[profile acme-prod-admin]
role_arn = arn:aws:iam::333333333333:role/Admin
source_profile = acme-dev
mfa_serial = arn:aws:iam::111111111111:mfa/you
region = eu-west-1

[profile sandbox]
sso_session = acme
sso_account_id = 444444444444
sso_role_name = AdministratorAccess
region = eu-west-3

[profile data-platform]
sso_session = analytics
sso_account_id = 555555555555
sso_role_name = DataEngineer
region = us-east-1

[profile ci-deploy]
role_arn = arn:aws:iam::222222222222:role/Deploy
source_profile = ci
region = eu-west-1
";

fn demo_credentials(now: DateTime<Utc>, minutes: i64) -> Credentials {
    Credentials {
        access_key_id: "ASIADEMOEXAMPLE".to_string(),
        secret_access_key: "demo-secret-not-a-real-key".to_string(),
        session_token: Some("demo-session-token".to_string()),
        expires_at: Some(now + Duration::minutes(minutes)),
    }
}

/// Write the sample world under `dir` and return a provider pointed at it.
pub fn provider(dir: &Path, now: DateTime<Utc>) -> std::io::Result<AwsProvider> {
    let paths = AwsPaths::under(dir);
    std::fs::create_dir_all(dir)?;
    std::fs::write(&paths.config, CONFIG)?;
    std::fs::write(
        &paths.credentials,
        "[ci]\naws_access_key_id = AKIADEMOEXAMPLE\naws_secret_access_key = demo-secret-not-a-real-key\n",
    )?;

    // Signed in to the main portal, with a login that renews itself; the
    // analytics portal is left needing one.
    if let Some(portal) = discover_named_portals(&paths)
        .into_iter()
        .find(|p| p.name.as_deref() == Some("acme"))
    {
        let token = sso::Token {
            access_token: "demo-access-token".to_string(),
            expires_at: now + Duration::hours(8),
            renewal: Some(sso::Renewal {
                refresh_token: "demo-refresh-token".to_string(),
                client_id: "demo-client".to_string(),
                client_secret: "demo-client-secret".to_string(),
                registration_expires_at: None,
            }),
        };
        sso::save_token(&paths, &portal, &token);
    }
    for (profile, minutes) in [("acme-dev", 52), ("acme-staging", 9), ("sandbox", 31)] {
        credfile::write(&paths, profile, &demo_credentials(now, minutes))?;
    }
    Ok(AwsProvider::new(paths, Arc::new(DemoApi::default())))
}

/// How many times a login is polled before the demo "approves" it.
const POLLS_BEFORE_APPROVAL: u32 = 3;

#[derive(Default)]
pub struct DemoApi {
    polls: AtomicU32,
}

impl Api for DemoApi {
    fn register_client(
        &self,
        _region: &str,
        _scopes: Option<&[String]>,
    ) -> ApiResult<ClientRegistration> {
        Ok(ClientRegistration {
            client_id: "demo-client".into(),
            client_secret: "demo-client-secret".into(),
            expires_at: None,
        })
    }

    fn start_device_authorization(
        &self,
        _region: &str,
        _client: &ClientRegistration,
        start_url: &str,
    ) -> ApiResult<DeviceAuthorization> {
        self.polls.store(0, Ordering::SeqCst);
        // The shape AWS really returns: a long portal URL with the code in it.
        Ok(DeviceAuthorization {
            device_code: "demo-device-code".into(),
            user_code: "BRWS-DEMO".into(),
            verification_uri: format!(
                "{}/#/device?user_code=BRWS-DEMO",
                start_url.trim_end_matches('/')
            ),
            expires_in: 600,
            interval: 2,
        })
    }

    fn create_token(
        &self,
        _region: &str,
        _client_id: &str,
        _client_secret: &str,
        grant: Grant<'_>,
    ) -> ApiResult<TokenResponse> {
        let approved = match grant {
            Grant::RefreshToken(_) => true,
            // Stay pending for a few polls, so the login screen is seen.
            Grant::DeviceCode(_) => {
                self.polls.fetch_add(1, Ordering::SeqCst) >= POLLS_BEFORE_APPROVAL
            }
        };
        if !approved {
            return Err(ApiError::new("AuthorizationPendingException", ""));
        }
        Ok(TokenResponse {
            access_token: "demo-access-token".into(),
            expires_in: Some(28_800),
            refresh_token: Some("demo-refresh-token".into()),
        })
    }

    fn role_credentials(
        &self,
        _region: &str,
        _access_token: &str,
        _account_id: &str,
        _role_name: &str,
    ) -> ApiResult<Credentials> {
        Ok(demo_credentials(Utc::now(), 60))
    }

    fn list_accounts(
        &self,
        _region: &str,
        _access_token: &str,
        _next_token: Option<&str>,
    ) -> ApiResult<Page<Account>> {
        let account = |id: &str, name: &str, email: &str| Account {
            id: id.into(),
            name: name.into(),
            email: Some(email.into()),
        };
        Ok(Page {
            items: vec![
                account("111111111111", "Acme Development", "aws+dev@example.com"),
                account("222222222222", "Acme Staging", "aws+staging@example.com"),
                account("333333333333", "Acme Production", "aws+prod@example.com"),
                account("444444444444", "Acme Sandbox", "aws+sandbox@example.com"),
            ],
            next_token: None,
        })
    }

    fn list_account_roles(
        &self,
        _region: &str,
        _access_token: &str,
        _account_id: &str,
        _next_token: Option<&str>,
    ) -> ApiResult<Page<String>> {
        Ok(Page {
            items: vec![
                "AdministratorAccess".into(),
                "PowerUserAccess".into(),
                "ReadOnlyAccess".into(),
            ],
            next_token: None,
        })
    }

    fn assume_role(
        &self,
        _region: &str,
        _source: &Credentials,
        request: &AssumeRoleRequest,
    ) -> ApiResult<Credentials> {
        // One wrong code, so the demo can show a rejection being corrected.
        if request.token_code.as_deref() == Some("000000") {
            return Err(ApiError::new(
                "AccessDenied",
                "MultiFactorAuthentication failed with invalid MFA one time pass code",
            ));
        }
        Ok(demo_credentials(Utc::now(), 60))
    }

    fn signin_token(&self, _credentials: &Credentials) -> ApiResult<String> {
        Err(ApiError::transport("the demo has no console to open"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::provider::{Acquired, Codes, Mode, Provider, Step};
    use crate::core::session::Status;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-11T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn the_demo_world_shows_every_state_worth_showing() {
        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path(), now()).unwrap();
        let states: Vec<(String, Status)> = provider
            .sessions(now())
            .into_iter()
            .map(|s| (s.id.name, s.status))
            .collect();
        assert_eq!(
            states,
            [
                ("acme-dev".to_string(), Status::Valid),
                ("acme-staging".to_string(), Status::Valid),
                ("acme-prod-readonly".to_string(), Status::Expired),
                ("acme-prod-admin".to_string(), Status::NeedsCode),
                ("sandbox".to_string(), Status::Valid),
                ("data-platform".to_string(), Status::NeedsLogin),
                ("ci-deploy".to_string(), Status::Expired),
            ]
        );
        for kept in KEPT {
            assert!(
                states.iter().any(|(name, _)| format!("aws:{name}") == kept),
                "{kept}"
            );
        }
    }

    #[test]
    fn the_demo_answers_every_flow_offline() {
        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path(), now()).unwrap();
        let acquire =
            |name: &str, codes: &Codes| provider.acquire(name, Mode::Refresh, codes, now());

        assert!(matches!(
            acquire("acme-prod-readonly", &Codes::new()),
            Acquired::Ready(_)
        ));
        assert!(matches!(
            acquire("ci-deploy", &Codes::new()),
            Acquired::Ready(_)
        ));
        assert!(matches!(
            acquire("acme-prod-admin", &Codes::new()),
            Acquired::NeedsCode(_)
        ));
        let wrong = Codes::from([("acme-prod-admin".to_string(), "000000".to_string())]);
        assert!(matches!(
            acquire("acme-prod-admin", &wrong),
            Acquired::NeedsCode(_)
        ));
        let right = Codes::from([("acme-prod-admin".to_string(), "123456".to_string())]);
        assert!(matches!(
            acquire("acme-prod-admin", &right),
            Acquired::Ready(_)
        ));

        // A login is approved after a few polls, with no real waiting.
        let Acquired::NeedsLogin(request) = acquire("data-platform", &Codes::new()) else {
            panic!()
        };
        let (prompt, complete) = provider.begin_login(&request, now()).unwrap();
        assert_eq!(prompt.code, "BRWS-DEMO");
        let mut polls = 0;
        complete(&mut |_| {
            polls += 1;
            true
        })
        .unwrap();
        assert_eq!(polls, POLLS_BEFORE_APPROVAL);
        assert!(matches!(
            acquire("data-platform", &Codes::new()),
            Acquired::Ready(_)
        ));

        let mut flow = provider.add_flow().unwrap();
        assert!(
            matches!(flow.step(now()), Step::Choose { title, choices } if title.contains("portal") && choices.len() == 2)
        );
    }
}
