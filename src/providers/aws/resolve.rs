//! One way in for "give me usable credentials for this profile", whatever
//! kind of profile it is.
//!
//! SSO profiles fetch role credentials with the cached portal token. Chained
//! profiles resolve their `source_profile` first — recursively, reusing
//! credentials that are still good — and then call `sts:AssumeRole`. Callers
//! branch on one outcome type instead of knowing how a profile gets its
//! credentials.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};

use super::api::Api;
use super::creds::{Credentials, Failure};
use super::paths::AwsPaths;
use super::profiles::{AssumeProfile, Profile, SsoProfile};
use super::{assume, credfile, sso};

const DEFAULT_STS_REGION: &str = "us-east-1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ready(Credentials),
    /// A browser login is due — for this profile, which may be further up the chain.
    NeedsLogin(SsoProfile),
    /// An MFA code is needed — for this profile, which may be further up the chain.
    NeedsMfa(AssumeProfile),
    Failed(String),
}

impl Outcome {
    /// A one-line explanation, for the command line and the status line.
    pub fn describe(&self) -> String {
        match self {
            Outcome::Ready(_) => "ok".to_string(),
            Outcome::NeedsLogin(profile) => format!("SSO login required for {}", profile.name),
            Outcome::NeedsMfa(profile) => format!("MFA code required for {}", profile.name),
            Outcome::Failed(error) => error.clone(),
        }
    }
}

pub struct Resolver<'a> {
    pub paths: &'a AwsPaths,
    pub api: &'a dyn Api,
    /// The known profiles, so a chain resolves without re-reading the config.
    pub profiles: &'a [Profile],
    /// MFA codes by profile name. Keyed, because a chain can cross two gated
    /// roles and a TOTP is single-use: replaying one profile's code at the
    /// next hop is rejected with an error that reads like a permissions problem.
    pub mfa_codes: &'a HashMap<String, String>,
    /// How much life credentials must have left to count as usable.
    pub lead: SignedDuration,
    pub now: Timestamp,
    /// Profiles being resolved, so a `source_profile` loop cannot recurse forever.
    visiting: RefCell<HashSet<String>>,
}

impl<'a> Resolver<'a> {
    pub fn new(
        paths: &'a AwsPaths,
        api: &'a dyn Api,
        profiles: &'a [Profile],
        mfa_codes: &'a HashMap<String, String>,
        now: Timestamp,
    ) -> Self {
        Self {
            paths,
            api,
            profiles,
            mfa_codes,
            lead: SignedDuration::from_mins(1),
            now,
            visiting: RefCell::default(),
        }
    }

    /// Credentials that are usable right now, fetching only when the cached
    /// ones are missing, expired or about to expire.
    pub fn ensure(&self, profile: &Profile) -> Outcome {
        match credfile::read(self.paths, profile.name()) {
            Some(cached) if cached.fresh_for(self.lead, self.now) => Outcome::Ready(cached),
            _ => self.refresh(profile),
        }
    }

    /// Fetch new credentials for a profile, whatever it takes, and cache them.
    pub fn refresh(&self, profile: &Profile) -> Outcome {
        if !self
            .visiting
            .borrow_mut()
            .insert(profile.name().to_string())
        {
            return Outcome::Failed(format!(
                "source_profile chain loops at '{}'",
                profile.name()
            ));
        }
        let outcome = self.fetch(profile);
        self.visiting.borrow_mut().remove(profile.name());
        outcome
    }

    fn fetch(&self, profile: &Profile) -> Outcome {
        let result = match profile {
            Profile::Sso(sso_profile) => {
                sso::fetch_credentials(self.paths, self.api, sso_profile, self.now)
            }
            Profile::Assume(assume_profile) => {
                // Asking STS without the code just returns AccessDenied, so
                // check here and let the caller prompt for one.
                let mfa_code = self.mfa_codes.get(&assume_profile.name).map(String::as_str);
                if assume_profile.mfa_serial.is_some() && mfa_code.is_none() {
                    return Outcome::NeedsMfa(assume_profile.clone());
                }
                let source = match self.source_credentials(assume_profile) {
                    Outcome::Ready(credentials) => credentials,
                    other => return other,
                };
                assume::assume(
                    self.api,
                    assume_profile,
                    &source,
                    self.sts_region(assume_profile),
                    mfa_code,
                )
            }
        };

        match (result, profile) {
            (Ok(credentials), _) => match credfile::write(self.paths, profile.name(), &credentials)
            {
                Ok(()) => Outcome::Ready(credentials),
                Err(error) => Outcome::Failed(format!(
                    "could not write {}: {error}",
                    self.paths.credentials.display()
                )),
            },
            (Err(Failure::ExpiredToken(_)), Profile::Sso(sso_profile)) => {
                Outcome::NeedsLogin(sso_profile.clone())
            }
            (Err(Failure::MfaRequired(_)), Profile::Assume(assume_profile)) => {
                Outcome::NeedsMfa(assume_profile.clone())
            }
            (Err(failure), _) => Outcome::Failed(failure.message().to_string()),
        }
    }

