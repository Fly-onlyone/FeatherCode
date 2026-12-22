mod archive;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use std::{collections::HashSet, ops::RangeInclusive, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, ensure};
use extension::ExtensionCapability;
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};

pub use archive::{ArchiveFile, read_archive, verify_archive};

/// The assets of the one release that holds the index and every archive.
pub const RELEASE_ASSETS_URL: &str =
    "https://github.com/Fly-onlyone/FeatherCode/releases/download/extensions-v1/";
pub const INDEX_FILE_NAME: &str = "index.json";
pub const INDEX_FORMAT: u64 = 1;
pub const MAXIMUM_INDEX_SIZE: u64 = 4 * 1024 * 1024;
pub const MAXIMUM_ARCHIVE_SIZE: u64 = 64 * 1024 * 1024;

pub fn index_url() -> String {
    format!("{RELEASE_ASSETS_URL}{INDEX_FILE_NAME}")
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegistryIndex {
    pub entries: Vec<Arc<RegistryEntry>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub id: Arc<str>,
    pub name: String,
    pub version: Version,
    pub schema_version: i32,
    #[serde(default)]
    pub wasm_api_version: Option<Version>,
    pub archive: ArchiveReference,
    #[serde(default)]
    pub languages: Vec<RegistryLanguage>,
    /// Required, so that an entry that forgot its capabilities is refused instead of guessed.
    pub capabilities: Vec<ExtensionCapability>,
    #[serde(default)]
    pub preinstalled: bool,
    #[serde(default)]
    pub toolchain: Option<Toolchain>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveReference {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryLanguage {
    pub name: String,
    #[serde(default)]
    pub path_suffixes: Vec<String>,
    #[serde(default)]
    pub first_line_pattern: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toolchain {
    pub program: String,
    pub message: String,
}

/// The versions of the extension format that the running app can load.
#[derive(Debug, Clone)]
pub struct SupportedVersions {
    pub schema: RangeInclusive<i32>,
    pub wasm_api: RangeInclusive<Version>,
}

impl RegistryIndex {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Header {
            format: u64,
        }

        #[derive(Deserialize)]
        struct Contents {
            extensions: Vec<serde_json::Value>,
        }

        let header: Header =
            serde_json::from_slice(bytes).context("the extension index is not readable")?;
        ensure!(
            header.format == INDEX_FORMAT,
            "the extension index has format {}, but this version of the app reads format {INDEX_FORMAT}",
            header.format
        );
        let contents: Contents = serde_json::from_slice(bytes)
            .context("the extension index has no readable list of extensions")?;

        let mut known_ids = HashSet::new();
        let mut entries = Vec::new();
        for (position, value) in contents.extensions.into_iter().enumerate() {
            let label = value
                .get("id")
                .and_then(|id| id.as_str())
                .map_or_else(|| format!("number {position}"), |id| format!("{id:?}"));
            let entry = serde_json::from_value::<RegistryEntry>(value)
                .map_err(anyhow::Error::from)
                .and_then(|entry| {
                    entry.validate()?;
                    ensure!(known_ids.insert(entry.id.clone()), "the id is not unique");
                    Ok(entry)
                });
            match entry {
                Ok(entry) => entries.push(Arc::new(entry)),
                Err(error) => log::warn!("skipping extension index entry {label}: {error:#}"),
            }
        }
        Ok(Self { entries })
    }

    pub fn entry(&self, id: &str) -> Option<&Arc<RegistryEntry>> {
        self.entries.iter().find(|entry| entry.id.as_ref() == id)
    }

    /// Finds the extension for a file. The longest matching name wins, as it does for the
    /// languages of installed extensions; the first line only decides when no name matches.
    pub fn entry_for_file(
        &self,
        file_name: &str,
        first_line: Option<&str>,
        supported: &SupportedVersions,
    ) -> Option<&Arc<RegistryEntry>> {
        let mut best_match: Option<(usize, &Arc<RegistryEntry>)> = None;
        for entry in self.supported_entries(supported) {
            let matched_length = entry
                .languages
                .iter()
                .filter_map(|language| language.matched_suffix_length(file_name))
                .max();
            if let Some(length) = matched_length
                && best_match.is_none_or(|(best_length, _)| length > best_length)
            {
                best_match = Some((length, entry));
            }
        }
        if let Some((_, entry)) = best_match {
            return Some(entry);
        }

        let first_line = first_line?;
        self.supported_entries(supported).find(|entry| {
            entry
                .languages
                .iter()
                .any(|language| language.matches_first_line(first_line))
        })
    }

    fn supported_entries<'index>(
        &'index self,
        supported: &SupportedVersions,
    ) -> impl Iterator<Item = &'index Arc<RegistryEntry>> {
        self.entries
            .iter()
            .filter(|entry| entry.is_supported(supported))
    }
}

impl RegistryEntry {
    /// The name of the archive inside the release, and inside the folder of the installer.
    pub fn archive_file_name(&self) -> Result<&str> {
        let file_name = self
            .archive
            .url
            .strip_prefix(RELEASE_ASSETS_URL)
            .with_context(|| {
                format!(
                    "the archive address {:?} is outside the extension release",
                    self.archive.url
                )
            })?;
        ensure!(
            !file_name.is_empty()
                && !file_name.starts_with('.')
                && file_name.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_' | '+')
                }),
            "the archive name {file_name:?} is not a plain file name"
        );
        Ok(file_name)
    }

    pub fn is_supported(&self, supported: &SupportedVersions) -> bool {
        supported.schema.contains(&self.schema_version)
            && self
                .wasm_api_version
                .as_ref()
                .is_none_or(|version| supported.wasm_api.contains(version))
    }

    /// Whether this entry should replace what is installed. The same version replaces when a
    /// reviewed change gave it another archive or other capabilities; an older one never does.
    pub fn replaces(&self, installed: &RegistryEntry) -> bool {
        match self.version.cmp(&installed.version) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => {
                !self
                    .archive
                    .sha256
                    .eq_ignore_ascii_case(&installed.archive.sha256)
                    || self.capabilities != installed.capabilities
            }
        }
    }

    fn validate(&self) -> Result<()> {
        // The id becomes a folder name.
        ensure!(
            !self.id.is_empty()
                && self.id.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
                }),
            "the id is not a plain name"
        );
        self.archive_file_name()?;
        ensure!(
            self.archive.sha256.len() == 64
                && self
                    .archive
                    .sha256
                    .chars()
                    .all(|character| character.is_ascii_hexdigit()),
            "the SHA-256 is not 64 hexadecimal digits"
        );
        ensure!(
            (1..=MAXIMUM_ARCHIVE_SIZE).contains(&self.archive.size),
            "the archive size {} is outside the allowed range",
            self.archive.size
        );
        for language in &self.languages {
            if let Some(pattern) = &language.first_line_pattern {
                Regex::new(pattern).with_context(|| {
                    format!("the first line pattern of {} is not valid", language.name)
                })?;
            }
        }
        Ok(())
    }
}

