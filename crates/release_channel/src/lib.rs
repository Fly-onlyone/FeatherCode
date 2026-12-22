//! Provides constructs for the Zed app version and release channel.

#![deny(missing_docs)]

use std::{borrow::Cow, env, str::FromStr, sync::LazyLock};

use gpui::{App, Global};
use semver::Version;

// Feather: docs live in the repository README; there is no separate docs site.
const ZED_DOCS_URL: &str = "https://github.com/Fly-onlyone/FeatherCode/blob/feather/README.md";

/// Replaces the upstream product name in `text` with this product's name.
/// Quoted or backticked text names setting values and stays as written.
// Feather: applied where upstream text is shown, so its many source lines stay mergeable.
pub fn brand_text(text: &str) -> Cow<'_, str> {
    const UPSTREAM_NAME: &str = "Zed";
    // The company, the fonts and the theme keep their names.
    const KEPT_PHRASES: [&str; 4] = ["Zed Industries", "Zed Plex", "Zed (Default)", "Zed Default"];

    fn is_word_character(character: char) -> bool {
        character.is_alphanumeric() || character == '_'
    }

    let mut branded = String::new();
    let mut copied_up_to = 0;
    let mut open_quote = None;
    let mut previous = None;
    for (index, character) in text.char_indices() {
        if character == '"' || character == '`' {
            match open_quote {
                None => open_quote = Some(character),
                Some(quote) if quote == character => open_quote = None,
                Some(_) => {}
            }
        } else if open_quote.is_none() && !previous.is_some_and(is_word_character) {
            let rest = &text[index..];
            if let Some(after) = rest.strip_prefix(UPSTREAM_NAME)
                && !after.starts_with(is_word_character)
                && !KEPT_PHRASES.iter().any(|phrase| rest.starts_with(phrase))
            {
                branded.push_str(&text[copied_up_to..index]);
                branded.push_str("Feather");
                copied_up_to = index + UPSTREAM_NAME.len();
            }
        }
        previous = Some(character);
    }

    if copied_up_to == 0 {
        Cow::Borrowed(text)
    } else {
        branded.push_str(&text[copied_up_to..]);
        Cow::Owned(branded)
    }
}

/// stable | dev | nightly | preview
pub static RELEASE_CHANNEL_NAME: LazyLock<String> = LazyLock::new(|| {
    if cfg!(debug_assertions) {
        env::var("ZED_RELEASE_CHANNEL").unwrap_or_else(|_| compile_time_release_channel_name())
    } else {
        compile_time_release_channel_name()
    }
});

/// When a crate in zed is used as a dependency that uses the `crane` nix
/// library, it vendors each crate separately and builds it in isolation, which
/// makes the `include_str!` fail.
///
/// The build script checks for `$ZED_RELEASE_CHANNEL` and emits the `cfg`
#[cfg(__do_not_set_zed_release_channel)]
fn compile_time_release_channel_name() -> String {
    env!("ZED_RELEASE_CHANNEL").trim().to_string()
}

#[cfg(not(__do_not_set_zed_release_channel))]
fn compile_time_release_channel_name() -> String {
    include_str!("../../zed/RELEASE_CHANNEL").trim().to_string()
}

#[doc(hidden)]
pub static RELEASE_CHANNEL: LazyLock<ReleaseChannel> =
    LazyLock::new(|| match ReleaseChannel::from_str(&RELEASE_CHANNEL_NAME) {
        Ok(channel) => channel,
        _ => panic!("invalid release channel {}", *RELEASE_CHANNEL_NAME),
    });

/// The app identifier for the current release channel, Windows only.
#[cfg(target_os = "windows")]
pub fn app_identifier() -> &'static str {
    // Feather: one identity for every channel; it derives the mutex and pipe names.
    match *RELEASE_CHANNEL {
        ReleaseChannel::Dev => "FeatherCode-Editor",
        ReleaseChannel::Nightly => "FeatherCode-Editor",
        ReleaseChannel::Preview => "FeatherCode-Editor",
        ReleaseChannel::Stable => "FeatherCode-Editor",
    }
}

/// The Git commit SHA that Zed was built at.
#[derive(Clone, Eq, Debug, PartialEq)]
pub struct AppCommitSha(String);

struct GlobalAppCommitSha(AppCommitSha);

