mod database_backup;
mod download;

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use futures::AsyncReadExt as _;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request, http::HeaderValue,
};
use semver::{BuildMetadata, Version};
use serde::{Deserialize, Serialize};

pub use database_backup::DatabaseBackups;
pub use download::{
    MAX_INSTALLER_BYTES, Sha256Digest, download_installer, download_verified, verify_file,
};

pub const REPOSITORY_SLUG: &str = "Fly-onlyone/FeatherCode";

/// The name of the file of [`UpdateHold`] in the data folder. The IDE and the tray share it.
pub const UPDATE_HOLD_FILE: &str = "update_hold.json";

const RELEASES_PER_PAGE: u32 = 100;
const GITHUB_API_VERSION: &str = "2022-11-28";
const FALLBACK_USER_AGENT: &str = "FeatherCode";
const MAX_ERROR_BODY_CHARACTERS: usize = 200;

const X64_TOKENS: [&str; 2] = ["x64", "x86_64"];
const ARM64_TOKENS: [&str; 2] = ["arm64", "aarch64"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableRelease {
    pub version: Version,
    pub installer_name: String,
    pub installer_url: String,
    pub checksum: InstallerChecksum,
}

/// Where the SHA-256 digest of an installer comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallerChecksum {
    Digest(Sha256Digest),
    /// The address of the `<installer>.sha256` file of the release, used when GitHub gives no
    /// digest.
    File(String),
}

/// Noted when the user goes back to an older version: without it, the next automatic update
/// would undo that at once. A file and not the database, which going back replaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateHold {
    /// The newest version that the user has turned away from. Automatic updates install
    /// nothing up to it.
    pub through: Version,
}

impl UpdateHold {
    pub fn holds_back(&self, version: &Version) -> bool {
        without_build_metadata(version.clone()) <= without_build_metadata(self.through.clone())
    }

    pub fn load(path: &Path) -> Result<Option<Self>> {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        serde_json::from_slice(&contents)
            .map(Some)
            .with_context(|| format!("{} is not valid", path.display()))
    }

    /// Writes `hold`, or removes the file for `None`.
    pub fn store(path: &Path, hold: Option<&Self>) -> Result<()> {
        let Some(hold) = hold else {
            return match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    Err(error).with_context(|| format!("failed to delete {}", path.display()))
                }
                _ => Ok(()),
            };
        };
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)
                .with_context(|| format!("failed to create {}", folder.display()))?;
        }
        let mut partial_path = OsString::from(path);
        partial_path.push(".partial");
        let partial_path = PathBuf::from(partial_path);
        fs::write(&partial_path, serde_json::to_vec(hold)?)
            .and_then(|()| fs::rename(&partial_path, path))
            .with_context(|| format!("failed to write {}", path.display()))
    }
}

pub fn releases_api_url() -> String {
    format!("https://api.github.com/repos/{REPOSITORY_SLUG}/releases?per_page={RELEASES_PER_PAGE}")
}

pub fn releases_page_url() -> String {
    format!("https://github.com/{REPOSITORY_SLUG}/releases")
}

pub fn issues_page_url() -> String {
    format!("https://github.com/{REPOSITORY_SLUG}/issues")
}

pub fn repository_url() -> String {
    format!("https://github.com/{REPOSITORY_SLUG}")
}

/// Returns the newest published release (pre-releases included) whose version is
/// greater than `current_version` and that carries a Windows installer for
/// `architecture` (a `std::env::consts::ARCH` value), or `None` when the
/// installed version is already the newest.
///
/// Makes the request of [`fetch_releases`].
pub async fn fetch_newer_release(
    client: &dyn HttpClient,
    current_version: &Version,
    architecture: &str,
) -> Result<Option<AvailableRelease>> {
    let releases = fetch_releases(client, architecture).await?;
    Ok(newer_release(&releases, current_version).cloned())
}

/// Returns every published release (pre-releases included) that can be installed on
/// `architecture`, the newest version first.
///
/// Makes one unauthenticated request, which counts against GitHub's limit of 60
/// requests per hour per IP address.
pub async fn fetch_releases(
    client: &dyn HttpClient,
    architecture: &str,
) -> Result<Vec<AvailableRelease>> {
    let user_agent = client
        .user_agent()
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static(FALLBACK_USER_AGENT));
    let request = Request::builder()
        .method(Method::GET)
        .uri(releases_api_url())
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .header("User-Agent", user_agent)
        .follow_redirects(RedirectPolicy::FollowLimit(5))
        .body(AsyncBody::empty())?;

    let mut response = client
        .send(request)
        .await
        .context("failed to reach the GitHub releases API")?;
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .context("failed to read the GitHub releases response")?;

    let status = response.status();
    ensure!(
        status.is_success(),
        "the GitHub releases API answered {status}{}: {}",
        if status == http_client::StatusCode::FORBIDDEN
            || status == http_client::StatusCode::TOO_MANY_REQUESTS
        {
            " (the unauthenticated rate limit of 60 requests per hour may be used up)"
        } else {
            ""
        },
        String::from_utf8_lossy(&body)
            .chars()
            .take(MAX_ERROR_BODY_CHARACTERS)
            .collect::<String>(),
    );

    parse_releases(&body, architecture)
}