impl RegistryLanguage {
    fn matched_suffix_length(&self, file_name: &str) -> Option<usize> {
        self.path_suffixes
            .iter()
            .filter(|suffix| {
                !suffix.is_empty()
                    && file_name
                        .strip_suffix(suffix.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            })
            .map(|suffix| suffix.len())
            .max()
    }

    fn matches_first_line(&self, first_line: &str) -> bool {
        self.first_line_pattern
            .as_ref()
            .and_then(|pattern| Regex::new(pattern).ok())
            .is_some_and(|pattern| pattern.is_match(first_line))
    }
}

pub const LONGEST_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);

/// How long to leave an extension alone after so many failures in a row.
pub fn pause_after_failures(failure_count: u32) -> Duration {
    match failure_count {
        0 => Duration::ZERO,
        1 => Duration::from_secs(5 * 60),
        2 => Duration::from_secs(60 * 60),
        _ => LONGEST_PAUSE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{entry_json, index_json};
    use serde_json::json;

    fn supported() -> SupportedVersions {
        SupportedVersions {
            schema: 0..=1,
            wasm_api: Version::new(0, 0, 1)..=Version::new(0, 7, 0),
        }
    }

    fn with(
        mut entry: serde_json::Value,
        key: &str,
        value: serde_json::Value,
    ) -> serde_json::Value {
        entry[key] = value;
        entry
    }

    fn language(name: &str, suffixes: &[&str], pattern: Option<&str>) -> serde_json::Value {
        json!([{ "name": name, "path_suffixes": suffixes, "first_line_pattern": pattern }])
    }

    fn ids(index: &RegistryIndex) -> Vec<&str> {
        index
            .entries
            .iter()
            .map(|entry| entry.id.as_ref())
            .collect()
    }

    fn parse_entry(entry: serde_json::Value) -> RegistryEntry {
        let index = RegistryIndex::parse(index_json([entry]).as_bytes()).unwrap();
        RegistryEntry::clone(index.entries.first().unwrap())
    }

    #[test]
    fn reads_the_documented_example() {
        let index = RegistryIndex::parse(
            json!({
                "format": 1,
                "source_commit": "0123456789012345678901234567890123456789",
                "extensions": [{
                    "id": "java",
                    "name": "Java",
                    "version": "6.8.12",
                    "schema_version": 1,
                    "wasm_api_version": "0.7.0",
                    "archive": {
                        "url": format!("{RELEASE_ASSETS_URL}java-6.8.12.tar.gz"),
                        "sha256": "ab".repeat(32),
                        "size": 123456
                    },
                    "source": {
                        "repository": "https://github.com/owner/name",
                        "commit": "0123456789012345678901234567890123456789",
                        "path": ""
                    },
                    "licenses": { "extension": "Apache-2.0", "grammars": { "java": "MIT" } },
                    "languages": [
                        { "name": "Java", "path_suffixes": ["java"], "first_line_pattern": null }
                    ],
                    "capabilities": [
                        { "kind": "process:exec", "command": "java", "args": ["**"] },
                        {
                            "kind": "download_file",
                            "host": "github.com",
                            "path": ["eclipse-jdtls", "**"]
                        },
                        { "kind": "npm:install", "package": "example" }
                    ],
                    "preinstalled": true,
                    "toolchain": { "program": "java", "message": "Java needs a JDK." }
                }]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();

        let entry = index.entry("java").unwrap();
        assert_eq!(entry.version, Version::new(6, 8, 12));
        assert_eq!(entry.capabilities.len(), 3);
        assert_eq!(entry.archive_file_name().unwrap(), "java-6.8.12.tar.gz");
        assert!(entry.preinstalled);
        assert_eq!(entry.toolchain.as_ref().unwrap().program, "java");
        assert!(entry.is_supported(&supported()));
    }

    #[test]
    fn refuses_an_unknown_format_and_broken_text() {
        let error = RegistryIndex::parse(br#"{"format": 2, "extensions": {}}"#).unwrap_err();
        assert!(error.to_string().contains("format 2"), "{error}");
        assert!(RegistryIndex::parse(b"<html>not found</html>").is_err());
        assert!(RegistryIndex::parse(br#"{"extensions": []}"#).is_err());
        assert!(RegistryIndex::parse(br#"{"format": 1}"#).is_err());
        assert!(RegistryIndex::parse(b"").is_err());
    }

    #[test]
    fn skips_entries_it_cannot_read_and_keeps_the_others() {
        let good = |id: &str| entry_json(id, "1.0.0", b"archive");
        let archive = |url: String, sha256: String, size: u64| json!({ "url": url, "sha256": sha256, "size": size });
        let url = || format!("{RELEASE_ASSETS_URL}broken.tar.gz");
        let mut without_capabilities = good("no-capabilities");
        without_capabilities
            .as_object_mut()
            .unwrap()
            .remove("capabilities");

        let index = RegistryIndex::parse(
            index_json([
                good("first"),
                json!("not an entry"),
                without_capabilities,
                with(good("bad-version"), "version", json!("latest")),
                with(
                    good("unknown-capability"),
                    "capabilities",
                    json!([{ "kind": "everything" }]),
                ),
                with(good("traversal"), "id", json!("../evil")),
                with(
                    good("other-host"),
                    "archive",
                    archive("https://example.com/other.tar.gz".into(), "0".repeat(64), 1),
                ),
                with(
                    good("not-encrypted"),
                    "archive",
                    archive(url().replace("https:", "http:"), "0".repeat(64), 1),
                ),
                with(
                    good("nested"),
                    "archive",
                    archive(
                        format!("{RELEASE_ASSETS_URL}../other/x.tar.gz"),
                        "0".repeat(64),
                        1,
                    ),
                ),
                with(
                    good("short-hash"),
                    "archive",
                    archive(url(), "0".repeat(63), 1),
                ),
                with(
                    good("too-large"),
                    "archive",
                    archive(url(), "0".repeat(64), MAXIMUM_ARCHIVE_SIZE + 1),
                ),
                with(good("empty"), "archive", archive(url(), "0".repeat(64), 0)),
                with(
                    good("bad-pattern"),
                    "languages",
                    language("X", &[], Some("(")),
                ),
                good("first"),
                good("last"),
            ])
            .as_bytes(),
        )
        .unwrap();

        assert_eq!(ids(&index), ["first", "last"]);
    }

    #[test]
    fn matches_suffix_whole_name_and_first_line() {
        let index = RegistryIndex::parse(
            index_json([
                with(
                    entry_json("php", "1.0.0", b""),
                    "languages",
                    language("PHP", &["php"], Some("^<\\?php")),
                ),
                with(
                    entry_json("blade", "1.0.0", b""),
                    "languages",
                    language("Blade", &["blade.php"], None),
                ),
                with(
                    entry_json("docker", "1.0.0", b""),
                    "languages",
                    language("Dockerfile", &["Dockerfile", "dockerfile"], None),
                ),
            ])
            .as_bytes(),
        )
        .unwrap();
        let find = |file_name: &str, first_line: Option<&str>| {
            index
                .entry_for_file(file_name, first_line, &supported())
                .map(|entry| entry.id.to_string())
        };

        assert_eq!(find("index.php", None).as_deref(), Some("php"));
        assert_eq!(find("page.blade.php", None).as_deref(), Some("blade"));
        assert_eq!(find("Dockerfile", None).as_deref(), Some("docker"));
        assert_eq!(find("web.dockerfile", None).as_deref(), Some("docker"));
        assert_eq!(find("myDockerfile", None), None);
        assert_eq!(find("indexphp", None), None);
        assert_eq!(
            find("script", Some("<?php echo 1;")).as_deref(),
            Some("php")
        );
        assert_eq!(find("script", Some("#!/bin/sh")), None);
        assert_eq!(
            find("Dockerfile", Some("<?php")).as_deref(),
            Some("docker"),
            "a name decides before the first line does"
        );
        assert_eq!(find("", None), None);
    }

    #[test]
    fn ignores_entries_for_a_newer_app() {
        let index = RegistryIndex::parse(
            index_json([
                with(
                    entry_json("new-api", "1.0.0", b""),
                    "wasm_api_version",
                    json!("0.8.0"),
                ),
                with(
                    entry_json("new-schema", "1.0.0", b""),
                    "schema_version",
                    json!(2),
                ),
                with(
                    entry_json("grammar-only", "1.0.0", b""),
                    "wasm_api_version",
                    json!(null),
                ),
            ])
            .as_bytes(),
        )
        .unwrap();

        let find = |id: &str| {
            index
                .entry_for_file(&format!("file.{id}"), None, &supported())
                .is_some()
        };
        assert!(!find("new-api"));
        assert!(!find("new-schema"));
        assert!(find("grammar-only"));
    }

    #[test]
    fn replaces_only_with_something_newer_or_changed() {
        let installed = parse_entry(entry_json("java", "1.10.0", b"archive"));

        assert!(!installed.replaces(&installed));
        assert!(parse_entry(entry_json("java", "1.11.0", b"archive")).replaces(&installed));
        assert!(!parse_entry(entry_json("java", "1.9.0", b"archive")).replaces(&installed));
        assert!(parse_entry(entry_json("java", "1.10.0", b"rebuilt")).replaces(&installed));
        assert!(
            parse_entry(with(
                entry_json("java", "1.10.0", b"archive"),
                "capabilities",
                json!([{ "kind": "npm:install", "package": "example" }]),
            ))
            .replaces(&installed)
        );
    }

    #[test]
    fn pauses_grow_up_to_a_day() {
        let minutes = |count| pause_after_failures(count).as_secs() / 60;
        assert_eq!(
            [minutes(0), minutes(1), minutes(2), minutes(3), minutes(40)],
            [0, 5, 60, 24 * 60, 24 * 60]
        );
    }
}
