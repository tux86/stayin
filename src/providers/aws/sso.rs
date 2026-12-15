//! IAM Identity Center: the cached portal token, the device-authorization
//! login that obtains one, and the role credentials it is exchanged for.
//!
//! Everything here is scoped to a [`Portal`] or an [`SsoProfile`], never to
//! the credentials file: writing what comes back is the caller's job.

use std::path::PathBuf;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::api::{Api, ApiError, ClientRegistration, Grant};
use super::creds::{Credentials, Failure, parse_iso};
use super::ini;
use super::paths::AwsPaths;
use super::profiles::{Portal, SsoProfile, discover_named_portals};

/// What makes a login renewable without a browser, in the AWS CLI's own cache
/// format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renewal {
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
    pub registration_expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub access_token: String,
    pub expires_at: DateTime<Utc>,
    pub renewal: Option<Renewal>,
}

impl Token {
    /// True when the token can be renewed without a browser.
    pub fn can_renew(&self, now: DateTime<Utc>) -> bool {
        self.renewal
            .as_ref()
            .is_some_and(|r| r.registration_expires_at.is_none_or(|at| at > now))
    }

    pub fn is_live(&self, now: DateTime<Utc>) -> bool {
        self.expires_at > now
    }
}

// ── Token cache ──────────────────────────────────────────────────────────────

/// The AWS CLI keys its token cache by sso-session name when there is one and
/// by start URL otherwise. Using the same file means the two tools share a
/// login.
fn cache_file(paths: &AwsPaths, portal: &Portal) -> PathBuf {
    let key = portal.name.as_deref().unwrap_or(&portal.start_url);
    paths.sso_cache.join(format!(
        "{}.json",
        hex::encode(Sha1::digest(key.as_bytes()))
    ))
}

/// The portal plus every other `[sso-session]` naming the same place.
///
/// A config commonly gives each profile its own block, all pointing at one
/// start URL. The token is the portal's, not the block's, yet the cache is
/// keyed by block name — so without this each profile wants its own login.
fn siblings(paths: &AwsPaths, portal: &Portal) -> Vec<Portal> {
    let mut all = vec![portal.clone()];
    all.extend(
        discover_named_portals(paths)
            .into_iter()
            .filter(|other| other.name != portal.name && other.key() == portal.key()),
    );
    all
}

