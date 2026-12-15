//! Adding a profile by asking the SSO portal what it actually grants.
//!
//! The AWS config only lists the account and role pairs someone already wrote
//! down. The portal itself knows which ones you have, which is what makes
//! "add a session" possible without hand-editing config first.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::api::{Account, Api, collect_pages};
use super::paths::AwsPaths;
use super::profiles::{
    Portal, Profile, discover_portals, discover_profile_names, discover_profiles,
    sso_profile_entries, suggest_profile_name, write_profile,
};
use super::provider::login_request;
use super::sso;
use crate::core::provider::{AddFlow, Choice, Step};

pub struct AddProfile {
    paths: AwsPaths,
    api: Arc<dyn Api>,
    portals: Vec<Portal>,
    portal: Option<Portal>,
    /// A valid portal token, once a login has produced one.
    access_token: Option<String>,
    accounts: Option<Vec<Account>>,
    account: Option<Account>,
    roles: Option<Vec<String>>,
    role: Option<String>,
    done: Option<String>,
}

impl AddProfile {
    pub fn new(paths: AwsPaths, api: Arc<dyn Api>) -> Self {
        let portals = discover_portals(&paths);
        Self {
            paths,
            api,
            portals,
            portal: None,
            access_token: None,
            accounts: None,
            account: None,
            roles: None,
            role: None,
            done: None,
        }
    }

    /// The region to give the new profile: whatever its portal's profiles
    /// already use, else the portal's own.
    fn default_region(&self, portal: &Portal) -> String {
        discover_profiles(&self.paths)
            .iter()
            .find_map(|profile| match profile {
                Profile::Sso(existing) if existing.start_url == portal.start_url => {
                    existing.region.clone()
                }
                _ => None,
            })
            .unwrap_or_else(|| portal.region.clone())
    }

    fn suggested_name(&self) -> String {
        let account = self
            .account
            .as_ref()
            .map(Account::label)
            .unwrap_or_default();
        suggest_profile_name(account, self.role.as_deref().unwrap_or_default())
    }
}

/// AWS accepts more, but these are the characters that stay readable in the
/// config and on a shell.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@-".contains(c))
}

impl AddFlow for AddProfile {
    fn step(&mut self, now: DateTime<Utc>) -> Step {
        if let Some(message) = &self.done {
            return Step::Done(message.clone());
        }

        let portal = match (&self.portal, self.portals.as_slice()) {
            (Some(portal), _) => portal.clone(),
            (None, []) => {
                return Step::Failed(
                    "No SSO portal in the AWS config — add an [sso-session] block first."
                        .to_string(),
                );
            }
            // With a single portal there is nothing to choose.
            (None, [only]) => {
                self.portal = Some(only.clone());
                only.clone()
            }
            (None, several) => {
                return Step::Choose {
                    title: "Add a session — choose an SSO portal".to_string(),
                    choices: several
                        .iter()
                        .enumerate()
                        .map(|(index, p)| Choice {
                            value: index.to_string(),
                            label: p.label().to_string(),
                            hint: Some(p.region.clone()),
                        })
                        .collect(),
                };
            }
        };

        let access_token = match &self.access_token {
            Some(token) => token.clone(),
            None => match sso::find_valid_token(&self.paths, self.api.as_ref(), &portal, now) {
                Some(token) => self.access_token.insert(token.access_token).clone(),
                None => return Step::NeedsLogin(login_request(&portal, portal.label())),
            },
        };

        if self.accounts.is_none() {
            match collect_pages(|next| self.api.list_accounts(&portal.region, &access_token, next))
            {
                Ok(found) if found.is_empty() => {
                    return Step::Failed("This SSO portal grants you no accounts.".to_string());
                }
                Ok(mut found) => {
                    found.sort_by_key(|account| account.label().to_lowercase());
                    self.accounts = Some(found);
                }
                Err(error) => return Step::Failed(format!("Could not list accounts: {error}")),
            }
        }

        let Some(account) = self.account.clone() else {
            return Step::Choose {
                title: "Add a session — choose an account".to_string(),
                choices: self
                    .accounts
                    .iter()
                    .flatten()
                    .map(|a| Choice {
                        value: a.id.clone(),
                        label: a.label().to_string(),
                        hint: Some(a.id.clone()),
                    })
                    .collect(),
            };
        };

        if self.roles.is_none() {
            match collect_pages(|next| {
                self.api
                    .list_account_roles(&portal.region, &access_token, &account.id, next)
            }) {
                Ok(found) if found.is_empty() => {
                    return Step::Failed(format!("You have no roles in {}.", account.label()));
                }
                Ok(mut found) => {
                    found.sort_by_key(|role| role.to_lowercase());
                    self.roles = Some(found);
                }
                Err(error) => return Step::Failed(format!("Could not list roles: {error}")),
            }
        }

        let Some(role) = self.role.clone() else {
            return Step::Choose {
                title: format!("Add a session — choose a role in {}", account.label()),
                choices: self
                    .roles
                    .iter()
                    .flatten()
                    .map(|r| Choice {
                        value: r.clone(),
                        label: r.clone(),
                        hint: None,
                    })
                    .collect(),
            };
        };

        Step::Input {
            title: "Add a session — name it".to_string(),
            default: self.suggested_name(),
            summary: vec![
                (
                    "account".to_string(),
                    format!("{}  {}", account.label(), account.id),
                ),
                ("role".to_string(), role),
            ],
        }
    }

