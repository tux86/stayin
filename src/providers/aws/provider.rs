//! AWS as a stayin provider: the profiles of the AWS config, presented as
//! sessions.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;

use super::add::AddProfile;
use super::api::Api;
use super::creds::{Credentials, iso};
use super::http::HttpApi;
use super::paths::AwsPaths;
use super::profiles::{Portal, Profile, SsoProfile, discover_named_portals, discover_profiles};
use super::resolve::{Outcome, Resolver};
use super::sigv4::percent_encode;
use super::{credfile, sso};
use crate::core::provider::{
    Acquired, AddFlow, CodeRequest, Codes, LoginCompletion, LoginPrompt, LoginRequest, Material,
    Mode, Provider, Selection,
};
use crate::core::session::{Fact, Login, Session, SessionId, Status, Tone};

pub const ID: &str = "aws";

const ACCESS_KEY: &str = "AWS_ACCESS_KEY_ID";
const SECRET_KEY: &str = "AWS_SECRET_ACCESS_KEY";
const SESSION_TOKEN: &str = "AWS_SESSION_TOKEN";

/// Variables that take precedence over a named profile.
const OVERRIDES: &[&str] = &[
    ACCESS_KEY,
    SECRET_KEY,
    SESSION_TOKEN,
    "AWS_SECURITY_TOKEN",
    "AWS_CREDENTIAL_EXPIRATION",
    "AWS_DEFAULT_PROFILE",
];

/// Guards against a `source_profile` cycle that config alone cannot rule out.
const MAX_CHAIN_DEPTH: usize = 8;

/// Separates the fields of a login key. Cannot appear in a config value.
const KEY_SEPARATOR: char = '\u{1f}';

pub struct AwsProvider {
    paths: AwsPaths,
    api: Arc<dyn Api>,
}

impl AwsProvider {
    pub fn new(paths: AwsPaths, api: Arc<dyn Api>) -> Self {
        Self { paths, api }
    }

    pub fn from_env() -> Self {
        Self::new(AwsPaths::from_env(), Arc::new(HttpApi::new()))
    }
}

/// The SSO profile a chain ultimately logs in through, if it has one.
///
/// A chain rooted in long-lived IAM keys has none: nothing about it expires
/// interactively, so it must never be reported as needing a login.
pub fn root_sso<'a>(profile: &'a Profile, all: &'a [Profile]) -> Option<&'a SsoProfile> {
    let mut current = Some(profile);
    for _ in 0..MAX_CHAIN_DEPTH {
        match current? {
            Profile::Sso(sso) => return Some(sso),
            Profile::Assume(assume) => {
                current = all.iter().find(|p| p.name() == assume.source_profile)
            }
        }
    }
    None
}

/// A portal, as a key that survives the trip through the provider contract.
pub fn login_request(portal: &Portal, label: &str) -> LoginRequest {
    let key = [
        portal.name.as_deref().unwrap_or(""),
        &portal.start_url,
        &portal.region,
    ]
    .join(&KEY_SEPARATOR.to_string());
    LoginRequest {
        key,
        label: label.to_string(),
    }
}

fn portal_of(paths: &AwsPaths, request: &LoginRequest) -> Result<Portal, String> {
    let mut fields = request.key.split(KEY_SEPARATOR);
    let (Some(name), Some(start_url), Some(region)) = (fields.next(), fields.next(), fields.next())
    else {
        return Err("this login request did not come from the AWS provider".to_string());
    };
    let name = (!name.is_empty()).then(|| name.to_string());
    // Scopes live in the config, not the key: read them where they are written.
    let scopes = discover_named_portals(paths)
        .into_iter()
        .find(|p| p.name == name)
        .and_then(|p| p.scopes);
    Ok(Portal {
        name,
        start_url: start_url.to_string(),
        region: region.to_string(),
        scopes,
    })
}

