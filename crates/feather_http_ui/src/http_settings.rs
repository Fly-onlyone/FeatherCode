use client::ProxySettings;
use feather_http::{ClientSettings, ProxyChoice};
use gpui::{App, Pixels, px};
use settings::{IntoGpui, RegisterSetting, Settings};
use std::time::Duration;
use workspace::dock::DockPosition;

const MEGABYTE: u64 = 1024 * 1024;
const KILOBYTE: u64 = 1024;

#[derive(Clone, Debug, RegisterSetting)]
pub(crate) struct HttpClientSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub default_height: Pixels,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    /// In bytes.
    pub memory_limit: u64,
    /// In bytes.
    pub formatting_limit: u64,
}

impl Settings for HttpClientSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let http = content.http_client.clone().unwrap_or_default();
        Self {
            button: http.button.unwrap_or(true),
            dock: match http.dock {
                Some(settings::DockPosition::Left) => DockPosition::Left,
                Some(settings::DockPosition::Right) => DockPosition::Right,
                Some(settings::DockPosition::Bottom) | None => DockPosition::Bottom,
            },
            default_width: http.default_width.map_or(px(480.), IntoGpui::into_gpui),
            default_height: http.default_height.map_or(px(320.), IntoGpui::into_gpui),
            connect_timeout: Duration::from_secs(http.connect_timeout.unwrap_or(60)),
            read_timeout: Duration::from_secs(http.read_timeout.unwrap_or(60)),
            memory_limit: http.memory_limit.unwrap_or(8).saturating_mul(MEGABYTE),
            formatting_limit: http
                .formatting_limit
                .unwrap_or(1024)
                .saturating_mul(KILOBYTE),
        }
    }
}

pub(crate) fn content_position(position: DockPosition) -> settings::DockPosition {
    match position {
        DockPosition::Left => settings::DockPosition::Left,
        DockPosition::Bottom => settings::DockPosition::Bottom,
        DockPosition::Right => settings::DockPosition::Right,
    }
}

/// What applies to every request of the IDE.
pub(crate) fn client_settings(cx: &App) -> ClientSettings {
    let settings = HttpClientSettings::get_global(cx);
    let proxy = ProxySettings::get_global(cx)
        .proxy
        .clone()
        .map(ProxyChoice::Url)
        .unwrap_or_default();
    ClientSettings {
        proxy,
        memory_limit: usize::try_from(settings.memory_limit).unwrap_or(usize::MAX),
        connect_timeout: settings.connect_timeout,
        read_timeout: settings.read_timeout,
        ..ClientSettings::default()
    }
}
