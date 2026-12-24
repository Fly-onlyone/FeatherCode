use gpui::{Pixels, px};
use settings::{IntoGpui, RegisterSetting, Settings};
use workspace::dock::DockPosition;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoPattern {
    pub pattern: String,
    pub case_sensitive: bool,
    /// Empty for a pattern that is a filter of its own.
    pub name: String,
    /// As "#rrggbb".
    pub color: Option<String>,
}

#[derive(Clone, Debug, RegisterSetting)]
pub(crate) struct TodoSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub default_height: Pixels,
    pub patterns: Vec<TodoPattern>,
}

impl Settings for TodoSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let todo = content.todo.clone().unwrap_or_default();
        Self {
            button: todo.button.unwrap_or(true),
            dock: match todo.dock {
                Some(settings::DockPosition::Left) => DockPosition::Left,
                Some(settings::DockPosition::Right) => DockPosition::Right,
                Some(settings::DockPosition::Bottom) | None => DockPosition::Bottom,
            },
            default_width: todo.default_width.map_or(px(300.), IntoGpui::into_gpui),
            default_height: todo.default_height.map_or(px(300.), IntoGpui::into_gpui),
            patterns: todo
                .patterns
                .unwrap_or_default()
                .into_iter()
                .map(|pattern| TodoPattern {
                    pattern: pattern.pattern,
                    case_sensitive: pattern.case_sensitive.unwrap_or(false),
                    name: pattern.name.unwrap_or_default(),
                    color: pattern.color.filter(|color| !color.is_empty()),
                })
                .collect(),
        }
    }
}