impl Global for GlobalAppCommitSha {}

impl AppCommitSha {
    /// Creates a new [`AppCommitSha`].
    pub fn new(sha: String) -> Self {
        AppCommitSha(sha)
    }

    /// Returns the global [`AppCommitSha`], if one is set.
    pub fn try_global(cx: &App) -> Option<AppCommitSha> {
        cx.try_global::<GlobalAppCommitSha>()
            .map(|sha| sha.0.clone())
    }

    /// Sets the global [`AppCommitSha`].
    pub fn set_global(sha: AppCommitSha, cx: &mut App) {
        cx.set_global(GlobalAppCommitSha(sha))
    }

    /// Returns the full commit SHA.
    pub fn full(&self) -> String {
        self.0.to_string()
    }

    /// Returns the short (7 character) commit SHA.
    pub fn short(&self) -> String {
        self.0.chars().take(7).collect()
    }
}

struct GlobalAppVersion(Version);

impl Global for GlobalAppVersion {}

/// The version of Zed.
pub struct AppVersion;

impl AppVersion {
    /// Load the app version from env.
    pub fn load(
        pkg_version: &str,
        build_id: Option<&str>,
        commit_sha: Option<AppCommitSha>,
    ) -> Version {
        let mut version: Version = if let Ok(from_env) = env::var("ZED_APP_VERSION") {
            from_env.parse().expect("invalid ZED_APP_VERSION")
        } else {
            pkg_version.parse().expect("invalid version in Cargo.toml")
        };
        let mut pre = String::from(RELEASE_CHANNEL.dev_name());

        if let Some(build_id) = build_id {
            pre.push('.');
            pre.push_str(&build_id);
        }

        if let Some(sha) = commit_sha {
            pre.push('.');
            pre.push_str(&sha.0);
        }
        if let Ok(build) = semver::BuildMetadata::new(&pre) {
            version.build = build;
        }

        version
    }

    /// Returns the global version number.
    pub fn global(cx: &App) -> Version {
        if cx.has_global::<GlobalAppVersion>() {
            cx.global::<GlobalAppVersion>().0.clone()
        } else {
            Version::new(0, 0, 0)
        }
    }
}

/// A Zed release channel.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum ReleaseChannel {
    /// The development release channel.
    ///
    /// Used for local debug builds of Zed.
    #[default]
    Dev,

    /// The Nightly release channel.
    Nightly,

    /// The Preview release channel.
    Preview,

    /// The Stable release channel.
    Stable,
}

struct GlobalReleaseChannel(ReleaseChannel);

impl Global for GlobalReleaseChannel {}

/// Initializes the release channel.
pub fn init(app_version: Version, cx: &mut App) {
    cx.set_global(GlobalAppVersion(app_version));
    cx.set_global(GlobalReleaseChannel(*RELEASE_CHANNEL))
}

/// Initializes the release channel for tests that rely on fake release channel.
pub fn init_test(app_version: Version, release_channel: ReleaseChannel, cx: &mut App) {
    cx.set_global(GlobalAppVersion(app_version));
    cx.set_global(GlobalReleaseChannel(release_channel))
}

/// Returns the Zed docs URL for the current release channel for the given
/// `slug`.
pub fn docs_url(slug: &str, cx: &App) -> String {
    ReleaseChannel::try_global(cx)
        .unwrap_or(*RELEASE_CHANNEL)
        .docs_url(slug)
}

impl ReleaseChannel {
    /// All release channels.
    pub const ALL: [ReleaseChannel; 4] = [
        ReleaseChannel::Dev,
        ReleaseChannel::Nightly,
        ReleaseChannel::Preview,
        ReleaseChannel::Stable,
    ];

    /// Returns the global [`ReleaseChannel`].
    pub fn global(cx: &App) -> Self {
        cx.global::<GlobalReleaseChannel>().0
    }

    /// Returns the global [`ReleaseChannel`], if one is set.
    pub fn try_global(cx: &App) -> Option<Self> {
        cx.try_global::<GlobalReleaseChannel>()
            .map(|channel| channel.0)
    }

    /// Returns whether we want to poll for updates for this [`ReleaseChannel`]
    pub fn poll_for_updates(&self) -> bool {
        !matches!(self, ReleaseChannel::Dev)
    }