/// Reads the JSON body of the GitHub "list releases" endpoint. Drafts, releases whose tag is not
/// a semantic version, and releases without a matching installer asset are skipped. So is an
/// installer without a checksum, because nothing could be checked after its download.
pub fn parse_releases(releases_json: &[u8], architecture: &str) -> Result<Vec<AvailableRelease>> {
    let releases: Vec<GithubRelease> = serde_json::from_slice(releases_json)
        .context("failed to parse the GitHub releases response")?;

    let mut releases = releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = parse_release_tag(&release.tag_name)?;
            let asset = installer_asset(&release.assets, architecture)?;
            let Some(checksum) = installer_checksum(asset, &release.assets) else {
                log::warn!("ignoring release {version}: its installer has no checksum");
                return None;
            };
            Some(AvailableRelease {
                version,
                installer_name: asset.name.clone(),
                installer_url: asset.browser_download_url.clone(),
                checksum,
            })
        })
        .collect::<Vec<_>>();
    releases.sort_by(|left, right| right.version.cmp(&left.version));
    Ok(releases)
}

/// Picks the release to update to from the list that [`fetch_releases`] returns.
pub fn newer_release<'a>(
    releases: &'a [AvailableRelease],
    current_version: &Version,
) -> Option<&'a AvailableRelease> {
    let current_version = without_build_metadata(current_version.clone());
    releases
        .iter()
        .filter(|release| release.version > current_version)
        .max_by(|left, right| left.version.cmp(&right.version))
}

/// Compares two versions the way releases are compared: without the build metadata, which an
/// installed version has and a release tag does not.
pub fn is_same_version(left: &Version, right: &Version) -> bool {
    without_build_metadata(left.clone()) == without_build_metadata(right.clone())
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    /// `sha256:` and the digest in hexadecimal. `null` when GitHub never computed it.
    #[serde(default)]
    digest: Option<String>,
}

fn without_build_metadata(mut version: Version) -> Version {
    version.build = BuildMetadata::EMPTY;
    version
}

fn parse_release_tag(tag_name: &str) -> Option<Version> {
    let version = tag_name.trim().trim_start_matches(['v', 'V']);
    match version.parse::<Version>() {
        Ok(version) => Some(without_build_metadata(version)),
        Err(error) => {
            log::debug!("ignoring release tag {tag_name:?}: {error}");
            None
        }
    }
}

/// Matches an `.exe` whose name starts with `feathercode` (the bundle script
/// publishes `FeatherCode-<arch>.exe`), ignoring case, and skips installers
/// named for the other CPU architecture.
fn installer_asset<'a>(assets: &'a [GithubAsset], architecture: &str) -> Option<&'a GithubAsset> {
    let (own_tokens, other_tokens) = match architecture {
        "aarch64" => (ARM64_TOKENS.as_slice(), X64_TOKENS.as_slice()),
        "x86_64" => (X64_TOKENS.as_slice(), ARM64_TOKENS.as_slice()),
        _ => (<&[&str]>::default(), <&[&str]>::default()),
    };

    let mut candidates = assets
        .iter()
        .filter(|asset| {
            let name = asset.name.to_ascii_lowercase();
            name.ends_with(".exe")
                && name.starts_with("feathercode")
                && !other_tokens.iter().any(|token| name.contains(token))
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|asset| {
        let name = asset.name.to_ascii_lowercase();
        !own_tokens.iter().any(|token| name.contains(token))
    });
    candidates.into_iter().next()
}

