//! The profiles stayin manages, read from `~/.aws/config`.
//!
//! Two shapes, because both have a session that expires:
//!   - SSO: credentials come from IAM Identity Center for an account and role.
//!   - Assume: credentials come from `sts:AssumeRole` against `role_arn`,
//!     signed with another profile's credentials (`source_profile`),
//!     optionally gated on an MFA code.
//!
//! Plain long-lived IAM keys have nothing to keep alive and are left out.

use super::ini::{self, Ini, Section};
use super::paths::AwsPaths;

const SSO_SESSION_PREFIX: &str = "sso-session ";
const PROFILE_PREFIX: &str = "profile ";
const DEFAULT_SSO_REGION: &str = "us-east-1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsoProfile {
    pub name: String,
    pub start_url: String,
    pub account_id: String,
    pub role_name: String,
    pub sso_region: String,
    pub region: Option<String>,
    /// The `[sso-session]` block this profile refers to, when it uses one.
    pub session: Option<String>,
    /// That block's `sso_registration_scopes`, when it lists any.
    pub scopes: Option<Vec<String>>,
    /// `duration_seconds` as written. It has no effect on an SSO profile: the
    /// permission set decides. Kept so the details view can say so.
    pub duration_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssumeProfile {
    pub name: String,
    pub role_arn: String,
    pub source_profile: String,
    pub region: Option<String>,
    pub mfa_serial: Option<String>,
    pub external_id: Option<String>,
    pub role_session_name: Option<String>,
    pub duration_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Profile {
    Sso(SsoProfile),
    Assume(AssumeProfile),
}

/// An SSO portal. `name` is set for `[sso-session]` blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Portal {
    pub name: Option<String>,
    pub start_url: String,
    pub region: String,
    pub scopes: Option<Vec<String>>,
}

impl Portal {
    /// What to call it on screen.
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.start_url)
    }

    /// One portal, whatever the block naming it: `…/start`, `…/start/` and
    /// `…/start#` are the same place.
    pub fn key(&self) -> String {
        format!(
            "{}|{}",
            self.start_url.trim_end_matches(['/', '#']),
            self.region
        )
    }
}

impl Profile {
    pub fn name(&self) -> &str {
        match self {
            Profile::Sso(p) => &p.name,
            Profile::Assume(p) => &p.name,
        }
    }

    /// The region the profile declares for its own work, if any.
    pub fn declared_region(&self) -> Option<&str> {
        match self {
            Profile::Sso(p) => p.region.as_deref(),
            Profile::Assume(p) => p.region.as_deref(),
        }
    }

    /// The region a profile's own calls should use, where config gives one.
    pub fn region(&self) -> Option<&str> {
        match self {
            Profile::Sso(p) => Some(p.region.as_deref().unwrap_or(&p.sso_region)),
            Profile::Assume(p) => p.region.as_deref(),
        }
    }

    /// The account the credentials belong to, where config alone says.
    pub fn account_id(&self) -> Option<&str> {
        match self {
            Profile::Sso(p) => Some(&p.account_id),
            Profile::Assume(p) => parse_role_arn(&p.role_arn).map(|(account, _)| account),
        }
    }

    pub fn role_name(&self) -> Option<&str> {
        match self {
            Profile::Sso(p) => Some(&p.role_name),
            Profile::Assume(p) => parse_role_arn(&p.role_arn).map(|(_, role)| role),
        }
    }
}

impl SsoProfile {
    /// The portal this profile logs in to.
    pub fn portal(&self) -> Portal {
        Portal {
            name: self.session.clone(),
            start_url: self.start_url.clone(),
            region: self.sso_region.clone(),
            scopes: self.scopes.clone(),
        }
    }
}

/// `(account id, role name)` from `arn:<partition>:iam::<account>:role/<path/>name`.
pub fn parse_role_arn(arn: &str) -> Option<(&str, &str)> {
    let mut parts = arn.splitn(6, ':');
    let (prefix, _partition, service, _region, account, resource) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    if prefix != "arn"
        || service != "iam"
        || account.is_empty()
        || !account.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let role = resource.strip_prefix("role/")?.rsplit('/').next()?;
    (!role.is_empty()).then_some((account, role))
}