    /// Returns the display name for this [`ReleaseChannel`].
    pub fn display_name(&self) -> &'static str {
        // Feather: no channel suffix in the display name.
        match self {
            ReleaseChannel::Dev => "Feather",
            ReleaseChannel::Nightly => "Feather",
            ReleaseChannel::Preview => "Feather",
            ReleaseChannel::Stable => "Feather",
        }
    }

    /// Returns the programmatic name for this [`ReleaseChannel`].
    pub fn dev_name(&self) -> &'static str {
        match self {
            ReleaseChannel::Dev => "dev",
            ReleaseChannel::Nightly => "nightly",
            ReleaseChannel::Preview => "preview",
            ReleaseChannel::Stable => "stable",
        }
    }

    /// Returns the platform-specific application ID for this release channel.
    pub fn app_id(&self) -> &'static str {
        // Feather: one application ID for every channel.
        if cfg!(target_os = "windows") {
            // Must match the AppUserModelID on the Windows installer's shortcuts
            // (`$appUserId` in `script/bundle-windows.ps1`).
            match self {
                ReleaseChannel::Dev
                | ReleaseChannel::Nightly
                | ReleaseChannel::Preview
                | ReleaseChannel::Stable => "FeatherCode.Editor",
            }
        } else {
            // Used as the Wayland application ID and X11 WM_CLASS.
            // Must also match the macOS bundle identifier.
            match self {
                ReleaseChannel::Dev
                | ReleaseChannel::Nightly
                | ReleaseChannel::Preview
                | ReleaseChannel::Stable => "io.github.Fly-onlyone.FeatherCode",
            }
        }
    }

    /// Returns the query parameter for this [`ReleaseChannel`].
    pub fn release_query_param(&self) -> Option<&'static str> {
        match self {
            Self::Dev => None,
            Self::Nightly => Some("nightly=1"),
            Self::Preview => Some("preview=1"),
            Self::Stable => None,
        }
    }

    /// Returns the docs URL for this [`ReleaseChannel`]. Every slug maps to the
    /// repository README, because the upstream docs describe Zed, not Feather.
    pub fn docs_url(&self, _slug: &str) -> String {
        ZED_DOCS_URL.to_string()
    }
}

/// Error indicating that release channel string does not match any known release channel names.
#[derive(Copy, Clone, Debug, Hash, PartialEq)]
pub struct InvalidReleaseChannel;

impl FromStr for ReleaseChannel {
    type Err = InvalidReleaseChannel;

    fn from_str(channel: &str) -> Result<Self, Self::Err> {
        Ok(match channel {
            "dev" => ReleaseChannel::Dev,
            "nightly" => ReleaseChannel::Nightly,
            "preview" => ReleaseChannel::Preview,
            "stable" => ReleaseChannel::Stable,
            _ => return Err(InvalidReleaseChannel),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::{ReleaseChannel, brand_text};

    #[test]
    fn test_brand_text_replaces_whole_words() {
        assert_eq!(
            brand_text("Zed uses Zed's defaults. Restart Zed."),
            "Feather uses Feather's defaults. Restart Feather."
        );
        assert_eq!(
            brand_text("ZedPredict, Zeds, reZed and $ZED_PATH"),
            "ZedPredict, Zeds, reZed and $ZED_PATH"
        );
    }

    #[test]
    fn test_brand_text_keeps_quoted_values() {
        assert_eq!(
            brand_text(r#"The "Zed" keymap and `Zed` value of Zed"#),
            r#"The "Zed" keymap and `Zed` value of Feather"#
        );
        assert_eq!(brand_text(r#"`a "b` Zed"#), r#"`a "b` Feather"#);
    }

    #[test]
    fn test_brand_text_keeps_proper_names() {
        let text = "Zed Industries, Zed Plex Mono, Zed (Default), Zed Default";
        assert_eq!(brand_text(text), text);
    }

    #[test]
    fn test_brand_text_borrows_unchanged_text() {
        assert!(matches!(brand_text("Nothing to rename"), Cow::Borrowed(_)));
    }

    #[test]
    fn test_docs_url_for_release_channel() {
        for channel in ReleaseChannel::ALL {
            assert_eq!(
                channel.docs_url("settings"),
                "https://github.com/Fly-onlyone/FeatherCode/blob/feather/README.md"
            );
        }
    }
}