fn material(profile: &Profile, credentials: &Credentials) -> Material {
    let mut export = vec![
        (ACCESS_KEY.to_string(), credentials.access_key_id.clone()),
        (
            SECRET_KEY.to_string(),
            credentials.secret_access_key.clone(),
        ),
    ];
    // A long-lived key pair has no session token, and exporting an empty one
    // makes every signed request fail.
    if let Some(token) = &credentials.session_token {
        export.push((SESSION_TOKEN.to_string(), token.clone()));
    }

    let mut context = Vec::new();
    if let Some(at) = credentials.expires_at {
        context.push(("AWS_CREDENTIAL_EXPIRATION".to_string(), iso(at)));
    }
    // Only a region the profile itself declares. The portal's region is where
    // the login lives, not where the user works, and setting it would
    // override an AWS_REGION they set on purpose.
    if let Some(region) = profile.declared_region() {
        context.push(("AWS_REGION".to_string(), region.to_string()));
        context.push(("AWS_DEFAULT_REGION".to_string(), region.to_string()));
    }
    Material {
        export,
        context,
        expires_at: credentials.expires_at,
    }
}

fn exported<'a>(material: &'a Material, name: &str) -> Option<&'a str> {
    material
        .export
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn state(paths: &AwsPaths, profile: &Profile, all: &[Profile], now: Timestamp) -> Session {
    let root = root_sso(profile, all);
    let token =
        root.and_then(|sso_profile| sso::find_cached_token(paths, &sso_profile.portal(), now));
    let login = match (root, &token) {
        (None, _) => Login::NotNeeded,
        (Some(_), Some(token)) if token.can_renew(now) => Login::Renewable,
        (Some(_), Some(token)) if token.is_live(now) => Login::Until(token.expires_at),
        (Some(_), _) => Login::Required,
    };

    let credentials = credfile::read(paths, profile.name());
    let fresh = credentials
        .as_ref()
        .is_some_and(|c| c.fresh_for(SignedDuration::ZERO, now));
    let gated = matches!(profile, Profile::Assume(assume) if assume.mfa_serial.is_some());
    let status = if login == Login::Required {
        Status::NeedsLogin
    } else if gated && !fresh {
        // A gated role cannot be renewed silently, so say so up front rather
        // than looking healthy until the user asks for credentials.
        Status::NeedsCode
    } else if fresh {
        Status::Valid
    } else {
        Status::Expired
    };

    Session {
        id: SessionId::new(ID, profile.name()),
        kind: match profile {
            Profile::Sso(_) => "sso",
            Profile::Assume(_) => "role",
        },
        status,
        expires_at: credentials.and_then(|c| c.expires_at),
        login,
        scope: profile.account_id().map(str::to_string),
        facts: facts(profile),
        error: None,
        kept: false,
    }
}

fn facts(profile: &Profile) -> Vec<Fact> {
    let mut facts = Vec::new();
    let mut add = |label: &'static str, value: Option<&str>| {
        if let Some(value) = value {
            facts.push(Fact::plain(label, value));
        }
    };
    add("account", profile.account_id());
    add("role", profile.role_name());
    add("region", profile.region());
    match profile {
        Profile::Assume(assume) => {
            // Where the credentials that sign the AssumeRole call come from:
            // the first thing to check when a chained role misbehaves.
            add("via", Some(&assume.source_profile));
            add("mfa", assume.mfa_serial.as_deref());
        }
        Profile::Sso(sso_profile) => {
            facts.push(Fact {
                label: "portal",
                value: sso_profile.start_url.clone(),
                tone: Tone::Link,
            });
            if let Some(seconds) = sso_profile.duration_seconds {
                facts.push(Fact {
                    label: "duration",
                    value: format!(
                        "duration_seconds = {seconds} has no effect: the permission set decides"
                    ),
                    tone: Tone::Warning,
                });
            }
        }
    }
    facts
}