fn read_cache(paths: &AwsPaths, portal: &Portal) -> Option<Token> {
    let json: Value =
        serde_json::from_str(&std::fs::read_to_string(cache_file(paths, portal)).ok()?).ok()?;
    let text = |key: &str| {
        json.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let renewal = match (text("refreshToken"), text("clientId"), text("clientSecret")) {
        (Some(refresh_token), Some(client_id), Some(client_secret)) => Some(Renewal {
            refresh_token,
            client_id,
            client_secret,
            registration_expires_at: text("registrationExpiresAt").and_then(|at| parse_iso(&at)),
        }),
        _ => None,
    };
    Some(Token {
        access_token: text("accessToken")?,
        expires_at: parse_iso(&text("expiresAt")?)?,
        renewal,
    })
}

/// The best of several cached tokens for one portal: a live one first (the
/// longest-lived), then one that can be renewed, then whatever there is — an
/// expired token still says when the last login lapsed.
pub fn pick_token(tokens: Vec<Token>, now: DateTime<Utc>) -> Option<Token> {
    let longest_live = tokens
        .iter()
        .filter(|t| t.is_live(now))
        .max_by_key(|t| t.expires_at);
    longest_live
        .or_else(|| tokens.iter().find(|t| t.can_renew(now)))
        .or(tokens.first())
        .cloned()
}

/// The portal's cached token, from its own file or any sibling's.
pub fn find_cached_token(paths: &AwsPaths, portal: &Portal, now: DateTime<Utc>) -> Option<Token> {
    let tokens = siblings(paths, portal)
        .iter()
        .filter_map(|p| read_cache(paths, p))
        .collect();
    pick_token(tokens, now)
}

fn cli_timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Cache a token for the portal and every sibling naming the same place, so
/// one login serves them all — and the AWS CLI reading those files.
///
/// Failing to cache is not an error worth surfacing: the token still works for
/// this run.
pub fn save_token(paths: &AwsPaths, portal: &Portal, token: &Token) {
    for target in siblings(paths, portal) {
        let mut data = json!({
            "startUrl": target.start_url,
            "region": target.region,
            "accessToken": token.access_token,
            "expiresAt": cli_timestamp(token.expires_at),
        });
        if let Some(renewal) = &token.renewal {
            data["clientId"] = json!(renewal.client_id);
            data["clientSecret"] = json!(renewal.client_secret);
            data["refreshToken"] = json!(renewal.refresh_token);
            if let Some(at) = renewal.registration_expires_at {
                data["registrationExpiresAt"] = json!(cli_timestamp(at));
            }
        }
        let pretty = serde_json::to_string_pretty(&data).unwrap_or_default();
        let _ = ini::write_private(&cache_file(paths, &target), &pretty);
    }
}

/// Renew this early, so a token handed out is not about to lapse mid-call.
const RENEW_MARGIN_MINUTES: i64 = 5;

/// Refresh-token errors meaning the portal session is over: only a browser
/// login helps.
///
/// `InvalidRequestException` is in the list from observation, not from the
/// documentation: it is what Identity Center answers, to the AWS CLI as well,
/// for a refresh token whose portal session has ended. The request is built
/// here from cached values, so there is no user input for it to be about.
const SESSION_OVER: &[&str] = &[
    "InvalidRequestException",
    "InvalidGrantException",
    "ExpiredTokenException",
    "UnauthorizedClientException",
    "InvalidClientException",
    "AccessDeniedException",
];

/// The portal's token, renewed first when it is close to expiry and can be.
///
/// A renewal that AWS refuses outright drops the refresh token from the cache,
/// so the session reads as needing a login instead of promising a renewal that
/// cannot happen. A renewal that merely fails (network) changes nothing.
pub fn find_valid_token(
    paths: &AwsPaths,
    api: &dyn Api,
    portal: &Portal,
    now: DateTime<Utc>,
) -> Option<Token> {
    let token = find_cached_token(paths, portal, now)?;
    let live = token.is_live(now).then(|| token.clone());

    let renewal = match &token.renewal {
        Some(renewal)
            if token.can_renew(now)
                && token.expires_at - now <= Duration::minutes(RENEW_MARGIN_MINUTES) =>
        {
            renewal
        }
        _ => {
            // Borrowed from a sibling: copy it to this portal's own file, the
            // only one the AWS CLI reads for it.
            if let Some(live) = &live
                && read_cache(paths, portal).is_none_or(|own| own.access_token != live.access_token)
            {
                save_token(paths, portal, live);
            }
            return live;
        }
    };

    match api.create_token(
        &portal.region,
        &renewal.client_id,
        &renewal.client_secret,
        Grant::RefreshToken(&renewal.refresh_token),
    ) {
        Ok(response) => {
            let renewed = Token {
                access_token: response.access_token,
                expires_at: now + Duration::seconds(response.expires_in.unwrap_or(3600) as i64),
                renewal: Some(Renewal {
                    refresh_token: response
                        .refresh_token
                        .unwrap_or_else(|| renewal.refresh_token.clone()),
                    ..renewal.clone()
                }),
            };
            save_token(paths, portal, &renewed);
            Some(renewed)
        }
        Err(error) => {
            if SESSION_OVER.contains(&error.code.as_str()) {
                save_token(
                    paths,
                    portal,
                    &Token {
                        renewal: None,
                        ..token
                    },
                );
            }
            live
        }
    }
}

// ── Device-authorization login ───────────────────────────────────────────────

/// A login waiting for the user to approve it in a browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLogin {
    pub verification_uri: String,
    pub user_code: String,
    pub device_code: String,
    pub client: ClientRegistration,
    pub expires_at: DateTime<Utc>,
    pub interval: StdDuration,
}

pub fn start_device_login(
    api: &dyn Api,
    portal: &Portal,
    now: DateTime<Utc>,
) -> Result<DeviceLogin, ApiError> {
    // Registering with scopes is what makes AWS hand back a refresh token, as
    // the AWS CLI does for an [sso-session]. A bare start URL (the legacy
    // inline form) keeps the legacy, non-renewable login.
    let default_scopes = ["sso:account:access".to_string()];
    let scopes = portal
        .name
        .as_ref()
        .map(|_| portal.scopes.as_deref().unwrap_or(&default_scopes));

    let client = api.register_client(&portal.region, scopes)?;
    let auth = api.start_device_authorization(&portal.region, &client, &portal.start_url)?;
    Ok(DeviceLogin {
        verification_uri: auth.verification_uri,
        user_code: auth.user_code,
        device_code: auth.device_code,
        client,
        expires_at: now + Duration::seconds(auth.expires_in as i64),
        interval: StdDuration::from_secs(auth.interval),
    })
}

