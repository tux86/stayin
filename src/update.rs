//! `stayin update`: replace this binary with the latest release.
//!
//! It runs only when asked. Nothing else in stayin looks for a new version,
//! so GitHub is contacted by this command and by nothing else.
//!
//! The steps are the install script's: download the archive for this machine,
//! check it against the published checksum, and move the new binary into
//! place in one step. The network sits behind [`Releases`] so the logic is
//! tested without it.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

const REPOSITORY: &str = "https://github.com/tux86/stayin";
/// A release archive is a few megabytes; anything near this is not one.
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// Where releases come from.
pub trait Releases {
    /// The tag of the latest release, such as `v0.2.1`.
    fn latest(&self) -> Result<String, String>;
    /// One file attached to a release.
    fn download(&self, tag: &str, file: &str) -> Result<Vec<u8>, String>;
}

/// The releases page of the repository on GitHub.
pub struct GitHub {
    agent: ureq::Agent,
}

impl Default for GitHub {
    fn default() -> Self {
        Self::new()
    }
}

impl GitHub {
    pub fn new() -> Self {
        let agent = crate::net::agent_config()
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .new_agent();
        Self { agent }
    }
}

impl Releases for GitHub {
    /// `/releases/latest` redirects to the page of the latest tag. Reading
    /// where it points needs no API and so meets no API rate limit.
    fn latest(&self) -> Result<String, String> {
        // The redirect is the answer, so it is read, not followed.
        let response = crate::net::agent_config()
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent()
            .get(format!("{REPOSITORY}/releases/latest"))
            .call()
            .map_err(|error| format!("could not reach GitHub: {}", crate::net::failure(&error)))?;
        response
            .headers()
            .get("location")
            .and_then(|location| location.to_str().ok())
            .and_then(|location| location.rsplit_once("/tag/"))
            .map(|(_, tag)| tag.to_string())
            .ok_or_else(|| "GitHub did not say which release is the latest".to_string())
    }

    fn download(&self, tag: &str, file: &str) -> Result<Vec<u8>, String> {
        let failed = |why: String| format!("could not download {file}: {why}");
        let response = self
            .agent
            .get(format!("{REPOSITORY}/releases/download/{tag}/{file}"))
            .call()
            .map_err(|error| failed(crate::net::failure(&error)))?;
        // An error status is an answer here (`net`), and its body is not the file.
        let status = response.status().as_u16();
        if status >= 400 {
            return Err(failed(format!("HTTP {status}")));
        }
        response
            .into_body()
            .into_with_config()
            .limit(MAX_DOWNLOAD_BYTES)
            .read_to_vec()
            .map_err(|error| failed(crate::net::failure(&error)))
    }
}

/// Releases as demo mode sees them: this version is the latest, offline.
pub struct NoNewRelease;

impl Releases for NoNewRelease {
    fn latest(&self) -> Result<String, String> {
        Ok(format!("v{}", env!("CARGO_PKG_VERSION")))
    }

    fn download(&self, _tag: &str, file: &str) -> Result<Vec<u8>, String> {
        Err(format!("demo mode downloads nothing ({file})"))
    }
}

/// The release target built for this machine, as the release workflow names
/// it, or `None` where no binary is published.
pub fn target() -> Option<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => Some("x86_64-unknown-linux-musl"),
        ("aarch64", "linux") => Some("aarch64-unknown-linux-musl"),
        ("x86_64", "macos") => Some("x86_64-apple-darwin"),
        ("aarch64", "macos") => Some("aarch64-apple-darwin"),
        _ => None,
    }
}

fn version(tag: &str) -> Option<(u64, u64, u64)> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// How an update ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Failed,
    /// Already the latest, or only checked.
    Unchanged,
    Updated,
}

impl Outcome {
    pub fn code(self) -> i32 {
        i32::from(self == Outcome::Failed)
    }
}