impl Provider for AwsProvider {
    fn id(&self) -> &'static str {
        ID
    }

    fn sessions(&self, now: Timestamp) -> Vec<Session> {
        let profiles = discover_profiles(&self.paths);
        profiles
            .iter()
            .map(|profile| state(&self.paths, profile, &profiles, now))
            .collect()
    }

    fn acquire(&self, name: &str, mode: Mode, codes: &Codes, now: Timestamp) -> Acquired {
        let profiles = discover_profiles(&self.paths);
        let Some(profile) = profiles.iter().find(|p| p.name() == name) else {
            return Acquired::Failed(format!("{name} is no longer in the AWS config"));
        };
        let resolver = Resolver::new(&self.paths, self.api.as_ref(), &profiles, codes, now);
        let outcome = match mode {
            Mode::Ensure => resolver.ensure(profile),
            Mode::Refresh => resolver.refresh(profile),
        };
        match outcome {
            Outcome::Ready(credentials) => Acquired::Ready(material(profile, &credentials)),
            Outcome::NeedsLogin(sso_profile) => {
                Acquired::NeedsLogin(login_request(&sso_profile.portal(), &sso_profile.name))
            }
            Outcome::NeedsMfa(assume) => Acquired::NeedsCode(CodeRequest {
                session: assume.name,
                hint: assume.mfa_serial,
            }),
            Outcome::Failed(error) => Acquired::Failed(error),
        }
    }

    fn begin_login(
        &self,
        request: &LoginRequest,
        now: Timestamp,
    ) -> Result<(LoginPrompt, LoginCompletion), String> {
        let portal = portal_of(&self.paths, request)?;
        let login = sso::start_device_login(self.api.as_ref(), &portal, now)
            .map_err(|error| format!("could not start the login: {error}"))?;
        let prompt = LoginPrompt {
            url: login.verification_uri.clone(),
            code: login.user_code.clone(),
            expires_at: login.expires_at,
        };

        let (paths, api) = (self.paths.clone(), Arc::clone(&self.api));
        let completion: LoginCompletion = Box::new(move |wait| {
            sso::complete_login(&paths, api.as_ref(), &portal, &login, now, wait)
        });
        Ok((prompt, completion))
    }

    /// An inherited `AWS_PROFILE` would have the SDK resolve that profile
    /// instead of the credentials handed over, and a stale `AWS_SESSION_TOKEN`
    /// would be paired with the new access key and rejected.
    fn inherits(&self, variable: &str) -> bool {
        !(matches!(
            variable,
            "AWS_PROFILE"
                | "AWS_DEFAULT_PROFILE"
                | "AWS_CREDENTIAL_EXPIRATION"
                | "AWS_SECURITY_TOKEN"
        ) || variable.starts_with("AWS_ACCESS_KEY")
            || variable.starts_with("AWS_SECRET")
            || variable.starts_with("AWS_SESSION"))
    }

    /// Name the profile rather than export its keys: the credentials file is
    /// what stayin keeps fresh, so the shell never holds a copy that expires.
    /// Keys already exported would win over the profile, so they go.
    fn selection(&self, name: &str) -> Option<Selection> {
        Some(Selection {
            set: vec![("AWS_PROFILE".to_string(), name.to_string())],
            unset: OVERRIDES.iter().map(|name| name.to_string()).collect(),
        })
    }

    /// The `credential_process` payload. `Expiration` matters: without it the
    /// SDK caches the credentials for the life of its process and keeps using
    /// them after they die.
    fn helper_output(&self, material: &Material) -> Option<String> {
        let mut payload = json!({
            "Version": 1,
            "AccessKeyId": exported(material, ACCESS_KEY)?,
            "SecretAccessKey": exported(material, SECRET_KEY)?,
        });
        if let Some(token) = exported(material, SESSION_TOKEN) {
            payload["SessionToken"] = json!(token);
        }
        if let Some(at) = material.expires_at {
            payload["Expiration"] = json!(iso(at));
        }
        Some(payload.to_string())
    }

    fn console_url(&self, material: &Material) -> Option<Result<String, String>> {
        let (Some(access_key_id), Some(secret_access_key)) = (
            exported(material, ACCESS_KEY),
            exported(material, SECRET_KEY),
        ) else {
            return Some(Err("these credentials cannot open the console".to_string()));
        };
        let Some(session_token) = exported(material, SESSION_TOKEN) else {
            return Some(Err(
                "the console needs temporary credentials, and these are long-lived keys"
                    .to_string(),
            ));
        };
        let credentials = Credentials {
            access_key_id: access_key_id.to_string(),
            secret_access_key: secret_access_key.to_string(),
            session_token: Some(session_token.to_string()),
            expires_at: material.expires_at,
        };
        Some(
            self.api
                .signin_token(&credentials)
                .map(|token| console_login_url(&token))
                .map_err(|e| e.to_string()),
        )
    }

    fn add_flow(&self) -> Option<Box<dyn AddFlow>> {
        Some(Box::new(AddProfile::new(
            self.paths.clone(),
            Arc::clone(&self.api),
        )))
    }
}

