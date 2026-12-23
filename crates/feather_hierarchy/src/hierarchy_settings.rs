use gpui::{Pixels, px};
use settings::{IntoGpui, RegisterSetting, Settings};
use workspace::dock::DockPosition;

#[derive(Clone, Debug, RegisterSetting)]
pub(crate) struct HierarchyPanelSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub default_height: Pixels,
}

impl Settings for HierarchyPanelSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let panel = content.hierarchy_panel.clone().unwrap_or_default();
        Self {
            button: panel.button.unwrap_or(true),
            // IntelliJ has it at the right, and never at the left.
            dock: match panel.dock {
                Some(settings::DockPosition::Bottom) => DockPosition::Bottom,
                Some(settings::DockPosition::Left | settings::DockPosition::Right) | None => {
                    DockPosition::Right
                }
            },
            default_width: panel.default_width.map_or(px(360.), IntoGpui::into_gpui),
            default_height: panel.default_height.map_or(px(300.), IntoGpui::into_gpui),
        }
    }
}