/// The profile name a `[profile x]` or `[default]` section stands for.
fn profile_name(section: &str) -> Option<&str> {
    if section == "default" {
        return Some("default");
    }
    section.strip_prefix(PROFILE_PREFIX).map(str::trim)
}

fn value<'a>(section: &'a Section, key: &str) -> Option<&'a str> {
    section
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

fn owned(section: &Section, key: &str) -> Option<String> {
    value(section, key).map(str::to_string)
}

fn positive(section: &Section, key: &str) -> Option<u64> {
    value(section, key)?.parse().ok().filter(|n| *n > 0)
}

/// `sso_registration_scopes = a, b` as a list, or `None` when unset.
fn scopes_of(section: &Section) -> Option<Vec<String>> {
    let scopes: Vec<String> = value(section, "sso_registration_scopes")?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    (!scopes.is_empty()).then_some(scopes)
}

fn session_block<'a>(config: &'a Ini, name: &str) -> Option<&'a Section> {
    config
        .iter()
        .find(|(section, _)| section.strip_prefix(SSO_SESSION_PREFIX).map(str::trim) == Some(name))
        .map(|(_, v)| v)
}

fn to_profile(name: &str, values: &Section, config: &Ini) -> Option<Profile> {
    if let Some(role_arn) = value(values, "role_arn") {
        // Without a source profile there is nothing to sign the AssumeRole
        // call with, so the profile is unusable rather than merely unsupported.
        let source_profile = owned(values, "source_profile")?;
        return Some(Profile::Assume(AssumeProfile {
            name: name.to_string(),
            role_arn: role_arn.to_string(),
            source_profile,
            region: owned(values, "region"),
            mfa_serial: owned(values, "mfa_serial"),
            external_id: owned(values, "external_id"),
            role_session_name: owned(values, "role_session_name"),
            duration_seconds: positive(values, "duration_seconds"),
        }));
    }

    let account_id = owned(values, "sso_account_id")?;
    let role_name = owned(values, "sso_role_name")?;

    let session_name = value(values, "sso_session");
    let session = match session_name {
        Some(name) => Some(session_block(config, name)?),
        None => None,
    };
    let from_session = |key: &str| session.and_then(|s| value(s, key));
    let start_url = from_session("sso_start_url").or_else(|| value(values, "sso_start_url"))?;

    Some(Profile::Sso(SsoProfile {
        name: name.to_string(),
        start_url: start_url.to_string(),
        account_id,
        role_name,
        sso_region: from_session("sso_region")
            .or_else(|| value(values, "sso_region"))
            .unwrap_or(DEFAULT_SSO_REGION)
            .to_string(),
        region: owned(values, "region"),
        session: session_name.map(str::to_string),
        scopes: session.and_then(scopes_of),
        duration_seconds: positive(values, "duration_seconds"),
    }))
}

pub fn parse_profiles(config: &Ini) -> Vec<Profile> {
    config
        .iter()
        .filter_map(|(section, values)| to_profile(profile_name(section)?, values, config))
        .collect()
}

/// Every `[sso-session]` block, including several that name the same portal.
pub fn parse_named_portals(config: &Ini) -> Vec<Portal> {
    config
        .iter()
        .filter_map(|(section, values)| {
            let name = section.strip_prefix(SSO_SESSION_PREFIX)?.trim();
            Some(Portal {
                name: Some(name.to_string()),
                start_url: owned(values, "sso_start_url")?,
                region: value(values, "sso_region")
                    .unwrap_or(DEFAULT_SSO_REGION)
                    .to_string(),
                scopes: scopes_of(values),
            })
        })
        .collect()
}