    fn answer(&mut self, value: &str) -> Result<(), String> {
        let Some(portal) = self.portal.clone() else {
            let chosen = value
                .parse::<usize>()
                .ok()
                .and_then(|index| self.portals.get(index));
            self.portal = Some(chosen.ok_or("choose one of the listed portals")?.clone());
            return Ok(());
        };
        if self.account.is_none() {
            let chosen = self.accounts.iter().flatten().find(|a| a.id == value);
            self.account = Some(chosen.ok_or("choose one of the listed accounts")?.clone());
            return Ok(());
        }
        if self.role.is_none() {
            let chosen = self.roles.iter().flatten().find(|r| r.as_str() == value);
            self.role = Some(chosen.ok_or("choose one of the listed roles")?.clone());
            return Ok(());
        }

        self.check(value)?;
        let (account, role) = (
            self.account.as_ref().expect("checked above"),
            self.role.as_ref().expect("checked above"),
        );
        let entries = sso_profile_entries(
            &portal,
            &account.id,
            role,
            Some(&self.default_region(&portal)),
        );
        write_profile(&self.paths, value, &entries)
            .map_err(|error| format!("could not write {}: {error}", self.paths.config.display()))?;
        self.done = Some(format!("Added {value} to the AWS config"));
        Ok(())
    }

    fn check(&self, value: &str) -> Result<Option<String>, String> {
        if value.is_empty() {
            return Err("a session needs a name".to_string());
        }
        if !valid_name(value) {
            return Err("use letters, digits, . _ - or @".to_string());
        }
        // Every name in the file, not just the managed ones: a plain IAM
        // profile is just as much in the way.
        if discover_profile_names(&self.paths)
            .iter()
            .any(|name| name == value)
        {
            return Ok(Some(format!(
                "{value} already exists — Enter overwrites it"
            )));
        }
        Ok(None)
    }

