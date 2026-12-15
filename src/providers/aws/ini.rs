//! The INI dialect of `~/.aws/config` and `~/.aws/credentials`.
//!
//! Hand-rolled on purpose. The AWS parsers take everything after the first `=`
//! verbatim, while general INI libraries quote values containing `=` — which
//! every session token does, thanks to base64 padding — and a quoted token
//! reaches AWS with literal `"` characters. Edits also have to leave every
//! unrelated line, comment and blank exactly as the user wrote it.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

pub type Section = BTreeMap<String, String>;

/// Sections in file order. A name that appears twice is merged into the first.
#[derive(Debug, Default, Clone)]
pub struct Ini {
    sections: Vec<(String, Section)>,
}

impl Ini {
    pub fn parse(text: &str) -> Self {
        let mut ini = Ini::default();
        let mut current: Option<usize> = None;

        for line in text.lines() {
            if let Some(name) = section_name(line) {
                current = Some(match ini.sections.iter().position(|(n, _)| n == name) {
                    Some(index) => index,
                    None => {
                        ini.sections.push((name.to_string(), Section::new()));
                        ini.sections.len() - 1
                    }
                });
                continue;
            }
            let (Some(index), Some(key)) = (current, key_of(line)) else {
                continue;
            };
            let value = &line[line.find('=').map_or(line.len(), |eq| eq + 1)..];
            ini.sections[index]
                .1
                .insert(key.to_string(), unquote(value).to_string());
        }
        ini
    }

    /// A missing or unreadable file is an empty config, not an error: a fresh
    /// machine has neither file and that is a perfectly good starting point.
    pub fn read(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn get(&self, section: &str) -> Option<&Section> {
        self.sections
            .iter()
            .find(|(name, _)| name == section)
            .map(|(_, values)| values)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Section)> {
        self.sections
            .iter()
            .map(|(name, values)| (name.as_str(), values))
    }
}

fn section_name(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('[')?;
    let end = rest.find(']')?;
    let name = rest[..end].trim();
    (!name.is_empty()).then_some(name)
}

fn key_of(line: &str) -> Option<&str> {
    if section_name(line).is_some() {
        return None;
    }
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
        return None;
    }
    let eq = trimmed.find('=')?;
    let key = trimmed[..eq].trim();
    (!key.is_empty()).then_some(key)
}

/// Strip surrounding quotes left behind by tools that quote values.
pub fn unquote(value: &str) -> &str {
    let value = value.trim();
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// Insert or update `entries` under `[section]`, leaving every other line —
/// other sections, comments, blank lines, key order — exactly as it was.
///
/// Keys listed in `remove` are dropped from the section unless `entries` sets
/// them. Merging alone is wrong when the new entries redefine what a profile
/// *is*: writing an SSO profile over a `role_arn` one would leave both key sets
/// in place, and readers take `role_arn` first.
pub fn upsert(text: &str, section: &str, entries: &[(&str, String)], remove: &[&str]) -> String {
    let lines: Vec<&str> = if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    };
    let header = format!("[{section}]");
    let render = |(key, value): &(&str, String)| format!("{key} = {value}");

    let Some(start) = lines
        .iter()
        .position(|line| section_name(line) == Some(section))
    else {
        // Section absent — append a fresh one after whatever is there.
        let mut kept = lines.len();
        while kept > 0 && lines[kept - 1].trim().is_empty() {
            kept -= 1;
        }
        let mut out: Vec<String> = lines[..kept].iter().map(|l| l.to_string()).collect();
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(header);
        out.extend(entries.iter().map(render));
        out.push(String::new());
        return out.join("\n");
    };

    let end = lines[start + 1..]
        .iter()
        .position(|line| section_name(line).is_some())
        .map_or(lines.len(), |offset| start + 1 + offset);

    let mut remaining: Vec<&(&str, String)> = entries.iter().collect();
    let mut body: Vec<String> = Vec::new();
    for line in &lines[start + 1..end] {
        match key_of(line) {
            Some(key) => {
                if let Some(at) = remaining.iter().position(|(k, _)| *k == key) {
                    body.push(render(remaining.remove(at)));
                } else if !remove.contains(&key) {
                    body.push(line.to_string());
                }
            }
            None => body.push(line.to_string()),
        }
    }

    // Keys the section did not already have go before its trailing blank lines.
    let mut insert_at = body.len();
    while insert_at > 0 && body[insert_at - 1].trim().is_empty() {
        insert_at -= 1;
    }
    let added: Vec<String> = remaining.into_iter().map(render).collect();
    body.splice(insert_at..insert_at, added);

    let mut out: Vec<String> = lines[..start].iter().map(|l| l.to_string()).collect();
    out.push(header);
    out.extend(body);
    out.extend(lines[end..].iter().map(|l| l.to_string()));
    out.join("\n")
}

