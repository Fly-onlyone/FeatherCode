//! Feather: Quick Switch Scheme, the popup of Ctrl+` that changes the color scheme, the theme,
//! the keymap, the indentation and the density without opening the settings.

use std::sync::Arc;

use editor::Editor;
use fs::Fs;
use gpui::{App, DismissEvent, ReadGlobal as _, Task, actions};
use keymap_editor::KeymapChoice;
use language::LanguageName;
use picker::{Picker, PickerDelegate};
use settings::{BaseKeymap, Settings as _, SettingsStore, ThemeAppearanceMode, UiDensity};
use theme::{Appearance, ThemeRegistry};
use theme_settings::{ThemeSelection, ThemeSettings};
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::{AppState, Workspace};

actions!(
    feather_settings,
    [
        /// Chooses another color scheme, theme, keymap, code style or density.
        QuickSwitchScheme
    ]
);

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(open);
    })
    .detach();
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Level {
    Top,
    ColorScheme,
    Theme,
    Keymap,
    CodeStyle,
    ViewMode,
}

impl Level {
    const BELOW_TOP: [(Self, &'static str); 5] = [
        (Self::ColorScheme, "Editor Color Scheme"),
        (Self::Theme, "Theme"),
        (Self::Keymap, "Keymap"),
        (Self::CodeStyle, "Code Style"),
        (Self::ViewMode, "View Mode"),
    ];
}

#[derive(Clone, Debug)]
enum Choice {
    Open(Level),
    Scheme(SharedString),
    Appearance(ThemeAppearanceMode),
    Keymap(KeymapChoice),
    Indentation { hard_tabs: bool, size: Option<u32> },
    Density(UiDensity),
}

struct Entry {
    label: SharedString,
    is_current: bool,
    choice: Choice,
}

struct QuickSwitch {
    level: Level,
    /// The language of the editor the popup was opened from, for Code Style.
    language: Option<LanguageName>,
    saved_keymaps: Vec<String>,
    entries: Vec<Entry>,
    /// Indices into `entries` of those that pass the filter.
    matches: Vec<usize>,
    selected_index: usize,
}

fn entry(label: impl Into<SharedString>, is_current: bool, choice: Choice) -> Entry {
    Entry {
        label: label.into(),
        is_current,
        choice,
    }
}

impl QuickSwitch {
    fn entries_of(&self, level: Level, cx: &App) -> Vec<Entry> {
        match level {
            Level::Top => Level::BELOW_TOP
                .iter()
                .map(|&(level, label)| entry(label, false, Choice::Open(level)))
                .collect(),
            Level::ColorScheme => {
                let current = cx.theme().name.clone();
                ThemeRegistry::global(cx)
                    .list_names()
                    .into_iter()
                    .map(|name| entry(name.clone(), name == current, Choice::Scheme(name)))
                    .collect()
            }
            Level::Theme => {
                let current = ThemeSettings::get_global(cx).theme.mode();
                [
                    ("Light", ThemeAppearanceMode::Light),
                    ("Dark", ThemeAppearanceMode::Dark),
                    ("Sync with OS", ThemeAppearanceMode::System),
                ]
                .into_iter()
                .map(|(label, mode)| entry(label, current == Some(mode), Choice::Appearance(mode)))
                .collect()
            }
            Level::Keymap => {
                let base = *BaseKeymap::get_global(cx);
                BaseKeymap::OPTIONS
                    .iter()
                    .map(|&(name, keymap)| {
                        entry(
                            name,
                            keymap == base,
                            Choice::Keymap(KeymapChoice::BuiltIn(keymap)),
                        )
                    })
                    .chain(self.saved_keymaps.iter().map(|name| {
                        entry(
                            name.clone(),
                            false,
                            Choice::Keymap(KeymapChoice::Saved(name.clone())),
                        )
                    }))
                    .collect()
            }
            Level::CodeStyle => [
                ("2 spaces", false, Some(2)),
                ("4 spaces", false, Some(4)),
                ("8 spaces", false, Some(8)),
                ("Tabs", true, None),
            ]
            .into_iter()
            .map(|(label, hard_tabs, size)| {
                let label = match &self.language {
                    Some(language) => format!("{label} for {language}"),
                    None => format!("{label} for all languages"),
                };
                entry(label, false, Choice::Indentation { hard_tabs, size })
            })
            .collect(),
            Level::ViewMode => {
                let current = ThemeSettings::get_global(cx).ui_density;
                [
                    ("Compact", UiDensity::Compact, theme::UiDensity::Compact),
                    ("Default", UiDensity::Default, theme::UiDensity::Default),
                    (
                        "Comfortable",
                        UiDensity::Comfortable,
                        theme::UiDensity::Comfortable,
                    ),
                ]
                .into_iter()
                .map(|(label, density, shown)| {
                    entry(label, current == shown, Choice::Density(density))
                })
                .collect()
            }
        }
    }

