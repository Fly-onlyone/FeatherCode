use anyhow::{Context as _, Result, ensure};
use futures::AsyncReadExt as _;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request, http::HeaderValue,
};
use semver::{BuildMetadata, Version};
use serde::Deserialize;

pub const REPOSITORY_SLUG: &str = "Fly-onlyone/FeatherCode";

const RELEASES_PER_PAGE: u32 = 100;
const GITHUB_API_VERSION: &str = "2022-11-28";
const FALLBACK_USER_AGENT: &str = "FeatherCode";
const MAX_ERROR_BODY_CHARACTERS: usize = 200;

const X64_TOKENS: [&str; 2] = ["x64", "x86_64"];
const ARM64_TOKENS: [&str; 2] = ["arm64", "aarch64"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRelease {
    pub version: Version,
    pub installer_name: String,
    pub installer_url: String,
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
/// Makes one unauthenticated request, which counts against GitHub's limit of 60
/// requests per hour per IP address.
pub async fn fetch_newer_release(
    client: &dyn HttpClient,
    current_version: &Version,
    architecture: &str,
) -> Result<Option<AvailableRelease>> {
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

    select_newer_release(&body, current_version, architecture)
}

/// Picks the release to update to from the JSON body of the GitHub "list
/// releases" endpoint. Drafts, releases whose tag is not a semantic version, and
/// releases without a matching installer asset are skipped.
pub fn select_newer_release(
    releases_json: &[u8],
    current_version: &Version,
    architecture: &str,
) -> Result<Option<AvailableRelease>> {
    let releases: Vec<GithubRelease> = serde_json::from_slice(releases_json)
        .context("failed to parse the GitHub releases response")?;

    let current_version = without_build_metadata(current_version.clone());
    let newest = releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = parse_release_tag(&release.tag_name)?;
            let asset = installer_asset(release.assets, architecture)?;
            Some(AvailableRelease {
                version,
                installer_name: asset.name,
                installer_url: asset.browser_download_url,
            })
        })
        .filter(|release| release.version > current_version)
        .max_by(|left, right| left.version.cmp(&right.version));
    Ok(newest)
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
fn installer_asset(assets: Vec<GithubAsset>, architecture: &str) -> Option<GithubAsset> {
    let (own_tokens, other_tokens) = match architecture {
        "aarch64" => (ARM64_TOKENS.as_slice(), X64_TOKENS.as_slice()),
        "x86_64" => (X64_TOKENS.as_slice(), ARM64_TOKENS.as_slice()),
        _ => (<&[&str]>::default(), <&[&str]>::default()),
    };

    let mut candidates = assets
        .into_iter()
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

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASES_FIXTURE: &str = r##"[
      {
        "tag_name": "v0.3.0",
        "draft": true,
        "prerelease": false,
        "assets": [
          {"name": "FeatherCode-Setup-x64-0.3.0.exe", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.3.0/FeatherCode-Setup-x64-0.3.0.exe"}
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
          {"name": "FeatherCode-Setup-arm64-0.2.0-test.2.exe", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.2/FeatherCode-Setup-arm64-0.2.0-test.2.exe"},
          {"name": "FeatherCode-Setup-x64-0.2.0-test.2.exe", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.2.0-test.2/FeatherCode-Setup-x64-0.2.0-test.2.exe"}
        ]
      },
      {
        "tag_name": "nightly",
        "draft": false,
        "prerelease": true,
        "assets": [
          {"name": "FeatherCode-Setup-x64-99.0.0.exe", "browser_download_url": "https://example.invalid/nightly.exe"}
        ]
      },
      {
        "tag_name": "v0.1.0",
        "draft": false,
        "prerelease": false,
        "assets": [
          {"name": "feathercode-setup-x64-0.1.0.EXE", "browser_download_url": "https://github.com/Fly-onlyone/FeatherCode/releases/download/v0.1.0/feathercode-setup-x64-0.1.0.EXE"}
        ]
      }
    ]"##;

    #[test]
    fn picks_newest_prerelease_and_skips_drafts_and_unusable_releases() -> Result<()> {
        let current_version = Version::parse("0.1.0")?;
        let release = select_newer_release(
            RELEASES_FIXTURE.as_bytes(),
            &current_version,
            "x86_64",
        )?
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
        let release = select_newer_release(
            RELEASES_FIXTURE.as_bytes(),
            &current_version,
            "aarch64",
        )?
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
        let release = select_newer_release(
            RELEASES_FIXTURE.as_bytes(),
            &current_version,
            "x86_64",
        )?;
        assert_eq!(release, None);
        Ok(())
    }

    #[test]
    fn a_stable_release_is_newer_than_its_prerelease() -> Result<()> {
        let releases_json = r##"[
          {"tag_name": "v0.2.0", "draft": false, "prerelease": false, "assets": [
            {"name": "FeatherCode-Setup-x64-0.2.0.exe", "browser_download_url": "https://example.invalid/0.2.0.exe"}
          ]}
        ]"##;
        let current_version = Version::parse("0.2.0-test.2")?;
        let release = select_newer_release(releases_json.as_bytes(), &current_version, "x86_64")?
            .context("the stable release should be newer")?;
        assert_eq!(release.version, Version::parse("0.2.0")?);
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