    fn back(&mut self) -> bool {
        if self.role.take().is_some() {
            return true;
        }
        if self.account.take().is_some() {
            self.roles = None;
            return true;
        }
        if self.portals.len() > 1 && self.portal.take().is_some() {
            self.accounts = None;
            self.access_token = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::aws::api::{ApiError, Page};
    use crate::providers::aws::creds::parse_iso;
    use crate::providers::aws::testing::FakeApi;

    const ONE_PORTAL: &str = "\
[sso-session main]
sso_start_url = https://acme.awsapps.com/start
sso_region = eu-west-1

[profile existing]
sso_session = main
sso_account_id = 1
sso_role_name = Admin
region = eu-west-3

[profile keys]
aws_access_key_id = AKIA
";

    fn now() -> DateTime<Utc> {
        parse_iso("2026-06-11T12:00:00Z").unwrap()
    }

    fn flow(config: &str) -> (tempfile::TempDir, AwsPaths, Arc<FakeApi>, AddProfile) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        std::fs::write(&paths.config, config).unwrap();
        let api = Arc::new(FakeApi::default());
        let flow = AddProfile::new(paths.clone(), api.clone());
        (dir, paths, api, flow)
    }

    fn log_in(paths: &AwsPaths) {
        let portal = discover_portals(paths).remove(0);
        let token = sso::Token {
            access_token: "access".into(),
            expires_at: now() + chrono::Duration::hours(8),
            renewal: None,
        };
        sso::save_token(paths, &portal, &token);
    }

    fn account(id: &str, name: &str) -> Account {
        Account {
            id: id.into(),
            name: name.into(),
            email: None,
        }
    }

    fn choices(step: Step) -> Vec<String> {
        match step {
            Step::Choose { choices, .. } => choices.into_iter().map(|c| c.label).collect(),
            other => panic!("expected a choice, got {other:?}"),
        }
    }

    #[test]
    fn the_whole_flow_writes_a_profile_for_the_chosen_account_and_role() {
        let (_dir, paths, api, mut flow) = flow(ONE_PORTAL);
        log_in(&paths);
        api.accounts.lock().unwrap().push_back(Ok(Page {
            items: vec![account("3", "Prod"), account("2", "dev")],
            next_token: Some("more".into()),
        }));
        api.accounts.lock().unwrap().push_back(Ok(Page {
            items: vec![account("4", "Audit")],
            next_token: None,
        }));
        api.roles.lock().unwrap().push_back(Ok(Page {
            items: vec!["ReadOnly".into(), "Admin".into()],
            next_token: None,
        }));

        // One portal: straight to the accounts, every page of them, sorted.
        assert_eq!(choices(flow.step(now())), ["Audit", "dev", "Prod"]);
        flow.answer("3").unwrap();
        assert_eq!(choices(flow.step(now())), ["Admin", "ReadOnly"]);
        flow.answer("Admin").unwrap();

        let Step::Input {
            default, summary, ..
        } = flow.step(now())
        else {
            panic!()
        };
        assert_eq!(default, "prod-admin");
        assert_eq!(summary[0], ("account".to_string(), "Prod  3".to_string()));

        flow.answer("prod-admin").unwrap();
        assert_eq!(
            flow.step(now()),
            Step::Done("Added prod-admin to the AWS config".into())
        );

        let config = std::fs::read_to_string(&paths.config).unwrap();
        // The region its portal's other profiles already use.
        assert!(config.ends_with("[profile prod-admin]\nsso_session = main\nsso_account_id = 3\nsso_role_name = Admin\nregion = eu-west-3\n"));
        assert!(config.starts_with(ONE_PORTAL.trim_end()));
    }

    #[test]
    fn without_a_token_the_flow_asks_for_a_login_and_resumes_after_it() {
        let (_dir, paths, api, mut flow) = flow(ONE_PORTAL);
        let Step::NeedsLogin(request) = flow.step(now()) else {
            panic!()
        };
        assert_eq!(request.label, "main");

        log_in(&paths);
        api.accounts.lock().unwrap().push_back(Ok(Page {
            items: vec![account("1", "Dev")],
            next_token: None,
        }));
        assert_eq!(choices(flow.step(now())), ["Dev"]);
    }

    #[test]
    fn names_are_validated_and_an_overwrite_is_only_a_warning() {
        let (_dir, _paths, _api, flow) = flow(ONE_PORTAL);
        assert_eq!(flow.check(""), Err("a session needs a name".into()));
        assert_eq!(
            flow.check("has space"),
            Err("use letters, digits, . _ - or @".into())
        );
        assert_eq!(flow.check("new.name_1@x-y"), Ok(None));
        assert!(
            flow.check("existing")
                .unwrap()
                .unwrap()
                .contains("already exists")
        );
        assert!(flow.check("keys").unwrap().is_some());
    }

    #[test]
    fn dead_ends_are_explained() {
        let (_dir, _paths, _api, mut none) = flow("[profile keys]\naws_access_key_id = AKIA\n");
        assert!(matches!(none.step(now()), Step::Failed(m) if m.contains("[sso-session]")));

        let (_dir, paths, api, mut empty) = flow(ONE_PORTAL);
        log_in(&paths);
        api.accounts.lock().unwrap().push_back(Ok(Page {
            items: vec![],
            next_token: None,
        }));
        assert_eq!(
            empty.step(now()),
            Step::Failed("This SSO portal grants you no accounts.".into())
        );

        let (_dir, paths, api, mut broken) = flow(ONE_PORTAL);
        log_in(&paths);
        api.accounts
            .lock()
            .unwrap()
            .push_back(Err(ApiError::new("UnauthorizedException", "expired")));
        assert!(
            matches!(broken.step(now()), Step::Failed(m) if m.contains("Could not list accounts"))
        );
    }

    #[test]
    fn several_portals_are_chosen_between_and_back_unwinds_one_step_at_a_time() {
        let two = format!(
            "{ONE_PORTAL}\n[sso-session other]\nsso_start_url = https://other.awsapps.com/start\nsso_region = us-east-1\n"
        );
        let (_dir, paths, api, mut flow) = flow(&two);
        log_in(&paths);
        assert_eq!(choices(flow.step(now())), ["main", "other"]);
        assert!(!flow.back());
        assert!(flow.answer("9").is_err());

        flow.answer("0").unwrap();
        api.accounts.lock().unwrap().push_back(Ok(Page {
            items: vec![account("1", "Dev")],
            next_token: None,
        }));
        api.roles.lock().unwrap().push_back(Ok(Page {
            items: vec!["Admin".into()],
            next_token: None,
        }));
        flow.step(now());
        flow.answer("1").unwrap();
        flow.step(now());
        flow.answer("Admin").unwrap();
        assert!(matches!(flow.step(now()), Step::Input { .. }));

        assert!(flow.back()); // name → roles
        assert!(matches!(flow.step(now()), Step::Choose { title, .. } if title.contains("role")));
        assert!(flow.back()); // roles → accounts
        assert!(
            matches!(flow.step(now()), Step::Choose { title, .. } if title.contains("account"))
        );
        assert!(flow.back()); // accounts → portals
        assert_eq!(choices(flow.step(now())), ["main", "other"]);
        assert!(!flow.back());
    }
}