/// Replace a file's contents in one step, readable by its owner only.
///
/// Written beside the target and renamed over it, so another tool reading the
/// file mid-write sees the old or the new contents, never half of either. A
/// symlinked file (dotfile managers do this) is followed rather than replaced.
pub fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;

    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let temp = dir.join(format!(".{name}.stayin-{}", std::process::id()));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&temp, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(pairs: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
        pairs.iter().map(|(k, v)| (*k, v.to_string())).collect()
    }

    #[test]
    fn values_keep_everything_after_the_first_equals() {
        let ini = Ini::parse("[dev]\naws_session_token = abc==\nkey=a=b\n");
        let dev = ini.get("dev").unwrap();
        assert_eq!(dev["aws_session_token"], "abc==");
        assert_eq!(dev["key"], "a=b");
    }

    #[test]
    fn comments_blanks_and_orphan_keys_are_ignored() {
        let ini = Ini::parse("orphan = 1\n# note\n; other\n\n[a]\n  # indented comment\nk = v\n");
        assert_eq!(ini.iter().count(), 1);
        assert_eq!(ini.get("a").unwrap().len(), 1);
    }

    #[test]
    fn quoted_values_read_back_unquoted() {
        let ini = Ini::parse("[a]\ntoken = \"abc==\"\nother = 'x'\nlone = \"\n");
        let a = ini.get("a").unwrap();
        assert_eq!(a["token"], "abc==");
        assert_eq!(a["other"], "x");
        assert_eq!(a["lone"], "\"");
    }

    #[test]
    fn a_repeated_section_is_merged() {
        let ini = Ini::parse("[a]\nx = 1\n[b]\ny = 2\n[a]\nz = 3\n");
        assert_eq!(ini.iter().count(), 2);
        assert_eq!(ini.get("a").unwrap().len(), 2);
    }

    #[test]
    fn upsert_into_an_empty_file_writes_one_section() {
        let out = upsert("", "dev", &entries(&[("a", "1"), ("b", "2")]), &[]);
        assert_eq!(out, "[dev]\na = 1\nb = 2\n");
    }

    #[test]
    fn upsert_appends_after_existing_content_with_one_blank_line() {
        let out = upsert("[x]\nk = v\n\n\n", "dev", &entries(&[("a", "1")]), &[]);
        assert_eq!(out, "[x]\nk = v\n\n[dev]\na = 1\n");
    }

    #[test]
    fn upsert_rewrites_in_place_and_preserves_everything_else() {
        let before =
            "# mine\n[dev]\n# keep me\na = old\nregion = eu-west-1\n\n[prod]\na = untouched\n";
        let out = upsert(before, "dev", &entries(&[("a", "new"), ("c", "3")]), &[]);
        assert_eq!(
            out,
            "# mine\n[dev]\n# keep me\na = new\nregion = eu-west-1\nc = 3\n\n[prod]\na = untouched\n"
        );
    }

    #[test]
    fn upsert_drops_identity_keys_the_new_entries_do_not_set() {
        let before = "[profile p]\nrole_arn = arn\nsource_profile = dev\nregion = eu-west-1\n";
        let out = upsert(
            before,
            "profile p",
            &entries(&[("sso_session", "main")]),
            &["role_arn", "source_profile", "sso_session"],
        );
        assert_eq!(out, "[profile p]\nregion = eu-west-1\nsso_session = main\n");
    }

    #[test]
    fn upsert_matches_the_exact_section_only() {
        let before = "[profile dev-admin]\na = 1\n";
        let out = upsert(before, "profile dev", &entries(&[("a", "2")]), &[]);
        assert!(out.starts_with("[profile dev-admin]\na = 1\n"));
        assert!(out.ends_with("[profile dev]\na = 2\n"));
    }

    #[cfg(unix)]
    #[test]
    fn write_private_creates_an_owner_only_file_and_replaces_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("credentials");
        write_private(&path, "one").unwrap();
        write_private(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }
}
