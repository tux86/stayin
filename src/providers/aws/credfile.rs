//! Reading and writing `~/.aws/credentials` in the dialect the AWS CLI and
//! SDKs expect, leaving unrelated sections and comments untouched.

use std::sync::Mutex;

use super::creds::{Credentials, iso, parse_iso};
use super::ini::{self, Ini};
use super::paths::AwsPaths;

/// Key recording when the credentials stop working. AWS parsers ignore keys
/// they do not know, and this is the name aws-vault and granted already use.
pub const EXPIRY_KEY: &str = "x_security_token_expires";

/// Each write reads the whole file, edits one section and writes it back, so
/// two overlapping writers would each start from the same text and the loser's
/// section would silently revert. The dashboard has real concurrency here.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn write(paths: &AwsPaths, profile: &str, credentials: &Credentials) -> std::io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let existing = std::fs::read_to_string(&paths.credentials).unwrap_or_default();

    let mut entries = vec![
        ("aws_access_key_id", credentials.access_key_id.clone()),
        (
            "aws_secret_access_key",
            credentials.secret_access_key.clone(),
        ),
    ];
    if let Some(token) = &credentials.session_token {
        entries.push(("aws_session_token", token.clone()));
    }
    if let Some(at) = credentials.expires_at {
        entries.push((EXPIRY_KEY, iso(at)));
    }
    ini::write_private(
        &paths.credentials,
        &ini::upsert(&existing, profile, &entries, &[]),
    )
}

pub fn read(paths: &AwsPaths, profile: &str) -> Option<Credentials> {
    let file = Ini::read(&paths.credentials);
    let section = file.get(profile)?;
    let get = |key: &str| section.get(key).filter(|v| !v.is_empty()).cloned();
    Some(Credentials {
        access_key_id: get("aws_access_key_id")?,
        secret_access_key: get("aws_secret_access_key")?,
        session_token: get("aws_session_token"),
        // Absent for credentials written by another tool; callers treat an
        // unknown expiry as stale and fetch again.
        expires_at: get(EXPIRY_KEY).and_then(|raw| parse_iso(&raw)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_round_trip_and_leave_other_sections_alone() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        std::fs::write(
            &paths.credentials,
            "# keep\n[other]\naws_access_key_id = AKIA\naws_secret_access_key = x\n",
        )
        .unwrap();

        let creds = Credentials {
            access_key_id: "ASIA".into(),
            secret_access_key: "secret".into(),
            session_token: Some("tok==".into()),
            expires_at: parse_iso("2026-06-11T13:00:00Z"),
        };
        write(&paths, "dev", &creds).unwrap();

        assert_eq!(read(&paths, "dev"), Some(creds));
        let text = std::fs::read_to_string(&paths.credentials).unwrap();
        assert!(text.starts_with("# keep\n[other]\naws_access_key_id = AKIA\n"));
        assert!(text.contains("aws_session_token = tok==\n"));
        assert!(text.contains("x_security_token_expires = 2026-06-11T13:00:00.000Z\n"));

        let other = read(&paths, "other").unwrap();
        assert_eq!(other.session_token, None);
        assert_eq!(other.expires_at, None);
    }

    #[test]
    fn a_missing_file_section_or_key_reads_as_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AwsPaths::under(dir.path());
        assert_eq!(read(&paths, "dev"), None);
        std::fs::write(&paths.credentials, "[dev]\naws_access_key_id = A\n").unwrap();
        assert_eq!(read(&paths, "dev"), None);
        assert_eq!(read(&paths, "absent"), None);
    }
}