pub fn console_login_url(signin_token: &str) -> String {
    format!(
        "https://signin.aws.amazon.com/federation?Action=login&Issuer=stayin&Destination={}&SigninToken={}",
        percent_encode("https://console.aws.amazon.com/"),
        percent_encode(signin_token)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::aws::creds::parse_iso;
    use crate::providers::aws::testing::{FakeApi, temporary};

    const CONFIG: &str = "\
[sso-session main]
sso_start_url = https://acme.awsapps.com/start
sso_region = eu-west-1
sso_registration_scopes = sso:account:access

[profile dev]
sso_session = main
sso_account_id = 111111111111
sso_role_name = Developer
region = eu-west-3
duration_seconds = 43200

[profile prod]
role_arn = arn:aws:iam::333333333333:role/Admin
source_profile = dev

[profile locked]
role_arn = arn:aws:iam::333333333333:role/BreakGlass
source_profile = dev
mfa_serial = arn:aws:iam::333333333333:mfa/me

[profile deploy]
role_arn = arn:aws:iam::444444444444:role/Deploy
source_profile = ci
";

    fn now() -> Timestamp {
        parse_iso("2026-06-11T12:00:00Z").unwrap()
    }

    fn provider() -> (tempfile::TempDir, AwsProvider, Arc<FakeApi>) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        std::fs::write(&paths.config, CONFIG).unwrap();
        let api = Arc::new(FakeApi::default());
        (dir, AwsProvider::new(paths, api.clone()), api)
    }

    fn portal() -> Portal {
        Portal {
            name: Some("main".into()),
            start_url: "https://acme.awsapps.com/start".into(),
            region: "eu-west-1".into(),
            scopes: Some(vec!["sso:account:access".into()]),
        }
    }

    fn log_in(provider: &AwsProvider, hours: i64, renewable: bool) {
        let renewal = renewable.then(|| sso::Renewal {
            refresh_token: "r".into(),
            client_id: "c".into(),
            client_secret: "s".into(),
            registration_expires_at: None,
        });
        let token = sso::Token {
            access_token: "access".into(),
            expires_at: now() + SignedDuration::from_hours(hours),
            renewal,
        };
        sso::save_token(&provider.paths, &portal(), &token);
    }

    fn status_of(provider: &AwsProvider, name: &str) -> (Status, Login) {
        let session = provider
            .sessions(now())
            .into_iter()
            .find(|s| s.id.name == name)
            .unwrap();
        (session.status, session.login)
    }

    #[test]
    fn without_a_login_every_sso_rooted_session_needs_one() {
        let (_dir, provider, _) = provider();
        for name in ["dev", "prod", "locked"] {
            assert_eq!(
                status_of(&provider, name),
                (Status::NeedsLogin, Login::Required)
            );
        }
        // Rooted in long-lived keys: no login can ever be due.
        assert_eq!(
            status_of(&provider, "deploy"),
            (Status::Expired, Login::NotNeeded)
        );
    }

    #[test]
    fn a_login_alone_leaves_sessions_expired_and_gated_ones_waiting_for_a_code() {
        let (_dir, provider, _) = provider();
        log_in(&provider, 8, false);
        assert_eq!(
            status_of(&provider, "dev"),
            (
                Status::Expired,
                Login::Until(now() + SignedDuration::from_hours(8))
            )
        );
        assert_eq!(status_of(&provider, "prod").0, Status::Expired);
        assert_eq!(status_of(&provider, "locked").0, Status::NeedsCode);
    }

    #[test]
    fn fresh_credentials_are_valid_and_a_renewable_login_never_lapses() {
        let (_dir, provider, _) = provider();
        log_in(&provider, -1, true);
        credfile::write(
            &provider.paths,
            "dev",
            &temporary("ASIA", "2026-06-11T12:30:00Z"),
        )
        .unwrap();
        credfile::write(
            &provider.paths,
            "locked",
            &temporary("ASIA", "2026-06-11T12:30:00Z"),
        )
        .unwrap();
        assert_eq!(
            status_of(&provider, "dev"),
            (Status::Valid, Login::Renewable)
        );
        assert_eq!(status_of(&provider, "locked").0, Status::Valid);

        let dev = provider.sessions(now()).into_iter().next().unwrap();
        assert_eq!(dev.expires_at, parse_iso("2026-06-11T12:30:00Z"));
        assert_eq!(dev.scope.as_deref(), Some("111111111111"));
        assert_eq!(dev.kind, "sso");
    }

    #[test]
    fn facts_explain_a_session_including_a_setting_that_does_nothing() {
        let (_dir, provider, _) = provider();
        let sessions = provider.sessions(now());
        let labels = |name: &str| -> Vec<&str> {
            sessions
                .iter()
                .find(|s| s.id.name == name)
                .unwrap()
                .facts
                .iter()
                .map(|f| f.label)
                .collect()
        };
        assert_eq!(
            labels("dev"),
            ["account", "role", "region", "portal", "duration"]
        );
        assert_eq!(labels("locked"), ["account", "role", "via", "mfa"]);
        let duration = sessions[0].facts.last().unwrap();
        assert_eq!(duration.tone, Tone::Warning);
        assert!(duration.value.contains("43200 has no effect"));
    }

    #[test]
    fn acquiring_maps_every_outcome_onto_the_contract() {
        let (_dir, provider, api) = provider();
        let codes = Codes::new();

        let Acquired::NeedsLogin(request) = provider.acquire("prod", Mode::Ensure, &codes, now())
        else {
            panic!()
        };
        assert_eq!(request.label, "dev");
        assert_eq!(portal_of(&provider.paths, &request), Ok(portal()));

        log_in(&provider, 8, false);
        assert_eq!(
            provider.acquire("locked", Mode::Ensure, &codes, now()),
            Acquired::NeedsCode(CodeRequest {
                session: "locked".into(),
                hint: Some("arn:aws:iam::333333333333:mfa/me".into())
            })
        );
        assert!(
            matches!(provider.acquire("gone", Mode::Ensure, &codes, now()), Acquired::Failed(m) if m.contains("no longer"))
        );

        api.role_credentials
            .lock()
            .unwrap()
            .push_back(Ok(temporary("ASIA-DEV", "2026-06-11T13:00:00Z")));
        let Acquired::Ready(material) = provider.acquire("dev", Mode::Ensure, &codes, now()) else {
            panic!()
        };
        assert_eq!(
            material.export[0],
            ("AWS_ACCESS_KEY_ID".to_string(), "ASIA-DEV".to_string())
        );
        assert_eq!(material.export.len(), 3);
        assert_eq!(
            material.context,
            [
                (
                    "AWS_CREDENTIAL_EXPIRATION".to_string(),
                    "2026-06-11T13:00:00.000Z".to_string()
                ),
                ("AWS_REGION".to_string(), "eu-west-3".to_string()),
                ("AWS_DEFAULT_REGION".to_string(), "eu-west-3".to_string()),
            ]
        );
    }

    #[test]
    fn a_session_with_no_region_of_its_own_forces_none_on_commands() {
        let (_dir, provider, api) = provider();
        log_in(&provider, 8, false);
        credfile::write(
            &provider.paths,
            "dev",
            &temporary("ASIA-DEV", "2026-06-11T13:00:00Z"),
        )
        .unwrap();
        api.assume_role
            .lock()
            .unwrap()
            .push_back(Ok(temporary("ASIA-PROD", "2026-06-11T13:00:00Z")));
        let Acquired::Ready(material) =
            provider.acquire("prod", Mode::Ensure, &Codes::new(), now())
        else {
            panic!()
        };
        assert_eq!(material.context.len(), 1);
    }

    #[test]
    fn a_login_shows_the_code_and_caches_the_token_when_approved() {
        let (_dir, provider, api) = provider();
        api.create_token
            .lock()
            .unwrap()
            .push_back(Ok(crate::providers::aws::api::TokenResponse {
                access_token: "granted".into(),
                expires_in: Some(28_800),
                refresh_token: None,
            }));
        let request = login_request(&portal(), "dev");
        let (prompt, complete) = provider.begin_login(&request, now()).unwrap();
        assert_eq!(prompt.code, "ABCD-EFGH");
        assert_eq!(
            api.calls()[0],
            "register eu-west-1 scopes=sso:account:access"
        );

        complete(&mut |_| true).unwrap();
        assert_eq!(status_of(&provider, "dev").0, Status::Expired);
    }

    #[test]
    fn stale_aws_variables_do_not_reach_a_command() {
        let (_dir, provider, _) = provider();
        for blocked in [
            "AWS_PROFILE",
            "AWS_DEFAULT_PROFILE",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_SECURITY_TOKEN",
        ] {
            assert!(!provider.inherits(blocked), "{blocked}");
        }
        for kept in ["AWS_REGION", "AWS_PAGER", "PATH", "HOME"] {
            assert!(provider.inherits(kept), "{kept}");
        }
    }

    #[test]
    fn selecting_a_session_names_the_profile_and_clears_what_would_override_it() {
        let (_dir, provider, _) = provider();
        let selection = provider.selection("prod").unwrap();
        assert_eq!(
            selection.set,
            vec![("AWS_PROFILE".to_string(), "prod".to_string())]
        );
        assert!(selection.unset.contains(&"AWS_SESSION_TOKEN".to_string()));
        // Anything cleared from a shell is also kept away from `stayin run`.
        for variable in &selection.unset {
            assert!(!provider.inherits(variable), "{variable}");
        }
    }

    #[test]
    fn the_helper_payload_is_what_credential_process_expects() {
        let (_dir, provider, _) = provider();
        let material = material(
            &Profile::Sso(discover_sso(&provider)),
            &temporary("ASIA", "2026-06-11T13:00:00Z"),
        );
        let payload: serde_json::Value =
            serde_json::from_str(&provider.helper_output(&material).unwrap()).unwrap();
        assert_eq!(
            payload,
            json!({"Version": 1, "AccessKeyId": "ASIA", "SecretAccessKey": "secret", "SessionToken": "token", "Expiration": "2026-06-11T13:00:00.000Z"})
        );
    }

    fn discover_sso(provider: &AwsProvider) -> SsoProfile {
        match discover_profiles(&provider.paths)
            .into_iter()
            .next()
            .unwrap()
        {
            Profile::Sso(sso) => sso,
            Profile::Assume(_) => unreachable!("dev is an SSO profile"),
        }
    }

    #[test]
    fn the_console_opens_only_with_temporary_credentials() {
        let (_dir, provider, _) = provider();
        let profile = Profile::Sso(discover_sso(&provider));
        let url = provider
            .console_url(&material(
                &profile,
                &temporary("ASIA", "2026-06-11T13:00:00Z"),
            ))
            .unwrap()
            .unwrap();
        assert_eq!(
            url,
            "https://signin.aws.amazon.com/federation?Action=login&Issuer=stayin&Destination=https%3A%2F%2Fconsole.aws.amazon.com%2F&SigninToken=signin-token"
        );

        let keys = Credentials {
            access_key_id: "AKIA".into(),
            secret_access_key: "s".into(),
            session_token: None,
            expires_at: None,
        };
        assert!(
            provider
                .console_url(&material(&profile, &keys))
                .unwrap()
                .unwrap_err()
                .contains("temporary")
        );
    }
}
