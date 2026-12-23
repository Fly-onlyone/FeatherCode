//! The published versions of Feather.

use std::{
    env::consts::ARCH,
    fs,
    io::{self, Write as _},
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use feather_update::{AvailableRelease, InstallerChecksum, Sha256Digest};
use futures::executor::block_on;
use http_client::{HttpClient, Url, read_proxy_from_env};
use reqwest_client::ReqwestClient;
use serde::Deserialize;
use util::ResultExt as _;

use crate::installation::Installation;

const USER_AGENT: &str = concat!("FeatherCode-Tray/", env!("CARGO_PKG_VERSION"));
const READ_TIMEOUT: Duration = Duration::from_secs(60);

pub fn http_client() -> Result<Arc<dyn HttpClient>> {
    let client = ReqwestClient::proxy_user_agent_and_read_timeout(
        proxy(paths::settings_file()),
        USER_AGENT,
        Some(READ_TIMEOUT),
    )
    .context("failed to prepare the connection to GitHub")?;
    Ok(Arc::new(client))
}

pub async fn fetch(client: Arc<dyn HttpClient>) -> Result<Vec<AvailableRelease>> {
    feather_update::fetch_releases(&*client, ARCH).await
}

/// Prints the version of the newest release when it is newer than the installed one. The icon
/// runs this in a process of its own, so that it never holds the memory of a network client.
/// Prints nothing, and connects to nothing, when the IDE's automatic updates are off.
pub fn print_newer_version() -> Result<()> {
    if !checks_by_itself(paths::settings_file(), paths::global_settings_file())? {
        return Ok(());
    }
    let installed_version = Installation::of_this_program()?.installed_version()?;
    let releases = block_on(fetch(http_client()?))?;
    if let Some(release) = feather_update::newer_release(&releases, &installed_version) {
        let mut output = std::io::stdout();
        writeln!(output, "{}", release.version)?;
        output.flush()?;
    }
    Ok(())
}

/// Downloads and checks the installer of `release`, or uses the one that an earlier attempt has
/// left in `target_path`.
pub async fn download(
    client: Arc<dyn HttpClient>,
    release: AvailableRelease,
    target_path: &Path,
    on_progress: impl FnMut(Option<f32>),
) -> Result<Sha256Digest> {
    if let InstallerChecksum::Digest(digest) = &release.checksum
        && target_path.is_file()
        && feather_update::verify_file(target_path, digest).is_ok()
    {
        return Ok(*digest);
    }
    if let Some(folder) = target_path.parent() {
        fs::create_dir_all(folder)
            .with_context(|| format!("failed to create {}", folder.display()))?;
    }
    feather_update::download_installer(&*client, &release, target_path, on_progress).await
}

/// Reads the IDE's `auto_update` setting, merged as the IDE merges it. Settings that cannot be
/// read are an error, because the user may have turned the updates off in them.
fn checks_by_itself(settings_file: &Path, global_settings_file: &Path) -> Result<bool> {
    #[derive(Default, Deserialize)]
    struct UpdateSetting {
        auto_update: Option<bool>,
        stable: Option<Box<UpdateSetting>>,
        windows: Option<Box<UpdateSetting>>,
    }

    fn read(path: &Path) -> Result<UpdateSetting> {
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(UpdateSetting::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        if contents.trim().is_empty() {
            return Ok(UpdateSetting::default());
        }
        settings::parse_json_with_comments(&contents)
            .with_context(|| format!("failed to parse {}", path.display()))
    }

    let user = read(settings_file)?;
    let global = read(global_settings_file)?;
    Ok(user
        .windows
        .and_then(|overrides| overrides.auto_update)
        .or_else(|| user.stable.and_then(|overrides| overrides.auto_update))
        .or(user.auto_update)
        .or(global.auto_update)
        .unwrap_or(true))
}

/// Reads the IDE's `proxy` setting, without the IDE's settings, which `--check` does not load.
fn proxy(settings_file: &Path) -> Option<Url> {
    #[derive(Default, Deserialize)]
    struct ProxySetting {
        proxy: Option<String>,
    }

    let setting = if settings_file.is_file() {
        fs::read_to_string(settings_file)
            .context("failed to read the settings")
            .and_then(|contents| {
                settings::parse_json_with_comments::<ProxySetting>(&contents)
                    .context("failed to parse the settings")
            })
            .log_err()
            .unwrap_or_default()
    } else {
        ProxySetting::default()
    };
    setting
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|proxy| !proxy.is_empty())
        .and_then(|proxy| proxy.parse::<Url>().log_err())
        .or_else(read_proxy_from_env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_updates_that_are_off_in_the_ide_stop_the_check() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("settings.json");
        let global_path = folder.path().join("global_settings.json");
        assert!(checks_by_itself(&path, &global_path)?);

        for (contents, checks) in [
            ("", true),
            (r#"{"theme": "One Dark"}"#, true),
            (
                r#"{
                    // A comment, as the IDE allows.
                    "auto_update": false,
                }"#,
                false,
            ),
            (r#"{"auto_update": true}"#, true),
            (r#"{"windows": {"auto_update": false}}"#, false),
            (r#"{"stable": {"auto_update": false}}"#, false),
            (
                r#"{"auto_update": false, "windows": {"auto_update": true}}"#,
                true,
            ),
            (r#"{"linux": {"auto_update": false}}"#, true),
        ] {
            fs::write(&path, contents)?;
            assert_eq!(checks_by_itself(&path, &global_path)?, checks, "{contents}");
        }

        fs::write(&path, "{}")?;
        fs::write(&global_path, r#"{"auto_update": false}"#)?;
        assert!(!checks_by_itself(&path, &global_path)?);

        fs::write(&path, r#"{"auto_update": false"#)?;
        assert!(checks_by_itself(&path, &global_path).is_err());
        Ok(())
    }

    #[test]
    fn the_proxy_comes_from_the_settings_of_the_ide() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("settings.json");
        fs::write(
            &path,
            r#"{
                // A comment, as the IDE allows.
                "theme": "One Dark",
                "proxy": "http://127.0.0.1:10809",
            }"#,
        )?;
        assert_eq!(proxy(&path), Some("http://127.0.0.1:10809".parse()?));

        fs::write(&path, r#"{"proxy": " "}"#)?;
        assert_eq!(proxy(&path), read_proxy_from_env());
        fs::write(&path, "")?;
        assert_eq!(proxy(&path), read_proxy_from_env());
        assert_eq!(
            proxy(&folder.path().join("missing.json")),
            read_proxy_from_env()
        );
        Ok(())
    }
}