/// Poll until the user approves the device code, the code expires, or `wait`
/// says to stop.
///
/// `wait` sleeps for the given time and returns false if the login was
/// cancelled meanwhile. Time is counted from the waits themselves, so the loop
/// needs no clock of its own.
pub fn poll_for_token(
    api: &dyn Api,
    portal: &Portal,
    login: &DeviceLogin,
    now: DateTime<Utc>,
    wait: &mut dyn FnMut(StdDuration) -> bool,
) -> Result<Token, String> {
    let budget = (login.expires_at - now).to_std().unwrap_or_default();
    let mut waited = StdDuration::ZERO;

    while waited < budget {
        let pause = match api.create_token(
            &portal.region,
            &login.client.client_id,
            &login.client.client_secret,
            Grant::DeviceCode(&login.device_code),
        ) {
            Ok(response) => {
                let expires_at = now
                    + Duration::from_std(waited).unwrap_or_default()
                    + Duration::seconds(response.expires_in.unwrap_or(28_800) as i64);
                return Ok(Token {
                    access_token: response.access_token,
                    expires_at,
                    renewal: response.refresh_token.map(|refresh_token| Renewal {
                        refresh_token,
                        client_id: login.client.client_id.clone(),
                        client_secret: login.client.client_secret.clone(),
                        registration_expires_at: login.client.expires_at,
                    }),
                });
            }
            Err(error) if error.code == "AuthorizationPendingException" => login.interval,
            Err(error) if error.code == "SlowDownException" => {
                login.interval + StdDuration::from_secs(5)
            }
            Err(error) => return Err(format!("authorization failed: {error}")),
        };
        if !wait(pause) {
            return Err("login cancelled".to_string());
        }
        waited += pause;
    }
    Err("the device code expired before it was approved".to_string())
}

/// Wait for the user to approve the device code, then cache the token.
///
/// A login yields a portal token and nothing else: fetching credentials for a
/// particular profile is a separate step, so one flow serves both "this
/// session needs a login" and "let me browse this portal's accounts".
pub fn complete_login(
    paths: &AwsPaths,
    api: &dyn Api,
    portal: &Portal,
    login: &DeviceLogin,
    now: DateTime<Utc>,
    wait: &mut dyn FnMut(StdDuration) -> bool,
) -> Result<(), String> {
    let token = poll_for_token(api, portal, login, now, wait)?;
    save_token(paths, portal, &token);
    Ok(())
}

// ── Role credentials ─────────────────────────────────────────────────────────

/// Errors that genuinely mean "your cached token is no longer good".
const TOKEN_ERRORS: &[&str] = &[
    "UnauthorizedException",
    "ExpiredTokenException",
    "AccessDeniedException",
];
/// Errors about the role or account, not the token — a login changes nothing.
const ACCESS_ERRORS: &[&str] = &["ForbiddenException", "ResourceNotFoundException"];

pub fn classify_credentials_error(error: &ApiError, profile: &SsoProfile) -> Failure {
    if TOKEN_ERRORS.contains(&error.code.as_str()) {
        Failure::ExpiredToken(error.message.clone())
    } else if ACCESS_ERRORS.contains(&error.code.as_str()) {
        Failure::Denied(format!(
            "no access to {} in {}",
            profile.role_name, profile.account_id
        ))
    } else if error.message.is_empty() {
        Failure::Unavailable("could not reach AWS SSO".to_string())
    } else {
        Failure::Unavailable(error.message.clone())
    }
}