fn installer_checksum(
    installer: &GithubAsset,
    assets: &[GithubAsset],
) -> Option<InstallerChecksum> {
    let digest = installer
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .and_then(|digest| digest.parse().ok());
    if let Some(digest) = digest {
        return Some(InstallerChecksum::Digest(digest));
    }
    let checksum_file_name = format!("{}.sha256", installer.name);
    assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case(&checksum_file_name))
        .map(|asset| InstallerChecksum::File(asset.browser_download_url.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASES_FIXTURE: &str = r##"[
      {
        "tag_name": "v0.3.0",
        "draft": true,
        "prerelease": false,
        "assets": [
          {"name": "FeatherCode-Setup-x64-0.3.0.exe", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.3.0/FeatherCode-Setup-x64-0.3.0.exe"}
        ]
      },
      {
        "tag_name": "v0.2.0-test.3",
        "draft": false,
        "prerelease": true,
        "assets": [
          {"name": "FeatherCode-0.2.0-test.3.zip", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.3/FeatherCode-0.2.0-test.3.zip"}
        ]
      },
      {
        "tag_name": "v0.2.0-test.2",
        "draft": false,
        "prerelease": true,
        "assets": [
          {"name": "FeatherCode-Setup-x64-0.2.0-test.2.exe.sha256", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.2/FeatherCode-Setup-x64-0.2.0-test.2.exe.sha256"},
          {"name": "FeatherCode-Setup-arm64-0.2.0-test.2.exe", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.2/FeatherCode-Setup-arm64-0.2.0-test.2.exe"},
          {"name": "FeatherCode-Setup-x64-0.2.0-test.2.exe", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.2/FeatherCode-Setup-x64-0.2.0-test.2.exe"}
        ]
      },
      {
        "tag_name": "nightly",
        "draft": false,
        "prerelease": true,
        "assets": [
          {"name": "FeatherCode-Setup-x64-99.0.0.exe", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://example.invalid/nightly.exe"}
        ]
      },
      {
        "tag_name": "v0.1.0",
        "draft": false,
        "prerelease": false,
        "assets": [
          {"name": "feathercode-setup-x64-0.1.0.EXE", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.1.0/feathercode-setup-x64-0.1.0.EXE"}
        ]
      }
    ]"##;

    fn select_newer_release(
        releases_json: &[u8],
        current_version: &Version,
        architecture: &str,
    ) -> Result<Option<AvailableRelease>> {
        let releases = parse_releases(releases_json, architecture)?;
        Ok(newer_release(&releases, current_version).cloned())
    }

    #[test]
    fn picks_newest_prerelease_and_skips_drafts_and_unusable_releases() -> Result<()> {
        let current_version = Version::parse("0.1.0")?;
        let release =
            select_newer_release(RELEASES_FIXTURE.as_bytes(), &current_version, "x86_64")?
                .context("a newer release should be found")?;

        assert_eq!(release.version, Version::parse("0.2.0-test.2")?);
        assert_eq!(
            release.installer_name,
            "FeatherCode-Setup-x64-0.2.0-test.2.exe"
        );
        assert_eq!(
            release.installer_url,
            "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.2/FeatherCode-Setup-x64-0.2.0-test.2.exe"
        );
        Ok(())
    }

    #[test]
    fn picks_the_installer_for_the_running_architecture() -> Result<()> {
        let current_version = Version::parse("0.1.0")?;
        let release =
            select_newer_release(RELEASES_FIXTURE.as_bytes(), &current_version, "aarch64")?
                .context("a newer release should be found")?;

        assert_eq!(
            release.installer_name,
            "FeatherCode-Setup-arm64-0.2.0-test.2.exe"
        );
        Ok(())
    }

    #[test]
    fn returns_none_when_the_installed_version_is_the_newest() -> Result<()> {
        let current_version = Version::parse("0.2.0-test.2+abc123")?;
        let release =
            select_newer_release(RELEASES_FIXTURE.as_bytes(), &current_version, "x86_64")?;
        assert_eq!(release, None);
        Ok(())
    }

    #[test]
    fn a_stable_release_is_newer_than_its_prerelease() -> Result<()> {
        let releases_json = r##"[
          {"tag_name": "v0.2.0", "draft": false, "prerelease": false, "assets": [
            {"name": "FeatherCode-Setup-x64-0.2.0.exe", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://example.invalid/0.2.0.exe"}
          ]}
        ]"##;
        let current_version = Version::parse("0.2.0-test.2")?;
        let release = select_newer_release(releases_json.as_bytes(), &current_version, "x86_64")?
            .context("the stable release should be newer")?;
        assert_eq!(release.version, Version::parse("0.2.0")?);
        Ok(())
    }

    #[test]
    fn lists_older_releases_newest_first() -> Result<()> {
        let versions = parse_releases(RELEASES_FIXTURE.as_bytes(), "x86_64")?
            .into_iter()
            .map(|release| release.version.to_string())
            .collect::<Vec<_>>();
        assert_eq!(versions, ["0.2.0-test.2", "0.1.0"]);
        Ok(())
    }

    #[test]
    fn test_builds_are_ordered_by_number() -> Result<()> {
        let releases_json = ["0.1.0-pre.9", "0.1.0-pre.10", "0.1.0-pre.2"]
            .map(|version| {
                format!(
                    r#"{{"tag_name": "v{version}", "assets": [
                      {{"name": "FeatherCode-x86_64.exe", "browser_download_url": "https://example.invalid/{version}.exe",
                       "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}}
                    ]}}"#
                )
            })
            .join(",");
        let releases = parse_releases(format!("[{releases_json}]").as_bytes(), "x86_64")?;

        let versions = releases
            .iter()
            .map(|release| release.version.to_string())
            .collect::<Vec<_>>();
        assert_eq!(versions, ["0.1.0-pre.10", "0.1.0-pre.9", "0.1.0-pre.2"]);
        assert_eq!(
            newer_release(&releases, &Version::parse("0.1.0-pre.9+stable.abc")?),
            releases.first()
        );
        assert_eq!(
            newer_release(&releases, &Version::parse("0.1.0-pre.10+stable.abc")?),
            None
        );
        Ok(())
    }

    #[test]
    fn an_installer_needs_a_checksum() -> Result<()> {
        let releases_json = r##"[
          {"tag_name": "v0.4.0", "assets": [
            {"name": "FeatherCode-x86_64.exe", "browser_download_url": "https://example.invalid/0.4.0.exe"}
          ]},
          {"tag_name": "v0.3.0", "assets": [
            {"name": "FeatherCode-x86_64.exe", "digest": null, "browser_download_url": "https://example.invalid/0.3.0.exe"},
            {"name": "FeatherCode-x86_64.exe.sha256", "browser_download_url": "https://example.invalid/0.3.0.exe.sha256"}
          ]},
          {"tag_name": "v0.2.0", "assets": [
            {"name": "FeatherCode-x86_64.exe", "digest": "md5:abc", "browser_download_url": "https://example.invalid/0.2.0.exe"}
          ]},
          {"tag_name": "v0.1.0", "assets": [
            {"name": "FeatherCode-x86_64.exe", "digest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "browser_download_url": "https://example.invalid/0.1.0.exe"}
          ]}
        ]"##;
        let checksums = parse_releases(releases_json.as_bytes(), "x86_64")?
            .into_iter()
            .map(|release| (release.version, release.checksum))
            .collect::<Vec<_>>();
        assert_eq!(
            checksums,
            [
                (
                    Version::new(0, 3, 0),
                    InstallerChecksum::File("https://example.invalid/0.3.0.exe.sha256".to_string())
                ),
                (
                    Version::new(0, 1, 0),
                    InstallerChecksum::Digest(Sha256Digest::of(b""))
                ),
            ]
        );
        Ok(())
    }

    #[test]
    fn build_metadata_does_not_make_another_version() -> Result<()> {
        let installed = Version::parse("0.1.0-pre.2+stable.abc")?;
        assert!(is_same_version(&installed, &Version::parse("0.1.0-pre.2")?));
        assert!(!is_same_version(
            &installed,
            &Version::parse("0.1.0-pre.3")?
        ));
        Ok(())
    }

    #[test]
    fn a_hold_ends_with_a_version_newer_than_the_one_left() -> Result<()> {
        let hold = UpdateHold {
            through: Version::parse("0.2.0")?,
        };
        assert!(hold.holds_back(&Version::parse("0.1.0")?));
        assert!(hold.holds_back(&Version::parse("0.2.0+stable.abc")?));
        assert!(hold.holds_back(&Version::parse("0.2.0-pre.1")?));
        assert!(!hold.holds_back(&Version::parse("0.2.1")?));
        Ok(())
    }

    #[test]
    fn a_hold_is_read_as_it_was_written_until_it_is_removed() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("data").join(UPDATE_HOLD_FILE);
        assert_eq!(UpdateHold::load(&path)?, None);
        UpdateHold::store(&path, None)?;

        let hold = UpdateHold {
            through: Version::parse("0.2.0-pre.3")?,
        };
        UpdateHold::store(&path, Some(&hold))?;
        assert_eq!(UpdateHold::load(&path)?, Some(hold));

        UpdateHold::store(&path, None)?;
        assert_eq!(UpdateHold::load(&path)?, None);

        std::fs::write(&path, "{")?;
        assert!(UpdateHold::load(&path).is_err());
        Ok(())
    }

    #[test]
    fn rejects_a_response_that_is_not_a_release_list() {
        let current_version = Version::new(0, 1, 0);
        let result = select_newer_release(
            br#"{"message": "API rate limit exceeded"}"#,
            &current_version,
            "x86_64",
        );
        assert!(result.is_err());
    }
}