/// Every portal reachable from the config: the `[sso-session]` blocks plus any
/// start URL only mentioned inline on a profile. A config holding nothing but
/// an `[sso-session]` block is still a usable starting point.
pub fn parse_portals(config: &Ini) -> Vec<Portal> {
    let mut portals: Vec<Portal> = Vec::new();
    for portal in parse_named_portals(config) {
        match portals.iter_mut().find(|p| p.start_url == portal.start_url) {
            Some(existing) => *existing = portal,
            None => portals.push(portal),
        }
    }
    for (section, values) in config.iter() {
        if profile_name(section).is_none() {
            continue;
        }
        let Some(start_url) = value(values, "sso_start_url") else {
            continue;
        };
        if portals.iter().any(|p| p.start_url == start_url) {
            continue;
        }
        portals.push(Portal {
            name: None,
            start_url: start_url.to_string(),
            region: value(values, "sso_region")
                .unwrap_or(DEFAULT_SSO_REGION)
                .to_string(),
            scopes: None,
        });
    }
    portals
}

pub fn discover_profiles(paths: &AwsPaths) -> Vec<Profile> {
    parse_profiles(&Ini::read(&paths.config))
}

pub fn discover_portals(paths: &AwsPaths) -> Vec<Portal> {
    parse_portals(&Ini::read(&paths.config))
}

pub fn discover_named_portals(paths: &AwsPaths) -> Vec<Portal> {
    parse_named_portals(&Ini::read(&paths.config))
}

/// Every profile named in the config, managed or not: a name collision matters
/// even when the profile in the way is plain IAM keys.
pub fn discover_profile_names(paths: &AwsPaths) -> Vec<String> {
    Ini::read(&paths.config)
        .iter()
        .filter_map(|(section, _)| profile_name(section))
        .map(str::to_string)
        .collect()
}

