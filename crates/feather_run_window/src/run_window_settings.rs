use gpui::{Pixels, px};
use settings::{IntoGpui, RegisterSetting, Settings};
use workspace::dock::DockPosition;

#[derive(Clone, Debug, RegisterSetting)]
pub struct RunWindowSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub default_height: Pixels,
}

impl Settings for RunWindowSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let window = content.run_window.clone().unwrap_or_default();
        Self {
            button: window.button.unwrap_or(true),
            dock: match window.dock {
                Some(settings::DockPosition::Left) => DockPosition::Left,
                Some(settings::DockPosition::Right) => DockPosition::Right,
                Some(settings::DockPosition::Bottom) | None => DockPosition::Bottom,
            },
            default_width: window.default_width.map_or(px(480.), IntoGpui::into_gpui),
            default_height: window.default_height.map_or(px(320.), IntoGpui::into_gpui),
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