    fn find(&self, name: &str) -> Option<&'a Profile> {
        self.profiles.iter().find(|p| p.name() == name)
    }

    /// Credentials to sign a chained profile's AssumeRole call with: another
    /// managed profile (resolved the same way, so chains of any depth work),
    /// or a plain section of the credentials file holding long-lived keys.
    fn source_credentials(&self, profile: &AssumeProfile) -> Outcome {
        if let Some(managed) = self.find(&profile.source_profile) {
            return self.ensure(managed);
        }
        match credfile::read(self.paths, &profile.source_profile) {
            Some(keys) => Outcome::Ready(keys),
            None => Outcome::Failed(format!(
                "source_profile '{}' has no credentials in the AWS config or credentials file",
                profile.source_profile
            )),
        }
    }

    /// The region the STS call is signed for.
    fn sts_region(&self, profile: &'a AssumeProfile) -> &'a str {
        profile
            .region
            .as_deref()
            .or_else(|| self.find(&profile.source_profile).and_then(Profile::region))
            .unwrap_or(DEFAULT_STS_REGION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::aws::api::ApiError;
    use crate::providers::aws::creds::parse_iso;
    use crate::providers::aws::profiles::discover_profiles;
    use crate::providers::aws::testing::{FakeApi, temporary};

    const CONFIG: &str = "\
[sso-session main]
sso_start_url = https://acme.awsapps.com/start
sso_region = eu-west-1

[profile dev]
sso_session = main
sso_account_id = 1
sso_role_name = Developer

[profile prod]
role_arn = arn:aws:iam::3:role/Admin
source_profile = dev
region = eu-west-3

[profile locked]
role_arn = arn:aws:iam::3:role/BreakGlass
source_profile = prod
mfa_serial = arn:aws:iam::3:mfa/me

[profile from-keys]
role_arn = arn:aws:iam::4:role/Deploy
source_profile = ci

[profile ghost]
role_arn = arn:aws:iam::4:role/Deploy
source_profile = nowhere

[profile loop-a]
role_arn = arn:aws:iam::5:role/A
source_profile = loop-b

[profile loop-b]
role_arn = arn:aws:iam::5:role/B
source_profile = loop-a
";

    struct World {
        _dir: tempfile::TempDir,
        paths: AwsPaths,
        api: FakeApi,
        profiles: Vec<Profile>,
        codes: HashMap<String, String>,
    }

    fn now() -> Timestamp {
        parse_iso("2026-06-11T12:00:00Z").unwrap()
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        std::fs::write(&paths.config, CONFIG).unwrap();
        let profiles = discover_profiles(&paths);
        World {
            _dir: dir,
            paths,
            api: FakeApi::default(),
            profiles,
            codes: HashMap::new(),
        }
    }

    impl World {
        fn logged_in(self) -> Self {
            let portal = match &self.profiles[0] {
                Profile::Sso(dev) => dev.portal(),
                _ => unreachable!(),
            };
            let token = sso::Token {
                access_token: "access".into(),
                expires_at: now() + SignedDuration::from_hours(8),
                renewal: None,
            };
            sso::save_token(&self.paths, &portal, &token);
            self
        }

        fn resolver(&self) -> Resolver<'_> {
            Resolver::new(&self.paths, &self.api, &self.profiles, &self.codes, now())
        }

        fn profile(&self, name: &str) -> &Profile {
            self.profiles.iter().find(|p| p.name() == name).unwrap()
        }

        fn sso_answers(&self, key: &str) {
            self.api
                .role_credentials
                .lock()
                .unwrap()
                .push_back(Ok(temporary(key, "2026-06-11T13:00:00Z")));
        }

        fn sts_answers(&self, key: &str) {
            self.api
                .assume_role
                .lock()
                .unwrap()
                .push_back(Ok(temporary(key, "2026-06-11T13:00:00Z")));
        }
    }

    #[test]
    fn an_sso_profile_without_a_login_asks_for_one() {
        let world = world();
        let outcome = world.resolver().ensure(world.profile("dev"));
        assert!(matches!(&outcome, Outcome::NeedsLogin(p) if p.name == "dev"));
        assert_eq!(outcome.describe(), "SSO login required for dev");
    }

    #[test]
    fn fetched_credentials_are_cached_and_then_reused() {
        let world = world().logged_in();
        world.sso_answers("ASIA-DEV");

        let first = world.resolver().ensure(world.profile("dev"));
        assert!(matches!(&first, Outcome::Ready(c) if c.access_key_id == "ASIA-DEV"));
        // Nothing queued for a second call: reuse is the only way this passes.
        assert_eq!(world.resolver().ensure(world.profile("dev")), first);
        assert_eq!(world.api.calls().len(), 1);
    }

    #[test]
    fn credentials_about_to_expire_are_fetched_again() {
        let world = world().logged_in();
        credfile::write(
            &world.paths,
            "dev",
            &temporary("STALE", "2026-06-11T12:00:30Z"),
        )
        .unwrap();
        world.sso_answers("FRESH");
        assert!(
            matches!(world.resolver().ensure(world.profile("dev")), Outcome::Ready(c) if c.access_key_id == "FRESH")
        );
    }

    #[test]
    fn refresh_fetches_even_when_the_cache_is_good() {
        let world = world().logged_in();
        credfile::write(
            &world.paths,
            "dev",
            &temporary("GOOD", "2026-06-11T13:00:00Z"),
        )
        .unwrap();
        world.sso_answers("NEWER");
        assert!(
            matches!(world.resolver().refresh(world.profile("dev")), Outcome::Ready(c) if c.access_key_id == "NEWER")
        );
    }

    #[test]
    fn a_chain_resolves_its_source_first_and_signs_for_its_own_region() {
        let world = world().logged_in();
        world.sso_answers("ASIA-DEV");
        world.sts_answers("ASIA-PROD");

        let outcome = world.resolver().ensure(world.profile("prod"));
        assert!(matches!(outcome, Outcome::Ready(c) if c.access_key_id == "ASIA-PROD"));
        assert_eq!(
            world.api.calls(),
            [
                "role-credentials eu-west-1 access 1 Developer",
                "assume eu-west-3 arn:aws:iam::3:role/Admin as stayin-prod with ASIA-DEV code=-",
            ]
        );
        assert_eq!(
            credfile::read(&world.paths, "dev").unwrap().access_key_id,
            "ASIA-DEV"
        );
        assert_eq!(
            credfile::read(&world.paths, "prod").unwrap().access_key_id,
            "ASIA-PROD"
        );
    }

    #[test]
    fn a_login_needed_up_the_chain_names_the_profile_that_needs_it() {
        let world = world();
        assert!(
            matches!(world.resolver().ensure(world.profile("prod")), Outcome::NeedsLogin(p) if p.name == "dev")
        );
    }

    #[test]
    fn an_mfa_gated_role_asks_before_calling_sts() {
        let world = world().logged_in();
        let outcome = world.resolver().ensure(world.profile("locked"));
        assert!(matches!(outcome, Outcome::NeedsMfa(p) if p.name == "locked"));
        assert!(world.api.calls().is_empty());
    }

    #[test]
    fn an_mfa_code_goes_only_to_the_profile_it_was_given_for() {
        let mut world = world().logged_in();
        world.codes.insert("locked".into(), "123456".into());
        world.sso_answers("ASIA-DEV");
        world.sts_answers("ASIA-PROD");
        world.sts_answers("ASIA-LOCKED");

        assert!(
            matches!(world.resolver().ensure(world.profile("locked")), Outcome::Ready(c) if c.access_key_id == "ASIA-LOCKED")
        );
        let calls = world.api.calls();
        assert!(calls[1].ends_with("with ASIA-DEV code=-"));
        assert!(calls[2].ends_with("as stayin-locked with ASIA-PROD code=123456"));
        // The gated role has no region of its own, so it signs for its source's.
        assert!(calls[2].starts_with("assume eu-west-3 "));
    }

    #[test]
    fn a_rejected_mfa_code_asks_again() {
        let mut world = world().logged_in();
        world.codes.insert("locked".into(), "000000".into());
        credfile::write(
            &world.paths,
            "prod",
            &temporary("ASIA-PROD", "2026-06-11T13:00:00Z"),
        )
        .unwrap();
        world
            .api
            .assume_role
            .lock()
            .unwrap()
            .push_back(Err(ApiError::new(
                "AccessDenied",
                "MultiFactorAuthentication failed",
            )));
        assert!(
            matches!(world.resolver().ensure(world.profile("locked")), Outcome::NeedsMfa(p) if p.name == "locked")
        );
    }

    #[test]
    fn a_chain_can_start_from_long_lived_keys() {
        let world = world();
        std::fs::write(
            &world.paths.credentials,
            "[ci]\naws_access_key_id = AKIA-CI\naws_secret_access_key = s\n",
        )
        .unwrap();
        world.sts_answers("ASIA-DEPLOY");
        assert!(
            matches!(world.resolver().ensure(world.profile("from-keys")), Outcome::Ready(c) if c.access_key_id == "ASIA-DEPLOY")
        );
        assert_eq!(
            world.api.calls(),
            ["assume us-east-1 arn:aws:iam::4:role/Deploy as stayin-from-keys with AKIA-CI code=-"]
        );
    }

    #[test]
    fn a_missing_source_and_a_loop_fail_with_a_reason() {
        let world = world();
        assert!(
            matches!(world.resolver().ensure(world.profile("ghost")), Outcome::Failed(m) if m.contains("'nowhere' has no credentials"))
        );
        assert!(
            matches!(world.resolver().ensure(world.profile("loop-a")), Outcome::Failed(m) if m.contains("loops at 'loop-a'"))
        );
    }

    #[test]
    fn a_denied_role_is_an_error_not_a_login() {
        let world = world().logged_in();
        world
            .api
            .role_credentials
            .lock()
            .unwrap()
            .push_back(Err(ApiError::new("ForbiddenException", "no")));
        assert_eq!(
            world.resolver().ensure(world.profile("dev")),
            Outcome::Failed("no access to Developer in 1".into())
        );
    }
}