    fn show(&mut self, level: Level, cx: &App) {
        self.level = level;
        self.entries = self.entries_of(level, cx);
        self.matches = (0..self.entries.len()).collect();
        self.selected_index = self
            .entries
            .iter()
            .position(|entry| entry.is_current)
            .unwrap_or(0);
    }
}

fn set_indentation(
    content: &mut settings::SettingsContent,
    language: Option<&LanguageName>,
    hard_tabs: bool,
    size: Option<u32>,
) {
    let all_languages = &mut content.project.all_languages;
    let target = match language {
        Some(language) => all_languages
            .languages
            .0
            .entry(language.to_string())
            .or_default(),
        None => &mut all_languages.defaults,
    };
    target.hard_tabs = Some(hard_tabs);
    if let Some(size) = size.and_then(std::num::NonZeroU32::new) {
        target.tab_size = Some(size);
    }
}

/// Switches between light and dark and keeps the theme that is shown as the one of its side.
fn set_appearance(
    content: &mut settings::SettingsContent,
    effective: ThemeSelection,
    shown: Appearance,
    mode: ThemeAppearanceMode,
) {
    let selection = match effective {
        ThemeSelection::Dynamic { light, dark, .. } => {
            settings::ThemeSelection::Dynamic { mode, light, dark }
        }
        ThemeSelection::Static(name) => {
            let other = |appearance| {
                settings::ThemeName(theme_settings::feather_default_theme(appearance).into())
            };
            let (light, dark) = match shown {
                Appearance::Light => (name, other(Appearance::Dark)),
                Appearance::Dark => (other(Appearance::Light), name),
            };
            settings::ThemeSelection::Dynamic { mode, light, dark }
        }
    };
    content.theme.theme = Some(selection);
}

fn apply(choice: Choice, language: Option<LanguageName>, cx: &mut App) {
    let fs = <dyn Fs>::global(cx);
    match choice {
        Choice::Open(_) => {}
        Choice::Scheme(name) => crate::feather_color_scheme::select_scheme(name, cx),
        Choice::Appearance(mode) => {
            let effective = ThemeSettings::get_global(cx).theme.clone();
            let shown = cx.theme().appearance;
            SettingsStore::global(cx).update_settings_file(fs, move |content, _| {
                set_appearance(content, effective, shown, mode);
            });
        }
        Choice::Keymap(keymap) => keymap_editor::use_keymap(fs, keymap, cx).detach_and_log_err(cx),
        Choice::Indentation { hard_tabs, size } => {
            SettingsStore::global(cx).update_settings_file(fs, move |content, _| {
                set_indentation(content, language.as_ref(), hard_tabs, size);
            });
        }
        Choice::Density(density) => {
            SettingsStore::global(cx).update_settings_file(fs, move |content, _| {
                content.theme.ui_density = Some(density);
            });
        }
    }
}

fn open(
    workspace: &mut Workspace,
    _: &QuickSwitchScheme,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let language = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx))
        .and_then(|editor| {
            let editor = editor.read(cx);
            let position = editor.selections.newest_anchor().head();
            editor
                .buffer()
                .read(cx)
                .snapshot(cx)
                .language_at(position)
                .map(|language| language.name())
        });
    let fs = AppState::global(cx).fs.clone();
    workspace.toggle_modal(window, cx, move |window, cx| {
        let mut delegate = QuickSwitch {
            level: Level::Top,
            language,
            saved_keymaps: Vec::new(),
            entries: Vec::new(),
            matches: Vec::new(),
            selected_index: 0,
        };
        delegate.show(Level::Top, cx);
        let names = keymap_editor::saved_keymap_names(fs, cx);
        cx.spawn_in(window, async move |picker, cx| {
            let names = names.await.log_err().unwrap_or_default();
            picker
                .update_in(cx, |picker: &mut Picker<QuickSwitch>, window, cx| {
                    picker.delegate.saved_keymaps = names;
                    if picker.delegate.level == Level::Keymap {
                        picker.delegate.show(Level::Keymap, cx);
                        picker.refresh(window, cx);
                    }
                })
                .log_err();
        })
        .detach();
        Picker::uniform_list(delegate, window, cx)
            .initial_width(rems(24.))
            .show_scrollbar(true)
    });
}

