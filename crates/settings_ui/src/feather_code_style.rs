//! Feather: Editor > Code Style, with a page per language for what the formatters and
//! `.editorconfig` know. Where `.editorconfig` wins, the setting says so.

use std::sync::LazyLock;

use gpui::{AnyElement, ReadGlobal as _, ScrollHandle};
use settings::SettingsStore;
use ui::prelude::*;
use util::rel_path::RelPath;
use workspace::AppState;

use crate::{
    PROJECT, SettingsPage, SettingsPageItem, SettingsWindow, SubPageLink, SubPageType, USER,
    page_data,
};

const PAGE_TITLE: &str = "Code Style";

const ALL_LANGUAGES: &str = "All Languages";

pub(crate) const SECTIONS: &[&str] = &["Indentation", "Wrapping", "Formatting", "Whitespace"];

/// The settings of the items, and the keys of `.editorconfig` that win over them.
const EDITORCONFIG_KEYS: &[(&str, &str)] = &[
    ("languages.$(language).hard_tabs", "indent_style"),
    ("languages.$(language).tab_size", "indent_size"),
    (
        "languages.$(language).preferred_line_length",
        "max_line_length",
    ),
    (
        "languages.$(language).remove_trailing_whitespace_on_save",
        "trim_trailing_whitespace",
    ),
    (
        "languages.$(language).ensure_final_newline_on_save",
        "insert_final_newline",
    ),
    ("languages.$(language).line_ending", "end_of_line"),
];

pub(crate) fn items() -> Vec<SettingsPageItem> {
    let mut wanted = false;
    page_data::language_settings_data()
        .into_vec()
        .into_iter()
        .filter(|item| {
            if let SettingsPageItem::SectionHeader(header) = item {
                wanted = SECTIONS.contains(header);
            }
            wanted
        })
        .collect()
}

pub(crate) fn paths() -> Vec<&'static str> {
    items()
        .iter()
        .filter_map(|item| match item {
            SettingsPageItem::SettingItem(setting) => setting.field.json_path(),
            SettingsPageItem::DynamicItem(dynamic) => dynamic.discriminant.field.json_path(),
            _ => None,
        })
        .collect()
}

/// Whether this button leads to the settings that all languages share.
pub(crate) fn is_all_languages_button(page_title: &str, link_title: &str) -> bool {
    page_title == PAGE_TITLE && link_title == ALL_LANGUAGES
}

/// Whether this button leads to the settings of one language.
pub(crate) fn is_language_button(page_title: &str, link_title: &str) -> bool {
    page_title == PAGE_TITLE && link_title != ALL_LANGUAGES
}

/// The names of the options of a language, which a search for the language can name too.
pub(crate) fn option_names() -> &'static [&'static str] {
    static NAMES: LazyLock<Vec<&str>> = LazyLock::new(|| {
        items()
            .iter()
            .filter_map(|item| match item {
                SettingsPageItem::SettingItem(setting) => Some(setting.title),
                SettingsPageItem::DynamicItem(dynamic) => Some(dynamic.discriminant.title),
                _ => None,
            })
            .collect()
    });
    &NAMES
}

fn link(title: SharedString, r#type: SubPageType) -> SettingsPageItem {
    SettingsPageItem::SubPageLink(SubPageLink {
        title,
        r#type,
        description: None,
        // Words here would mark the button of every language.
        search_aliases: &[],
        // Links into the settings of a language lead to its full page under Languages.
        json_path: None,
        in_json: true,
        files: USER | PROJECT,
        render: render_language,
    })
}

pub(crate) fn page(languages: Vec<SharedString>) -> SettingsPage {
    let items = [
        SettingsPageItem::SectionHeader(PAGE_TITLE),
        link(ALL_LANGUAGES.into(), SubPageType::default()),
    ]
    .into_iter()
    .chain(
        languages
            .into_iter()
            .map(|language| link(language, SubPageType::Language)),
    )
    .collect();
    SettingsPage {
        title: PAGE_TITLE,
        items,
    }
}

fn render_language(
    settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let items = items();
    settings_window
        .render_sub_page_items(items.iter().enumerate(), scroll_handle, window, cx)
        .into_any_element()
}

impl SettingsWindow {
    /// What `.editorconfig` of an open folder makes of the setting at `json_path`, on a page of
    /// Code Style. `None` when the settings decide.
    pub(crate) fn editorconfig_note(&self, json_path: Option<&str>, cx: &App) -> Option<String> {
        let json_path = json_path?;
        let (_, key) = EDITORCONFIG_KEYS
            .iter()
            .find(|(path, _)| *path == json_path)?;
        if self.navbar_entries.is_empty() || self.current_page().title != PAGE_TITLE {
            return None;
        }
        let sub_page = self.sub_page_stack.last()?;
        let file_name = if sub_page.link.r#type == SubPageType::Language {
            let language = AppState::global(cx)
                .languages
                .available_language_for_name(&sub_page.link.title)?;
            format!("file.{}", language.matcher().path_suffixes.first()?)
        } else {
            "file".to_string()
        };
        let path = RelPath::from_unix_str(&file_name).ok()?;
        let project = self.active_project(cx)?;
        let store = SettingsStore::global(cx);
        let editorconfigs = store.editorconfig_store.read(cx);
        project.read(cx).visible_worktrees(cx).find_map(|worktree| {
            let worktree = worktree.read(cx);
            let properties = editorconfigs.properties(worktree.id(), path)?;
            let value = properties.get_raw_for_key(key).into_option()?;
            // `off` leaves the right margin to the settings.
            (value != "off").then(|| {
                format!(
                    "{value} from .editorconfig in {}",
                    worktree.root_name().as_unix_str()
                )
            })
        })
    }
}
