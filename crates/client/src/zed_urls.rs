//! Contains helper functions for constructing URLs to various Zed-related pages.
//!
//! These URLs will adapt to the configured server URL in order to construct
//! links appropriate for the environment (e.g., by linking to a local copy of
//! zed.dev in development).
//!
//! Feather: the configured server URL is the Feather repository on GitHub, so
//! those links land on that repository instead of a Zed host. The links to
//! documentation lead to the guide of Feather.

use gpui::App;
use settings::Settings;

use crate::ClientSettings;

fn server_url(cx: &App) -> &str {
    &ClientSettings::get_global(cx).server_url
}

fn docs_url(_cx: &App) -> String {
    util::feather_guide::GUIDE_URL.to_string()
}

/// Returns the URL to the account page on zed.dev.
pub fn account_url(cx: &App) -> String {
    server_url(cx).to_string()
}

/// Returns the URL to the start trial page on zed.dev.
pub fn start_trial_url(cx: &App) -> String {
    server_url(cx).to_string()
}

/// Returns the URL to the upgrade page on zed.dev.
pub fn upgrade_to_zed_pro_url(cx: &App) -> String {
    server_url(cx).to_string()
}

/// Returns the URL to Zed's edit prediction documentation.
pub fn edit_prediction_docs(cx: &App) -> String {
    docs_url(cx)
}

/// Returns the URL to Zed's Agent sandboxing documentation.
///
/// Feather: the guide has no page about it, so `section` is not used.
pub fn sandboxing_docs(_section: Option<&str>, cx: &App) -> String {
    docs_url(cx)
}
pub fn llm_provider_docs(cx: &App) -> String {
    docs_url(cx)
}

/// Returns the URL to Zed's ACP registry blog post.
pub fn acp_registry_blog(cx: &App) -> String {
    server_url(cx).to_string()
}