/// Update the binary at `exe`, which runs version `current`. With `check`,
/// only say whether there is something newer.
pub fn run(
    releases: &dyn Releases,
    current: &str,
    target: Option<&str>,
    exe: &Path,
    check: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Outcome {
    match update(releases, current, target, exe, check, err) {
        Ok((outcome, message)) => {
            let _ = writeln!(out, "{message}");
            outcome
        }
        Err(message) => {
            let _ = writeln!(err, "stayin update: {message}");
            Outcome::Failed
        }
    }
}

fn update(
    releases: &dyn Releases,
    current: &str,
    target: Option<&str>,
    exe: &Path,
    check: bool,
    err: &mut dyn Write,
) -> Result<(Outcome, String), String> {
    let tag = releases.latest()?;
    let (Some(latest), Some(running)) = (version(&tag), version(current)) else {
        return Err(format!("cannot compare release '{tag}' with {current}"));
    };
    let latest_name = tag.strip_prefix('v').unwrap_or(&tag);
    if latest <= running {
        return Ok((
            Outcome::Unchanged,
            format!("stayin {current} is the latest version"),
        ));
    }
    if check {
        return Ok((
            Outcome::Unchanged,
            format!("stayin {latest_name} is available (this is {current}). Run: stayin update"),
        ));
    }

    // A binary that cargo installed is cargo's to replace: it keeps its own
    // record of what is installed, and builds for this exact machine.
    if exe.components().any(|part| part.as_os_str() == ".cargo") {
        return Err(format!(
            "{} was installed with cargo. Update it with: cargo install stayin",
            exe.display()
        ));
    }
    let target = target.ok_or_else(|| {
        format!("no binary is published for this machine. Build from source: {REPOSITORY}")
    })?;
    let directory = exe
        .parent()
        .ok_or_else(|| format!("{} has no directory", exe.display()))?;

    let archive_name = format!("stayin-{target}.tar.gz");
    let _ = writeln!(err, "Downloading {archive_name} ({tag})…");
    let archive = releases.download(&tag, &archive_name)?;
    let checksum = releases.download(&tag, &format!("{archive_name}.sha256"))?;
    let expected = String::from_utf8_lossy(&checksum)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if expected.is_empty() || expected != hex::encode(Sha256::digest(&archive)) {
        return Err(
            "checksum mismatch: the download is corrupt or was tampered with. Nothing was changed"
                .to_string(),
        );
    }

    // Unpacked beside the binary, so the final move stays on one filesystem
    // and is a single step: a running stayin is never half-replaced.
    let unpacked = tempfile::Builder::new()
        .prefix(".stayin-update-")
        .tempdir_in(directory)
        .map_err(|error| format!("cannot write to {}: {error}", directory.display()))?;
    let archive_path = unpacked.path().join(&archive_name);
    fs::write(&archive_path, &archive).map_err(|error| format!("cannot unpack: {error}"))?;
    let unpack = Command::new("tar")
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(unpacked.path())
        .output()
        .map_err(|error| format!("tar is required to unpack the release: {error}"))?;
    if !unpack.status.success() {
        return Err(format!(
            "cannot unpack the release: {}",
            String::from_utf8_lossy(&unpack.stderr).trim()
        ));
    }
    let new = unpacked
        .path()
        .join(format!("stayin-{target}"))
        .join("stayin");

    // The new binary has to run here and be the version it claims before it
    // replaces one that works.
    let reported = Command::new(&new)
        .arg("--version")
        .output()
        .map_err(|error| format!("the downloaded binary does not run here: {error}"))?;
    let reported = String::from_utf8_lossy(&reported.stdout).trim().to_string();
    if reported != format!("stayin {latest_name}") {
        return Err(format!(
            "the downloaded binary says '{reported}', not stayin {latest_name}. Nothing was changed"
        ));
    }

    fs::rename(&new, exe).map_err(|error| format!("cannot replace {}: {error}", exe.display()))?;
    Ok((
        Outcome::Updated,
        format!(
            "Updated stayin {current} → {latest_name} ({})",
            exe.display()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    const TARGET: &str = "x86_64-unknown-linux-musl";

    /// A release whose binary is a script that reports `reports` as its version.
    struct FakeReleases {
        tag: String,
        archive: Vec<u8>,
        checksum: String,
        downloads: RefCell<Vec<String>>,
    }

    impl FakeReleases {
        fn new(tag: &str, reports: &str) -> Self {
            let staging = tempfile::tempdir().unwrap();
            let folder = staging.path().join(format!("stayin-{TARGET}"));
            fs::create_dir(&folder).unwrap();
            let binary = folder.join("stayin");
            fs::write(&binary, format!("#!/bin/sh\necho 'stayin {reports}'\n")).unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            let packed = Command::new("tar")
                .arg("-czf")
                .arg("-")
                .arg("-C")
                .arg(staging.path())
                .arg(format!("stayin-{TARGET}"))
                .output()
                .unwrap();
            assert!(packed.status.success());
            let checksum = format!(
                "{}  stayin-{TARGET}.tar.gz\n",
                hex::encode(Sha256::digest(&packed.stdout))
            );
            Self {
                tag: tag.to_string(),
                archive: packed.stdout,
                checksum,
                downloads: RefCell::new(Vec::new()),
            }
        }
    }

    impl Releases for FakeReleases {
        fn latest(&self) -> Result<String, String> {
            Ok(self.tag.clone())
        }

        fn download(&self, tag: &str, file: &str) -> Result<Vec<u8>, String> {
            self.downloads.borrow_mut().push(format!("{tag}/{file}"));
            Ok(if file.ends_with(".sha256") {
                self.checksum.clone().into_bytes()
            } else {
                self.archive.clone()
            })
        }
    }

    /// An installed binary in a fresh directory, and what `run` printed.
    struct Installed {
        _directory: tempfile::TempDir,
        exe: std::path::PathBuf,
    }

    fn installed() -> Installed {
        let directory = tempfile::tempdir().unwrap();
        let exe = directory.path().join("stayin");
        fs::write(&exe, "the old binary").unwrap();
        Installed {
            _directory: directory,
            exe,
        }
    }

    fn update(releases: &dyn Releases, exe: &Path, check: bool) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            releases,
            "0.2.1",
            Some(TARGET),
            exe,
            check,
            &mut out,
            &mut err,
        )
        .code();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn a_newer_release_replaces_the_binary_after_its_checksum_matches() {
        let releases = FakeReleases::new("v0.3.0", "0.3.0");
        let installed = installed();
        let (code, out, err) = update(&releases, &installed.exe, false);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with("Updated stayin 0.2.1 → 0.3.0"), "{out}");
        assert!(
            fs::read_to_string(&installed.exe)
                .unwrap()
                .contains("stayin 0.3.0")
        );
        // The archive and its checksum come from the same, named release.
        assert_eq!(
            *releases.downloads.borrow(),
            [
                format!("v0.3.0/stayin-{TARGET}.tar.gz"),
                format!("v0.3.0/stayin-{TARGET}.tar.gz.sha256")
            ]
        );
        // Nothing is left beside the binary.
        let left: Vec<_> = fs::read_dir(installed.exe.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["stayin"]);
    }

    #[test]
    fn the_latest_version_downloads_nothing() {
        for tag in ["v0.2.1", "v0.2.0", "v0.1.9"] {
            let releases = FakeReleases::new(tag, "0.0.0");
            let installed = installed();
            let (code, out, _) = update(&releases, &installed.exe, false);
            assert_eq!(code, 0);
            assert_eq!(out.trim(), "stayin 0.2.1 is the latest version");
            assert!(releases.downloads.borrow().is_empty());
            assert_eq!(
                fs::read_to_string(&installed.exe).unwrap(),
                "the old binary"
            );
        }
    }

    #[test]
    fn check_reports_a_newer_release_and_changes_nothing() {
        let releases = FakeReleases::new("v0.10.0", "0.10.0");
        let installed = installed();
        let (code, out, _) = update(&releases, &installed.exe, true);
        assert_eq!(code, 0);
        assert!(out.contains("stayin 0.10.0 is available (this is 0.2.1)"));
        assert!(releases.downloads.borrow().is_empty());
        assert_eq!(
            fs::read_to_string(&installed.exe).unwrap(),
            "the old binary"
        );
    }

    #[test]
    fn a_wrong_checksum_leaves_the_binary_alone() {
        let mut releases = FakeReleases::new("v0.3.0", "0.3.0");
        releases.checksum = format!("{}  stayin.tar.gz\n", "0".repeat(64));
        let installed = installed();
        let (code, out, err) = update(&releases, &installed.exe, false);
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(err.contains("checksum mismatch"), "{err}");
        assert_eq!(
            fs::read_to_string(&installed.exe).unwrap(),
            "the old binary"
        );
    }

    #[test]
    fn a_binary_that_is_not_the_release_it_claims_is_not_installed() {
        let releases = FakeReleases::new("v0.3.0", "0.2.9");
        let installed = installed();
        let (code, _, err) = update(&releases, &installed.exe, false);
        assert_eq!(code, 1);
        assert!(
            err.contains("says 'stayin 0.2.9', not stayin 0.3.0"),
            "{err}"
        );
        assert_eq!(
            fs::read_to_string(&installed.exe).unwrap(),
            "the old binary"
        );
    }

    #[test]
    fn a_cargo_install_is_sent_back_to_cargo() {
        let releases = FakeReleases::new("v0.3.0", "0.3.0");
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".cargo").join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("stayin");
        fs::write(&exe, "the old binary").unwrap();
        let (code, _, err) = update(&releases, &exe, false);
        assert_eq!(code, 1);
        assert!(err.contains("cargo install stayin"), "{err}");
        assert!(releases.downloads.borrow().is_empty());
    }

    #[test]
    fn a_machine_without_a_published_binary_is_told_to_build() {
        let releases = FakeReleases::new("v0.3.0", "0.3.0");
        let installed = installed();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &releases,
            "0.2.1",
            None,
            &installed.exe,
            false,
            &mut out,
            &mut err,
        )
        .code();
        assert_eq!(code, 1);
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("Build from source")
        );
    }

    #[test]
    fn release_tags_compare_as_numbers() {
        assert_eq!(version("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(version("0.10.0"), Some((0, 10, 0)));
        assert!(version("v0.10.0") > version("v0.9.9"));
        assert_eq!(version("v1.2"), None);
        assert_eq!(version("v1.2.3.4"), None);
        assert_eq!(version("nightly"), None);
    }

    #[test]
    fn demo_mode_never_finds_a_newer_release() {
        let installed = installed();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &NoNewRelease,
            env!("CARGO_PKG_VERSION"),
            Some(TARGET),
            &installed.exe,
            false,
            &mut out,
            &mut err,
        );
        assert_eq!(code, Outcome::Unchanged);
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("is the latest version")
        );
    }
}