impl PickerDelegate for QuickSwitch {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "feather quick switch scheme"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Switch".into()
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.to_lowercase();
        self.matches = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.label.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect();
        // The current value stays selected while nothing is typed.
        if !query.is_empty() || self.selected_index >= self.matches.len() {
            self.selected_index = 0;
        }
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(choice) = self
            .matches
            .get(self.selected_index)
            .and_then(|&index| self.entries.get(index))
            .map(|entry| entry.choice.clone())
        else {
            return;
        };
        if let Choice::Open(level) = choice {
            self.show(level, cx);
            cx.defer_in(window, |picker, window, cx| {
                picker.set_query("", window, cx);
                picker.refresh(window, cx);
            });
            return;
        }
        let language = self.language.clone();
        cx.emit(DismissEvent);
        // After the popup has given the focus back.
        window.defer(cx, move |_, cx| apply(choice, language, cx));
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let entry = self.entries.get(*self.matches.get(index)?)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .aria_label(entry.label.clone())
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_between()
                        .child(Label::new(entry.label.clone()).single_line())
                        .when(entry.is_current, |this| {
                            this.child(Icon::new(IconName::Check).color(Color::Accent))
                        })
                        .when(matches!(entry.choice, Choice::Open(_)), |this| {
                            this.child(Icon::new(IconName::ChevronRight).color(Color::Muted))
                        }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indentation_goes_to_the_language_or_to_all() {
        let mut content = settings::SettingsContent::default();
        let rust = LanguageName::new("Rust");

        set_indentation(&mut content, Some(&rust), false, Some(2));
        set_indentation(&mut content, None, true, None);

        let languages = &content.project.all_languages;
        let settings_of_rust = languages.languages.0.get("Rust").expect("an entry");
        assert_eq!(settings_of_rust.hard_tabs, Some(false));
        assert_eq!(settings_of_rust.tab_size.map(|size| size.get()), Some(2));
        assert_eq!(languages.defaults.hard_tabs, Some(true));
        assert_eq!(languages.defaults.tab_size, None);
    }

    #[test]
    fn a_single_theme_stays_the_one_of_its_side() {
        let mut content = settings::SettingsContent::default();

        set_appearance(
            &mut content,
            ThemeSelection::Static(settings::ThemeName("Night".into())),
            Appearance::Dark,
            ThemeAppearanceMode::Light,
        );

        assert_eq!(
            content.theme.theme,
            Some(settings::ThemeSelection::Dynamic {
                mode: ThemeAppearanceMode::Light,
                light: settings::ThemeName("Material Lighter Contrast".into()),
                dark: settings::ThemeName("Night".into()),
            })
        );
    }
}