fn slug(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// A sensible, editable default name for a newly added account and role.
pub fn suggest_profile_name(account_name: &str, role_name: &str) -> String {
    [slug(account_name), slug(role_name)]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// The config keys that describe an SSO account and role, in the dialect the
/// portal's own block uses.
pub fn sso_profile_entries(
    portal: &Portal,
    account_id: &str,
    role_name: &str,
    region: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut entries = match &portal.name {
        Some(name) => vec![("sso_session", name.clone())],
        None => vec![
            ("sso_start_url", portal.start_url.clone()),
            ("sso_region", portal.region.clone()),
        ],
    };
    entries.push(("sso_account_id", account_id.to_string()));
    entries.push(("sso_role_name", role_name.to_string()));
    if let Some(region) = region {
        entries.push(("region", region.to_string()));
    }
    entries
}

/// The keys that say what kind of profile this is and which role it stands
/// for. Writing a profile replaces all of them, so an overwrite cannot leave
/// half of the previous definition behind; `region`, `output` and comments
/// are left alone.
const IDENTITY_KEYS: &[&str] = &[
    "sso_session",
    "sso_start_url",
    "sso_region",
    "sso_account_id",
    "sso_role_name",
    "role_arn",
    "source_profile",
    "mfa_serial",
    "external_id",
    "duration_seconds",
    "role_session_name",
];

/// Add or replace `[profile name]` in the config, preserving every other line
/// of a file users very much hand-maintain.
pub fn write_profile(
    paths: &AwsPaths,
    name: &str,
    entries: &[(&str, String)],
) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(&paths.config).unwrap_or_default();
    let section = format!("{PROFILE_PREFIX}{name}");
    ini::write_private(
        &paths.config,
        &ini::upsert(&existing, &section, entries, IDENTITY_KEYS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "\
[sso-session main]
sso_start_url = https://acme.awsapps.com/start
sso_region = eu-west-1
sso_registration_scopes = sso:account:access, other

[profile dev]
sso_session = main
sso_account_id = 111111111111
sso_role_name = Developer
region = eu-west-3

[profile legacy]
sso_start_url = https://old.awsapps.com/start
sso_account_id = 222222222222
sso_role_name = ReadOnly

[profile prod-admin]
role_arn = arn:aws:iam::333333333333:role/team/Admin
source_profile = dev
mfa_serial = arn:aws:iam::333333333333:mfa/me
duration_seconds = 900

[profile keys]
aws_access_key_id = AKIA

[profile orphan-role]
role_arn = arn:aws:iam::1:role/X

[profile dangling]
sso_session = missing
sso_account_id = 1
sso_role_name = X

[default]
sso_session = main
sso_account_id = 444444444444
sso_role_name = Admin
";

    fn profiles() -> Vec<Profile> {
        parse_profiles(&Ini::parse(CONFIG))
    }

    #[test]
    fn only_profiles_with_a_session_to_keep_are_listed() {
        let names: Vec<_> = profiles().iter().map(|p| p.name().to_string()).collect();
        assert_eq!(names, ["dev", "legacy", "prod-admin", "default"]);
    }

    #[test]
    fn an_sso_profile_takes_its_portal_from_the_session_block() {
        let Profile::Sso(dev) = &profiles()[0] else {
            panic!()
        };
        assert_eq!(dev.start_url, "https://acme.awsapps.com/start");
        assert_eq!(dev.sso_region, "eu-west-1");
        assert_eq!(
            dev.scopes.as_deref(),
            Some(&["sso:account:access".to_string(), "other".to_string()][..])
        );
        assert_eq!(dev.portal().label(), "main");
        assert_eq!(profiles()[0].region(), Some("eu-west-3"));
    }

    #[test]
    fn an_inline_sso_profile_defaults_its_region() {
        let Profile::Sso(legacy) = &profiles()[1] else {
            panic!()
        };
        assert_eq!(legacy.sso_region, "us-east-1");
        assert_eq!(legacy.session, None);
        assert_eq!(profiles()[1].region(), Some("us-east-1"));
        assert_eq!(profiles()[1].declared_region(), None);
    }

    #[test]
    fn a_chained_profile_reads_account_and_role_from_its_arn() {
        let chained = &profiles()[2];
        assert_eq!(chained.account_id(), Some("333333333333"));
        assert_eq!(chained.role_name(), Some("Admin"));
        let Profile::Assume(p) = chained else {
            panic!()
        };
        assert_eq!(p.duration_seconds, Some(900));
        assert_eq!(p.source_profile, "dev");
    }

    #[test]
    fn role_arns_are_parsed_strictly() {
        assert_eq!(parse_role_arn("arn:aws-cn:iam::1:role/R"), Some(("1", "R")));
        assert_eq!(parse_role_arn("arn:aws:iam::1:user/R"), None);
        assert_eq!(parse_role_arn("arn:aws:iam::abc:role/R"), None);
        assert_eq!(parse_role_arn("nonsense"), None);
    }

    #[test]
    fn portals_cover_session_blocks_and_inline_urls_once_each() {
        let portals = parse_portals(&Ini::parse(CONFIG));
        let labels: Vec<_> = portals.iter().map(|p| p.label().to_string()).collect();
        assert_eq!(labels, ["main", "https://old.awsapps.com/start"]);
    }

    #[test]
    fn portal_keys_ignore_trailing_punctuation() {
        let portal = |url: &str| Portal {
            name: None,
            start_url: url.into(),
            region: "r".into(),
            scopes: None,
        };
        assert_eq!(
            portal("https://x/start").key(),
            portal("https://x/start/").key()
        );
        assert_eq!(
            portal("https://x/start").key(),
            portal("https://x/start#").key()
        );
    }

    #[test]
    fn suggested_names_are_shell_friendly() {
        assert_eq!(
            suggest_profile_name("Acme Production (EU)", "AdministratorAccess"),
            "acme-production-eu-administratoraccess"
        );
        assert_eq!(suggest_profile_name("", "ReadOnly"), "readonly");
    }

    #[test]
    fn writing_a_profile_replaces_its_identity_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        std::fs::write(
            &paths.config,
            "# hand-written\n[profile p]\nrole_arn = arn\nsource_profile = dev\noutput = json\n",
        )
        .unwrap();
        let portal = Portal {
            name: Some("main".into()),
            start_url: "u".into(),
            region: "r".into(),
            scopes: None,
        };
        write_profile(
            &paths,
            "p",
            &sso_profile_entries(&portal, "1", "Admin", Some("eu-west-1")),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&paths.config).unwrap(),
            "# hand-written\n[profile p]\noutput = json\nsso_session = main\nsso_account_id = 1\nsso_role_name = Admin\nregion = eu-west-1\n"
        );
        assert_eq!(discover_profile_names(&paths), ["p"]);
    }
}