/// Fresh role credentials for an SSO profile, using its cached portal token.
/// `ExpiredToken` means a browser login is the only way forward.
pub fn fetch_credentials(
    paths: &AwsPaths,
    api: &dyn Api,
    profile: &SsoProfile,
    now: DateTime<Utc>,
) -> Result<Credentials, Failure> {
    let token = find_valid_token(paths, api, &profile.portal(), now)
        .ok_or_else(|| Failure::ExpiredToken("SSO login required".to_string()))?;
    api.role_credentials(
        &profile.sso_region,
        &token.access_token,
        &profile.account_id,
        &profile.role_name,
    )
    .map_err(|error| classify_credentials_error(&error, profile))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::aws::api::TokenResponse;
    use crate::providers::aws::testing::{FakeApi, temporary};

    fn at(text: &str) -> DateTime<Utc> {
        parse_iso(text).unwrap()
    }

    fn noon() -> DateTime<Utc> {
        at("2026-06-11T12:00:00Z")
    }

    fn portal(name: Option<&str>) -> Portal {
        Portal {
            name: name.map(str::to_string),
            start_url: "https://acme.awsapps.com/start".into(),
            region: "eu-west-1".into(),
            scopes: None,
        }
    }

    fn token(access: &str, expires: &str, renewable: bool) -> Token {
        Token {
            access_token: access.into(),
            expires_at: at(expires),
            renewal: renewable.then(|| Renewal {
                refresh_token: "refresh".into(),
                client_id: "client".into(),
                client_secret: "client-secret".into(),
                registration_expires_at: None,
            }),
        }
    }

    fn sandbox(config: &str) -> (tempfile::TempDir, AwsPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        std::fs::write(&paths.config, config).unwrap();
        (dir, paths)
    }

    const TWO_BLOCKS: &str = "\
[sso-session a]
sso_start_url = https://acme.awsapps.com/start
sso_region = eu-west-1
[sso-session b]
sso_start_url = https://acme.awsapps.com/start/
sso_region = eu-west-1
[sso-session elsewhere]
sso_start_url = https://other.awsapps.com/start
sso_region = eu-west-1
";

    #[test]
    fn the_cache_file_is_the_one_the_aws_cli_uses() {
        let paths = AwsPaths::under("/home/u/.aws");
        // SHA-1 of the session name when there is one, of the start URL otherwise.
        assert_eq!(
            cache_file(&paths, &portal(Some("my-sso"))),
            PathBuf::from("/home/u/.aws/sso/cache/0ad374308c5a4e22f723adf10145eafad7c4031c.json")
        );
        assert_eq!(
            cache_file(&paths, &portal(None)),
            PathBuf::from("/home/u/.aws/sso/cache/40169cea58ca6cbf23fb27b2542923fb5f524af0.json")
        );
    }

    #[test]
    fn a_saved_token_reads_back_in_the_cli_format() {
        let (_dir, paths) = sandbox("");
        let saved = token("access", "2026-06-11T20:00:00Z", true);
        save_token(&paths, &portal(Some("a")), &saved);

        let raw: Value = serde_json::from_str(
            &std::fs::read_to_string(cache_file(&paths, &portal(Some("a")))).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["expiresAt"], "2026-06-11T20:00:00Z");
        assert_eq!(raw["startUrl"], "https://acme.awsapps.com/start");
        assert_eq!(raw["refreshToken"], "refresh");
        assert_eq!(
            find_cached_token(&paths, &portal(Some("a")), noon()),
            Some(saved)
        );
    }

    #[test]
    fn a_live_token_beats_a_renewable_one_which_beats_a_dead_one() {
        let dead = token("dead", "2026-06-11T11:00:00Z", false);
        let renewable = token("renewable", "2026-06-11T11:30:00Z", true);
        let short = token("short", "2026-06-11T12:10:00Z", false);
        let long = token("long", "2026-06-11T18:00:00Z", false);
        let pick = |tokens: &[&Token]| {
            pick_token(tokens.iter().map(|t| (*t).clone()).collect(), noon())
                .map(|t| t.access_token)
        };
        assert_eq!(
            pick(&[&dead, &renewable, &short, &long]).as_deref(),
            Some("long")
        );
        assert_eq!(pick(&[&dead, &renewable]).as_deref(), Some("renewable"));
        assert_eq!(pick(&[&dead]).as_deref(), Some("dead"));
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn an_expired_registration_cannot_renew() {
        let mut expired = token("t", "2026-06-11T11:00:00Z", true);
        expired.renewal.as_mut().unwrap().registration_expires_at =
            Some(at("2026-06-11T11:59:00Z"));
        assert!(!expired.can_renew(noon()));
    }

    #[test]
    fn one_login_serves_every_block_naming_the_same_portal() {
        let (_dir, paths) = sandbox(TWO_BLOCKS);
        save_token(
            &paths,
            &portal(Some("a")),
            &token("shared", "2026-06-11T20:00:00Z", false),
        );

        let b = Portal {
            name: Some("b".into()),
            start_url: "https://acme.awsapps.com/start/".into(),
            ..portal(None)
        };
        assert_eq!(
            find_cached_token(&paths, &b, noon()).unwrap().access_token,
            "shared"
        );
        assert!(cache_file(&paths, &b).exists());

        let elsewhere = Portal {
            name: Some("elsewhere".into()),
            start_url: "https://other.awsapps.com/start".into(),
            ..portal(None)
        };
        assert_eq!(find_cached_token(&paths, &elsewhere, noon()), None);
    }

    #[test]
    fn a_token_with_plenty_of_life_is_used_as_is() {
        let (_dir, paths) = sandbox("");
        save_token(
            &paths,
            &portal(Some("a")),
            &token("fresh", "2026-06-11T20:00:00Z", true),
        );
        let api = FakeApi::default();
        assert_eq!(
            find_valid_token(&paths, &api, &portal(Some("a")), noon())
                .unwrap()
                .access_token,
            "fresh"
        );
        assert!(api.calls().is_empty());
    }

    #[test]
    fn a_token_about_to_lapse_is_renewed_and_cached() {
        let (_dir, paths) = sandbox("");
        save_token(
            &paths,
            &portal(Some("a")),
            &token("old", "2026-06-11T12:03:00Z", true),
        );
        let api = FakeApi::default();
        api.create_token
            .lock()
            .unwrap()
            .push_back(Ok(TokenResponse {
                access_token: "new".into(),
                expires_in: Some(3600),
                refresh_token: Some("refresh-2".into()),
            }));

        let renewed = find_valid_token(&paths, &api, &portal(Some("a")), noon()).unwrap();
        assert_eq!(renewed.access_token, "new");
        assert_eq!(renewed.expires_at, at("2026-06-11T13:00:00Z"));
        assert_eq!(api.calls(), ["token refresh=refresh"]);

        let cached = find_cached_token(&paths, &portal(Some("a")), noon()).unwrap();
        assert_eq!(cached.renewal.unwrap().refresh_token, "refresh-2");
    }

    #[test]
    fn a_refused_renewal_forgets_the_refresh_token() {
        let (_dir, paths) = sandbox("");
        save_token(
            &paths,
            &portal(Some("a")),
            &token("old", "2026-06-11T11:00:00Z", true),
        );
        let api = FakeApi::default();
        api.create_token
            .lock()
            .unwrap()
            .push_back(Err(ApiError::new("InvalidGrantException", "revoked")));

        assert_eq!(
            find_valid_token(&paths, &api, &portal(Some("a")), noon()),
            None
        );
        let cached = find_cached_token(&paths, &portal(Some("a")), noon()).unwrap();
        assert_eq!(cached.renewal, None);
    }

    #[test]
    fn an_ended_portal_session_reads_as_needing_a_login_not_as_renewable() {
        let (_dir, paths) = sandbox("");
        save_token(
            &paths,
            &portal(Some("a")),
            &token("old", "2026-06-11T05:00:00Z", true),
        );
        let api = FakeApi::default();
        api.create_token
            .lock()
            .unwrap()
            .push_back(Err(ApiError::new(
                "InvalidRequestException",
                "Invalid request",
            )));

        assert_eq!(
            find_valid_token(&paths, &api, &portal(Some("a")), noon()),
            None
        );
        let cached = find_cached_token(&paths, &portal(Some("a")), noon()).unwrap();
        assert!(!cached.can_renew(noon()));
    }

    #[test]
    fn a_renewal_that_merely_fails_keeps_everything() {
        let (_dir, paths) = sandbox("");
        save_token(
            &paths,
            &portal(Some("a")),
            &token("old", "2026-06-11T12:03:00Z", true),
        );
        let api = FakeApi::default();
        api.create_token
            .lock()
            .unwrap()
            .push_back(Err(ApiError::transport("offline")));

        // Still live for three minutes, so it is handed out.
        assert_eq!(
            find_valid_token(&paths, &api, &portal(Some("a")), noon())
                .unwrap()
                .access_token,
            "old"
        );
        assert!(
            find_cached_token(&paths, &portal(Some("a")), noon())
                .unwrap()
                .renewal
                .is_some()
        );
    }

    #[test]
    fn a_named_session_registers_with_scopes_and_a_bare_url_does_not() {
        let api = FakeApi::default();
        let login = start_device_login(&api, &portal(Some("a")), noon()).unwrap();
        start_device_login(&api, &portal(None), noon()).unwrap();
        assert_eq!(login.user_code, "ABCD-EFGH");
        assert_eq!(login.expires_at, at("2026-06-11T12:10:00Z"));
        assert_eq!(
            api.calls()[0],
            "register eu-west-1 scopes=sso:account:access"
        );
        assert_eq!(api.calls()[2], "register eu-west-1 scopes=-");
    }

    #[test]
    fn polling_waits_through_pending_and_slow_down_then_succeeds() {
        let api = FakeApi::default();
        {
            let mut answers = api.create_token.lock().unwrap();
            answers.push_back(Err(ApiError::new("AuthorizationPendingException", "")));
            answers.push_back(Err(ApiError::new("SlowDownException", "")));
            answers.push_back(Ok(TokenResponse {
                access_token: "granted".into(),
                expires_in: Some(28_800),
                refresh_token: Some("r".into()),
            }));
        }
        let login = start_device_login(&api, &portal(Some("a")), noon()).unwrap();
        let mut waits = Vec::new();
        let token = poll_for_token(&api, &portal(Some("a")), &login, noon(), &mut |pause| {
            waits.push(pause.as_secs());
            true
        })
        .unwrap();

        assert_eq!(waits, [5, 10]);
        assert_eq!(token.access_token, "granted");
        // Eight hours from when it was granted, fifteen seconds in.
        assert_eq!(token.expires_at, at("2026-06-11T20:00:15Z"));
        assert_eq!(token.renewal.unwrap().client_id, "client");
    }

    #[test]
    fn polling_stops_when_cancelled_refused_or_out_of_time() {
        let pending = || Err(ApiError::new("AuthorizationPendingException", ""));
        let api = FakeApi::default();
        let login = start_device_login(&api, &portal(Some("a")), noon()).unwrap();

        api.create_token.lock().unwrap().push_back(pending());
        assert_eq!(
            poll_for_token(&api, &portal(Some("a")), &login, noon(), &mut |_| false),
            Err("login cancelled".to_string())
        );

        api.create_token
            .lock()
            .unwrap()
            .push_back(Err(ApiError::new("AccessDeniedException", "user said no")));
        let refused =
            poll_for_token(&api, &portal(Some("a")), &login, noon(), &mut |_| true).unwrap_err();
        assert!(refused.contains("user said no"));

        // 600 seconds of budget at 5 seconds a poll.
        api.create_token
            .lock()
            .unwrap()
            .extend((0..200).map(|_| pending()));
        let expired =
            poll_for_token(&api, &portal(Some("a")), &login, noon(), &mut |_| true).unwrap_err();
        assert!(expired.contains("expired"));
        assert_eq!(api.create_token.lock().unwrap().len(), 80);
    }

    fn profile() -> SsoProfile {
        SsoProfile {
            name: "dev".into(),
            start_url: "https://acme.awsapps.com/start".into(),
            account_id: "111111111111".into(),
            role_name: "Developer".into(),
            sso_region: "eu-west-1".into(),
            region: None,
            session: Some("a".into()),
            scopes: None,
            duration_seconds: None,
        }
    }

    #[test]
    fn only_token_errors_ask_for_a_login() {
        let classify = |code: &str, message: &str| {
            classify_credentials_error(&ApiError::new(code, message), &profile())
        };
        assert_eq!(
            classify("UnauthorizedException", "bad token"),
            Failure::ExpiredToken("bad token".into())
        );
        assert_eq!(
            classify("ForbiddenException", "x"),
            Failure::Denied("no access to Developer in 111111111111".into())
        );
        assert_eq!(
            classify("", "could not reach AWS: dns"),
            Failure::Unavailable("could not reach AWS: dns".into())
        );
        assert_eq!(
            classify("Http500", ""),
            Failure::Unavailable("could not reach AWS SSO".into())
        );
    }

    #[test]
    fn credentials_need_a_token_and_use_the_portal_region() {
        let (_dir, paths) = sandbox("");
        let api = FakeApi::default();
        assert_eq!(
            fetch_credentials(&paths, &api, &profile(), noon()),
            Err(Failure::ExpiredToken("SSO login required".into()))
        );

        save_token(
            &paths,
            &portal(Some("a")),
            &token("access", "2026-06-11T20:00:00Z", false),
        );
        let creds = temporary("ASIA", "2026-06-11T13:00:00Z");
        api.role_credentials
            .lock()
            .unwrap()
            .push_back(Ok(creds.clone()));
        assert_eq!(
            fetch_credentials(&paths, &api, &profile(), noon()),
            Ok(creds)
        );
        assert_eq!(
            api.calls(),
            ["role-credentials eu-west-1 access 111111111111 Developer"]
        );
    }
}
