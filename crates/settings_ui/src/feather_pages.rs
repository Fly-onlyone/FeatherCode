//! Feather: the pages in the order of JetBrains, the banner above a page with Back, Forward and
//! Reset, the marks of a search, the pages that draw their own content and the writes to files
//! other than the settings, which Cancel takes back as well.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use fs::Fs;
use gpui::{AnyElement, AsyncApp, ReadGlobal as _, Task};
use project::{
    ProjectPath,
    feather_file::{self, FeatherComponent, FeatherFile},
};
use serde_json::Value;
use settings::{
    ProjectFolder, SettingSwitch, SettingsContent, SettingsDialogContents, SettingsStore,
    SplicingVec,
};
use ui::{IconButtonShape, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    HEADER_CONTAINER_TAB_INDEX, PROJECT, SettingField, SettingItem, SettingsFieldMetadata,
    SettingsPage, SettingsPageItem, SettingsUiFile, SettingsWindow, SubPageLink, USER,
    components::SettingsInputField,
    page_data,
    settings_dialog::{
        self, ProjectWrite, SettingsWrites, after_project_writes, after_user_writes, page_crumbs,
        restore_file,
    },
    update_settings_file,
};

const LANGUAGE_PATH: &str = "languages.$(language).";

const LANGUAGE_DEFAULTS: &str = "Language Defaults";

/// Each page, and the sections it takes from the pages as `page_data` writes them.
const REGROUPED: &[(&str, &[(&str, &str)])] = &[
    (
        "Appearance",
        &[
            ("Appearance", "Theme"),
            ("Appearance", "UI Font"),
            ("Appearance", "Agent Font"),
            ("Appearance", "Markdown Preview Font"),
            ("Appearance", "Mermaid Font"),
            ("Appearance", "Text Rendering"),
            ("Window & Layout", "Layout"),
            ("Window & Layout", "Window"),
            ("Window & Layout", "Status Bar"),
            ("Window & Layout", "Title Bar"),
            ("Window & Layout", "Focus and Maximize"),
            ("Window & Layout", "Split Direction"),
        ],
    ),
    (
        "Tool Windows",
        &[
            ("Panels", "Project"),
            ("Panels", "Terminal"),
            ("Panels", "Run"),
            ("Panels", "Structure"),
            ("Panels", "Database"),
            ("Panels", "HTTP Client"),
            ("Panels", "TODO"),
            ("Panels", "Bookmarks"),
            ("Panels", "Hierarchy"),
            ("Panels", "Git"),
            ("Panels", "Debug"),
            ("Panels", "Collaboration"),
            ("Panels", "Agent"),
        ],
    ),
    (
        "System Settings",
        &[
            ("General", "General Settings"),
            ("Editor", "Auto Save"),
            ("General", "Security"),
            ("General", "Restore at Startup"),
            ("General", "Scoped Settings"),
            ("General", "Privacy"),
            ("General", "Auto Update"),
            ("Network", "Network"),
            ("Keymap", "Keybindings"),
        ],
    ),
    ("Keymap", &[("Keymap", "Base Keymap")]),
    (
        "General",
        &[
            ("Editor", "Scrolling"),
            ("Editor", "Multi-File Views"),
            ("Editor", "Signature Help"),
            ("Editor", "Hover Popover"),
            ("Editor", "Drag And Drop Selection"),
            ("Editor", "Which-key Menu"),
            ("Keymap", "Modal Editing"),
            ("Editor", "Vim"),
            ("Search & Files", "Search"),
            ("Search & Files", "Command Palette"),
            ("Search & Files", "File Finder"),
            // What Code Style has no page for.
            (LANGUAGE_DEFAULTS, "Indent Guides"),
            (LANGUAGE_DEFAULTS, "Autoclose"),
            (LANGUAGE_DEFAULTS, "Completions"),
            (LANGUAGE_DEFAULTS, "Tasks"),
            (LANGUAGE_DEFAULTS, "Miscellaneous"),
        ],
    ),
    (
        "Editor Appearance",
        &[
            ("Appearance", "Cursor"),
            ("Appearance", "Highlighting"),
            ("Appearance", "Guides"),
            ("Editor", "Gutter"),
            ("Editor", "Scrollbar"),
            ("Editor", "Minimap"),
            ("Editor", "Toolbar"),
        ],
    ),
    (
        "Editor Tabs",
        &[
            ("Window & Layout", "Tab Bar"),
            ("Window & Layout", "Tab Settings"),
            ("Window & Layout", "Preview Tabs"),
        ],
    ),
    ("Font", &[("Appearance", "Editor Font")]),
    (
        "Inspections",
        &[
            ("Languages & Tools", "Diagnostics"),
            ("Languages & Tools", "Inline Diagnostics"),
            ("Languages & Tools", "LSP Pull Diagnostics"),
        ],
    ),
    (
        "File Types",
        &[
            ("Languages & Tools", "File Types"),
            ("Search & Files", "File Scan"),
        ],
    ),
    (
        "Inlay Hints",
        &[
            (LANGUAGE_DEFAULTS, "Inlay Hints"),
            // Where JetBrains IDEs have it.
            ("Editor", "Code Vision"),
        ],
    ),
    (
        "Version Control",
        &[
            ("Version Control", "Git Integration"),
            ("Version Control", "Confirmation"),
            ("Version Control", "Push"),
            ("Version Control", "Git Gutter"),
            ("Version Control", "Inline Git Blame"),
            ("Version Control", "Git Blame View"),
            ("Version Control", "Branch Picker"),
            ("Version Control", "Stash Picker"),
            ("Version Control", "Git Graph"),
            ("Version Control", "Git Hunks"),
            ("Version Control", "Git Commit View"),
            ("Version Control", "Local History"),
        ],
    ),
    ("Debugger", &[("Debugger", "General")]),
    (
        "Languages & Tools",
        &[
            ("Languages & Tools", "LSP"),
            ("Languages & Tools", "LSP Completions"),
            ("Languages & Tools", "Debuggers"),
            ("Languages & Tools", "Prettier"),
            ("Languages & Tools", "LSP Highlights"),
            ("Languages & Tools", "Languages"),
        ],
    ),
];

/// The pages that stay as they are written.
const KEPT: &[&str] = &["Terminal", "AI", "Developer", "Backup and Sync"];

/// What Search Everywhere lists of the dialog: its pages under their titles, and every setting of
/// the user that is a switch.
pub(crate) fn catalog(cx: &App) -> SettingsDialogContents {
    let pages = settings_dialog::arrange_pages(regroup(page_data::settings_data(cx)));
    let mut switches = Vec::new();
    for page in &pages {
        let mut section = page.title;
        // The settings of all languages stand behind a button of Code Style.
        let behind = if page.title == "Code Style" {
            crate::feather_code_style::items()
        } else {
            Vec::new()
        };
        for item in page.items.iter().chain(&behind) {
            let setting = match item {
                SettingsPageItem::SectionHeader(header) => {
                    section = *header;
                    continue;
                }
                SettingsPageItem::SettingItem(setting) => setting,
                _ => continue,
            };
            if !setting.files.contains(USER) {
                continue;
            }
            if let Some(field) = setting.field.as_any().downcast_ref::<SettingField<bool>>() {
                switches.push(SettingSwitch {
                    title: setting.title,
                    page: page.title,
                    section,
                    pick: field.pick,
                    write: field.write,
                });
            }
        }
    }
    SettingsDialogContents {
        pages: pages.iter().map(|page| page.title).collect(),
        switches,
    }
}

type Sections = Vec<((&'static str, &'static str), Vec<SettingsPageItem>)>;

fn sections_of(pages: Vec<SettingsPage>) -> (Sections, Vec<SettingsPage>) {
    let mut sections: Sections = Vec::new();
    let mut kept = Vec::new();
    for page in pages {
        if KEPT.contains(&page.title) {
            kept.push(page);
            continue;
        }
        let title = page.title;
        for item in page.items {
            if let SettingsPageItem::SectionHeader(header) = item {
                sections.push(((title, header), vec![item]));
            } else if let Some((_, items)) = sections.last_mut() {
                items.push(item);
            }
        }
    }
    (sections, kept)
}

pub(crate) fn regroup(mut pages: Vec<SettingsPage>) -> Vec<SettingsPage> {
    // The pages that are replaced by ones which draw their own content.
    pages.retain(|page| page.title != "File Templates");
    pages.push(SettingsPage {
        title: LANGUAGE_DEFAULTS,
        items: page_data::language_settings_data(),
    });
    let (mut sections, mut regrouped) = sections_of(pages);
    let languages = sections
        .iter()
        .find(|(key, _)| *key == ("Languages & Tools", "Languages"))
        .map(|(_, items)| {
            items
                .iter()
                .filter_map(|item| match item {
                    SettingsPageItem::SubPageLink(link) => Some(link.title.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    for (title, wanted) in REGROUPED {
        let mut items = Vec::new();
        for source in *wanted {
            let Some(position) = sections.iter().position(|(key, _)| key == source) else {
                continue;
            };
            let (_, section) = sections.remove(position);
            items.extend(section);
        }
        adjust(title, &mut items);
        regrouped.push(SettingsPage {
            title,
            items: items.into_boxed_slice(),
        });
    }

    // A section that upstream adds later stays reachable, on the page it came from if that is
    // still there, else under General. The rest of the language defaults is edited under Code
    // Style.
    for ((source, _), items) in sections {
        if source == LANGUAGE_DEFAULTS {
            continue;
        }
        log::warn!("the settings section of {source} has no place in the tree");
        let position = regrouped
            .iter()
            .position(|page| page.title == source)
            .or_else(|| regrouped.iter().position(|page| page.title == "General"));
        if let Some(page) = position.and_then(|position| regrouped.get_mut(position)) {
            let mut all = std::mem::take(&mut page.items).into_vec();
            all.extend(items);
            page.items = all.into_boxed_slice();
        }
    }

    regrouped.push(crate::feather_color_scheme::page());
    regrouped.push(crate::feather_code_style::page(languages));
    regrouped.push(file_templates_page());
    regrouped.push(crate::feather_live_templates::page());
    regrouped
}

fn adjust(title: &str, items: &mut Vec<SettingsPageItem>) {
    match title {
        "System Settings" => {
            // The keymap is edited on its own page now.
            items.retain(|item| {
                !matches!(item, SettingsPageItem::ActionLink(link) if link.title.as_ref() == "Edit Keybindings")
            });
            for item in items.iter_mut() {
                if matches!(item, SettingsPageItem::SectionHeader("Keybindings")) {
                    *item = SettingsPageItem::SectionHeader("Import");
                }
            }
        }
        "Font" => {
            let position = items
                .iter()
                .position(|item| {
                    matches!(
                        item,
                        SettingsPageItem::SettingItem(setting)
                            if setting.field.json_path() == Some("buffer_font_features")
                    )
                })
                .unwrap_or(items.len());
            items.insert(position, ligatures_item());
        }
        _ => {}
    }
}

fn ligatures_item() -> SettingsPageItem {
    SettingsPageItem::SettingItem(SettingItem {
        title: "Enable Ligatures",
        description: "Draw characters such as -> and != as one sign where the font can.",
        field: Box::new(SettingField {
            organization_override: None,
            json_path: Some("buffer_font_features.calt"),
            pick: ligatures,
            write: |content: &mut SettingsContent, value, _| set_ligatures(content, value),
        }),
        metadata: None,
        files: USER,
    })
}

fn ligatures(content: &SettingsContent) -> Option<&bool> {
    content
        .theme
        .buffer_font_features
        .as_ref()
        .map(|features| match features.0.get("calt") {
            Some(0) => &false,
            _ => &true,
        })
}

pub(crate) fn set_ligatures(content: &mut SettingsContent, enabled: Option<bool>) {
    let features = &mut content.theme.buffer_font_features;
    if enabled == Some(false) {
        features
            .get_or_insert_default()
            .0
            .insert("calt".to_string(), 0);
    } else if let Some(features) = features {
        features.0.shift_remove("calt");
    }
    // Resetting leaves no empty object behind.
    if enabled.is_none()
        && features
            .as_ref()
            .is_some_and(|features| features.0.is_empty())
    {
        *features = None;
    }
}

fn file_templates_page() -> SettingsPage {
    SettingsPage {
        title: "File and Code Templates",
        items: Box::new([
            SettingsPageItem::SectionHeader("File and Code Templates"),
            SettingsPageItem::SubPageLink(SubPageLink {
                title: "File and Code Templates".into(),
                r#type: Default::default(),
                description: Some(
                    "Edit the templates that New offers, for you or for a project.".into(),
                ),
                search_aliases: &["new file", "snippet", "velocity"],
                json_path: None,
                in_json: false,
                files: USER | PROJECT,
                render: crate::pages::render_file_templates_page,
            }),
        ]),
    }
}

type ViewRender = fn(&SettingsWindow, &mut Window, &mut Context<SettingsWindow>) -> AnyElement;

/// What a page draws besides its settings.
#[derive(Clone, Copy)]
pub(crate) struct PageView {
    render: ViewRender,
    /// Whether the settings of the page stand above the view. They are searched either way.
    shows_items: bool,
    /// Whether the view takes the rest of the page and scrolls by itself.
    fills: bool,
}

pub(crate) fn page_view(page_title: &str) -> Option<PageView> {
    let view = |render: ViewRender, shows_items, fills| {
        Some(PageView {
            render,
            shows_items,
            fills,
        })
    };
    match page_title {
        "Keymap" => view(crate::feather_keymap::render, false, true),
        "Font" => view(
            crate::feather_color_scheme::render_font_preview,
            true,
            false,
        ),
        "Color Scheme" => view(crate::feather_color_scheme::render, false, false),
        "Inspections" => view(crate::feather_inspections::render, true, false),
        "File and Code Templates" => view(render_file_templates, false, true),
        "Live Templates" => view(crate::feather_live_templates::render, true, false),
        _ => None,
    }
}

fn render_file_templates(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    crate::pages::render_file_templates_page(
        settings_window,
        &settings_window.dialog.view_scroll,
        window,
        cx,
    )
}

/// The patterns of a list, written one after the other with a semicolon between them.
fn patterns_of(text: &str) -> SplicingVec {
    SplicingVec(
        text.split(';')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(String::from)
            .collect(),
    )
}

/// A list of file patterns as one field. A comma can be a part of a pattern, a semicolon cannot.
pub(crate) fn render_pattern_list(
    field: SettingField<SplicingVec>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: &'static str,
    description: &'static str,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (_, patterns) =
        SettingsStore::global(cx).get_value_from_file(file.to_settings(), field.pick);
    let text = patterns
        .map(|patterns| patterns.0.join("; "))
        .filter(|text| !text.is_empty());
    SettingsInputField::new(field.json_path.unwrap_or("settings-pattern-list"))
        .tab_index(0)
        .aria_label(title)
        .aria_description(description)
        .with_placeholder("**/vendor/**; **/*.lock")
        .when_some(text, |editor, text| editor.with_initial_text(text))
        .display_confirm_button()
        .display_clear_button()
        .on_confirm(move |new_text, window, cx| {
            let patterns = new_text.map(|text| patterns_of(&text));
            update_settings_file(
                file.clone(),
                field.json_path,
                window,
                cx,
                move |settings, app| (field.write)(settings, patterns, app),
            )
            .log_err();
        })
        .into_any_element()
}

/// Whether a search marks this item, shows it dimmed, or there is no search.
pub(crate) fn mark_search_result(
    matched: Option<bool>,
    is_header: bool,
    is_current: bool,
    element: AnyElement,
    cx: &App,
) -> AnyElement {
    match matched {
        None => element,
        // The hit that was gone to stands out from the others.
        Some(true) if is_current => div()
            .w_full()
            .border_l_2()
            .border_color(cx.theme().colors().border_focused)
            .bg(cx
                .theme()
                .colors()
                .search_active_match_background
                .opacity(0.5))
            .child(element)
            .into_any_element(),
        Some(true) => div()
            .w_full()
            .when(!is_header, |this| {
                this.bg(cx.theme().colors().search_match_background.opacity(0.35))
            })
            .child(element)
            .into_any_element(),
        Some(false) => div()
            .w_full()
            .opacity(0.4)
            .child(element)
            .into_any_element(),
    }
}

impl SettingsWindow {
    /// Takes the matches of a search out of the filter, which then only says what belongs to the
    /// current file.
    pub(crate) fn keep_search_matches(&mut self) {
        self.dialog.matches = self.filter_table.clone();
        for page in &mut self.filter_table {
            page.fill(true);
        }
        self.filter_matches_to_file();
    }

    /// The items that count for the tree: during a search those that match.
    pub(crate) fn hit_table(&self) -> &[Vec<bool>] {
        if self.has_query && !self.dialog.matches.is_empty() {
            &self.dialog.matches
        } else {
            &self.filter_table
        }
    }

    pub(crate) fn search_match(&self, page_index: usize, item_index: usize) -> Option<bool> {
        if !self.has_query {
            return None;
        }
        self.hit_table()
            .get(page_index)
            .and_then(|page| page.get(item_index))
            .copied()
    }

    pub(crate) fn has_no_search_results(&self) -> bool {
        self.has_query
            && self
                .hit_table()
                .iter()
                .all(|page| page.iter().all(|matched| !matched))
    }

    pub(crate) fn current_page_view(&self) -> Option<PageView> {
        if self.navbar_entries.is_empty() {
            return None;
        }
        page_view(self.current_page().title)
    }

    pub(crate) fn render_view_page(
        &mut self,
        view: PageView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.has_no_search_results() {
            return self.render_no_results(cx).into_any_element();
        }
        let page_index = self.current_page_index();
        let mut items = Vec::new();
        if view.shows_items {
            let shown: Vec<usize> = self.visible_page_items().map(|(index, _)| index).collect();
            for item_index in shown {
                let item = &self.pages[page_index].items[item_index];
                let is_header = matches!(item, SettingsPageItem::SectionHeader(_));
                let element = item.render(self, item_index, false, false, window, cx);
                let element = mark_search_result(
                    self.search_match(page_index, item_index),
                    is_header,
                    self.dialog.current_hit == Some((page_index, item_index, None)),
                    element,
                    cx,
                );
                let focus_handle = gpui::Focusable::focus_handle(
                    &self.content_handles[page_index][item_index],
                    cx,
                );
                items.push(
                    v_flex()
                        .id(("settings-page-item", item_index))
                        .track_focus(&focus_handle)
                        .w_full()
                        .min_w_0()
                        .child(element),
                );
            }
        }
        let title = crate::settings_dialog::page_label(self.current_page().title);
        let content = (view.render)(self, window, cx);
        let heading = div()
            .px_8()
            .child(Label::new(title).size(LabelSize::Large).mt_2().mb_3());

        if view.fills {
            v_flex()
                .id("settings-ui-view-page")
                .size_full()
                .child(heading)
                .children(items)
                .child(div().flex_1().min_h_0().px_8().pb_4().child(content))
                .into_any_element()
        } else {
            v_flex()
                .id("settings-ui-view-page")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.dialog.view_scroll)
                .child(heading)
                .children(items)
                .child(div().w_full().px_8().pt_4().pb_10().child(content))
                .into_any_element()
        }
    }

    fn visit_current_page(&mut self) {
        if self.has_query || self.navbar_entries.is_empty() {
            return;
        }
        let page_index = self.current_page_index();
        let dialog = &mut self.dialog;
        if dialog.history.get(dialog.history_position) == Some(&page_index) {
            return;
        }
        dialog.history.truncate(dialog.history_position + 1);
        dialog.history.push(page_index);
        dialog.history_position = dialog.history.len() - 1;
    }

    fn show_history_entry(&mut self, position: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&page_index) = self.dialog.history.get(position) else {
            return;
        };
        let Some(entry_index) = self
            .navbar_entries
            .iter()
            .position(|entry| entry.is_root && entry.page_index == page_index)
        else {
            return;
        };
        self.dialog.history_position = position;
        if self.has_query {
            self.clear_search(window, cx);
            self.update_matches(cx);
        }
        self.open_and_scroll_to_navbar_entry(entry_index, None, false, window, cx);
    }

    pub(crate) fn navigate_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sub_page_stack.is_empty() {
            self.pop_sub_page(window, cx);
        } else if let Some(position) = self.dialog.history_position.checked_sub(1) {
            self.show_history_entry(position, window, cx);
        }
    }

    pub(crate) fn navigate_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_history_entry(self.dialog.history_position + 1, window, cx);
    }

    /// The names that lead to what is shown.
    fn banner_crumbs(&self) -> Vec<String> {
        let mut crumbs: Vec<String> = page_crumbs(self.current_page().title)
            .into_iter()
            .map(str::to_string)
            .collect();
        // A sub-page stands under the header of its section, unless that only repeats the
        // name that is before it.
        let mut sub_pages = Vec::new();
        for sub_page in &self.sub_page_stack {
            let header = sub_page.section_header.to_string();
            let before = sub_pages.last().or(crumbs.last());
            if header != "Settings"
                && before != Some(&header)
                && header != sub_page.link.title.as_ref()
            {
                sub_pages.push(header);
            }
            sub_pages.push(sub_page.link.title.to_string());
        }
        crumbs.extend(sub_pages);
        crumbs
    }

    /// The breadcrumb, the arrows, the mark of a project page and Reset.
    pub(crate) fn render_banner(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.navbar_entries.is_empty() {
            return gpui::Empty.into_any_element();
        }
        self.visit_current_page();

        let crumbs = self.banner_crumbs();
        let can_go_back = !self.sub_page_stack.is_empty() || self.dialog.history_position > 0;
        let can_go_forward = self.dialog.history_position + 1 < self.dialog.history.len();
        let project = match &self.current_file {
            SettingsUiFile::Project(_) => self.display_name(&self.current_file),
            _ => None,
        };
        let changed = self.is_page_changed(cx);

        h_flex()
            // Tab reaches it where the other controls above a page are.
            .tab_group()
            .tab_index(HEADER_CONTAINER_TAB_INDEX)
            .w_full()
            .min_w_0()
            .gap_2()
            .justify_between()
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(
                        IconButton::new("settings-back", IconName::ArrowLeft)
                            .icon_size(IconSize::Small)
                            .shape(IconButtonShape::Square)
                            .tab_index(0_isize)
                            .aria_label("Back")
                            .tooltip(Tooltip::text("Back"))
                            .disabled(!can_go_back)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.navigate_back(window, cx)),
                            ),
                    )
                    .child(
                        IconButton::new("settings-forward", IconName::ArrowRight)
                            .icon_size(IconSize::Small)
                            .shape(IconButtonShape::Square)
                            .tab_index(0_isize)
                            .aria_label("Forward")
                            .tooltip(Tooltip::text("Forward"))
                            .disabled(!can_go_forward)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.navigate_forward(window, cx)
                                }),
                            ),
                    )
                    .child(Label::new(crumbs.join(" \u{203a} ")).truncate()),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .when_some(project, |this, project| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(format!("For project {project}"))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                        )
                    })
                    .when(changed, |this| {
                        this.child(
                            Button::new("settings-reset-page", "Reset")
                                .style(ButtonStyle::OutlinedGhost)
                                .tab_index(0_isize)
                                .disabled(self.dialog.is_restoring())
                                .tooltip(Tooltip::text(
                                    "Take back the changes on this page that are not applied",
                                ))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.reset_page(window, cx)),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The settings that the current page edits, as their paths in a settings file.
    fn page_paths(&self) -> Vec<&'static str> {
        Self::paths_of(self.current_page())
    }

    fn paths_of(page: &SettingsPage) -> Vec<&'static str> {
        let mut paths: Vec<&'static str> = extra_paths(page.title).to_vec();
        if page.title == "Code Style" {
            paths.extend(crate::feather_code_style::paths());
        }
        for item in &page.items {
            match item {
                SettingsPageItem::SettingItem(setting) => paths.extend(setting.field.json_path()),
                SettingsPageItem::DynamicItem(dynamic) => {
                    paths.extend(dynamic.discriminant.field.json_path());
                    paths.extend(
                        dynamic
                            .fields
                            .iter()
                            .flatten()
                            .filter_map(|setting| setting.field.json_path()),
                    );
                }
                SettingsPageItem::SubPageLink(link) => paths.extend(link.json_path),
                SettingsPageItem::SectionHeader(_) | SettingsPageItem::ActionLink(_) => {}
            }
        }
        paths
    }

    /// The file that holds the settings of the project that is shown.
    fn current_settings_path(&self, cx: &App) -> Option<ProjectPath> {
        let SettingsUiFile::Project((worktree_id, rel_path)) = &self.current_file else {
            return None;
        };
        let path = match ProjectFolder::get(cx) {
            ProjectFolder::Idea => feather_file::path(),
            ProjectFolder::Zed => rel_path
                .join(paths::local_settings_file_relative_path())
                .into(),
        };
        Some(ProjectPath {
            worktree_id: *worktree_id,
            path,
        })
    }

    /// The settings of the shown file that differ from what the dialog opened with, or from
    /// what the last Apply left.
    fn changed_settings(&self, cx: &App) -> Vec<Vec<String>> {
        let writes = &self.dialog.writes;
        let is_user = self.current_file == SettingsUiFile::User;
        let written = if is_user {
            writes.user()
        } else {
            self.current_settings_path(cx)
                .and_then(|path| writes.project(&path))
                .map(|project| project.file)
        };
        let Some(written) = written.filter(|written| written.is_changed()) else {
            return Vec::new();
        };
        let Some(current) = written.written.as_deref() else {
            return Vec::new();
        };
        let in_component = !is_user && ProjectFolder::get(cx) == ProjectFolder::Idea;
        let settings_of = |text: &str| -> Result<Value> {
            if in_component {
                let json = feather_file::component_json(text, FeatherComponent::Settings)?;
                parse_settings(&json.unwrap_or_default())
            } else {
                parse_settings(text)
            }
        };
        let mut changed = Vec::new();
        // A text that cannot be read has no settings to tell apart, so nothing is offered.
        if let (Ok(before), Ok(after)) = (
            settings_of(written.original.as_deref().unwrap_or_default()),
            settings_of(current),
        ) {
            changed_keys(&before, &after, &mut Vec::new(), &mut changed);
        }
        changed
    }

    /// Which pages have changes that Reset or Cancel would take back.
    pub(crate) fn changed_pages(&self, cx: &App) -> Vec<bool> {
        let settings = self.changed_settings(cx);
        let files = self.dialog.writes.changed_files();
        self.pages
            .iter()
            .map(|page| {
                let paths = Self::paths_of(page);
                files
                    .iter()
                    .any(|(path, _)| page_owns_file(page.title, path))
                    || settings.iter().any(|key| owns(&paths, key))
            })
            .collect()
    }

    pub(crate) fn is_page_changed(&self, cx: &App) -> bool {
        self.changed_pages(cx)
            .get(self.current_page_index())
            .copied()
            .unwrap_or(false)
    }

    /// Gives back what the settings of the current page held when the dialog opened, or at the
    /// last Apply. The other pages keep their changes.
    pub(crate) fn reset_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_restoring() {
            return;
        }
        let title = self.current_page().title;
        let paths = self.page_paths();
        let writes = self.dialog.writes.clone();

        let files = after_user_writes(cx, {
            let writes = writes.clone();
            move |cx| Box::pin(reset_files(writes, title, cx))
        });
        let settings = match &self.current_file {
            SettingsUiFile::User => Some(after_user_writes(cx, {
                let paths = paths.clone();
                move |cx| Box::pin(reset_user_settings(writes, paths, cx))
            })),
            _ => self.current_settings_path(cx).map(|project_path| {
                let in_component = ProjectFolder::get(cx) == ProjectFolder::Idea;
                after_project_writes(cx, move |mut cx| {
                    Box::pin(async move {
                        if in_component {
                            reset_project_component(writes, project_path, paths, &mut cx).await
                        } else {
                            reset_project_settings(writes, project_path, paths, &mut cx).await
                        }
                    })
                })
            }),
        };

        cx.spawn_in(window, async move |this, cx| {
            let mut problems = match files.await {
                Ok(problems) => problems,
                Err(error) => vec![format!("Could not reset the files of this page: {error}")],
            };
            if let Some(settings) = settings {
                match settings.await {
                    Ok(Ok(kept)) => problems.extend(kept),
                    Ok(Err(error)) => {
                        problems.push(format!("Could not reset this page: {error:#}"))
                    }
                    Err(error) => problems.push(format!("Could not reset this page: {error}")),
                }
            }
            this.update(cx, |this, cx| {
                this.dialog
                    .set_notice((!problems.is_empty()).then(|| problems.join("\n").into()));
                this.dialog.generation += 1;
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}

fn extra_paths(page_title: &str) -> &'static [&'static str] {
    match page_title {
        "Keymap" => &["base_keymap", "command_aliases"],
        "Color Scheme" => &["theme", "theme_overrides", "experimental.theme_overrides"],
        "Inspections" => &["diagnostics", "diagnostics_max_severity"],
        "Live Templates" => &["live_templates"],
        "Font" => &["buffer_font_features"],
        _ => &[],
    }
}

fn page_owns_file(page_title: &str, path: &Path) -> bool {
    match page_title {
        "Keymap" => {
            path == paths::keymap_file().as_path()
                || path.starts_with(keymap_editor::saved_keymaps_dir())
        }
        "Color Scheme" => path.starts_with(paths::themes_dir()),
        "Live Templates" => path.starts_with(paths::snippets_dir()),
        "File and Code Templates" => {
            path.components().any(|component| {
                component.as_os_str() == feather_templates::store::TEMPLATES_FOLDER
            }) || path
                .file_name()
                .is_some_and(|name| name == feather_templates::store::SETTINGS_FILE)
        }
        _ => false,
    }
}

/// Whether one of `paths`, as the settings items name them, covers the setting at `key`.
fn owns(paths: &[&str], key: &[String]) -> bool {
    fn within(key: &str, path: &str) -> bool {
        key.strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    }
    let joined = key.join(".");
    let without_language = match key {
        [first, _, rest @ ..] if first == "languages" && !rest.is_empty() => Some(rest.join(".")),
        _ => None,
    };
    paths.iter().any(|path| {
        let path = path.trim_end_matches('$');
        match path.strip_prefix(LANGUAGE_PATH) {
            Some(setting) => {
                within(&joined, setting)
                    || without_language
                        .as_deref()
                        .is_some_and(|key| within(key, setting))
            }
            None => within(&joined, path),
        }
    })
}

fn changed_keys(
    before: &Value,
    after: &Value,
    key: &mut Vec<String>,
    changed: &mut Vec<Vec<String>>,
) {
    let empty = serde_json::Map::new();
    let (before_object, after_object) = match (before, after) {
        (Value::Object(before), Value::Object(after)) => (before, after),
        (Value::Null, Value::Object(after)) => (&empty, after),
        (Value::Object(before), Value::Null) => (before, &empty),
        _ => {
            if before != after {
                changed.push(key.clone());
            }
            return;
        }
    };
    let added = after_object
        .keys()
        .filter(|name| !before_object.contains_key(*name));
    for name in before_object.keys().chain(added) {
        key.push(name.clone());
        changed_keys(
            before_object.get(name).unwrap_or(&Value::Null),
            after_object.get(name).unwrap_or(&Value::Null),
            key,
            changed,
        );
        key.pop();
    }
}

fn value_at<'a>(value: &'a Value, key: &[String]) -> Option<&'a Value> {
    key.iter().try_fold(value, |value, name| value.get(name))
}

fn parse_settings(text: &str) -> Result<Value> {
    if text.trim().is_empty() {
        Ok(Value::Object(Default::default()))
    } else {
        settings::parse_json_with_comments(text)
    }
}

/// `current` with each changed setting that `owned` accepts set back to what `original` holds.
/// Everything else, comments included, stays as it is.
pub(crate) fn revert_settings(
    original: Option<&str>,
    current: &str,
    owned: &dyn Fn(&[String]) -> bool,
) -> Result<String> {
    let before = parse_settings(original.unwrap_or_default())?;
    let after = parse_settings(current)?;
    let mut changed = Vec::new();
    changed_keys(&before, &after, &mut Vec::new(), &mut changed);

    let tab_size = settings::infer_json_indent_size(current);
    let mut text = current.to_string();
    for key in changed.iter().filter(|key| owned(key)) {
        let value = value_at(&before, key);
        let (range, replacement) =
            settings::replace_value_in_json_text(&text, key, tab_size, value, None);
        text.replace_range(range, &replacement);
        if value.is_some() {
            continue;
        }
        // Objects that only the removed setting needed go with it.
        let mut parent = key.clone();
        while parent.pop().is_some() && !parent.is_empty() {
            if value_at(&before, &parent).is_some() {
                break;
            }
            let now = parse_settings(&text)?;
            let is_empty = value_at(&now, &parent)
                .and_then(Value::as_object)
                .is_some_and(|object| object.is_empty());
            if !is_empty {
                break;
            }
            let (range, replacement) =
                settings::replace_value_in_json_text(&text, &parent, tab_size, None, None);
            text.replace_range(range, &replacement);
        }
    }
    Ok(text)
}

async fn reset_files(
    writes: SettingsWrites,
    page_title: &'static str,
    cx: AsyncApp,
) -> Vec<String> {
    let fs = cx.update(|cx| <dyn Fs>::global(cx));
    let mut problems = Vec::new();
    for (path, file) in writes.changed_files() {
        if !page_owns_file(page_title, &path) {
            continue;
        }
        match restore_file(&path, &file, &fs).await {
            Ok(None) => writes.forget_file(&path),
            Ok(Some(kept)) => problems.push(kept),
            Err(error) => problems.push(format!("Could not reset {}: {error:#}", path.display())),
        }
    }
    problems
}

/// Returns the reason when the file was left as it is.
async fn reset_user_settings(
    writes: SettingsWrites,
    paths: Vec<&'static str>,
    cx: AsyncApp,
) -> Result<Option<String>> {
    let Some(file) = writes.user() else {
        return Ok(None);
    };
    let fs = cx.update(|cx| <dyn Fs>::global(cx));
    let path = paths::settings_file().as_path();
    if !fs.is_file(path).await {
        return Ok(None);
    }
    let current = fs.load(path).await?;
    if file.edited_elsewhere || Some(current.as_str()) != file.written.as_deref() {
        return Ok(Some(
            "The user settings file changed outside this dialog, so nothing was reset.".to_string(),
        ));
    }
    let new_text = revert_settings(file.original.as_deref(), &current, &|key| owns(&paths, key))?;
    if new_text != current {
        let resolved_path = fs.canonicalize(path).await?;
        fs.atomic_write(resolved_path, new_text.clone()).await?;
        writes.set_user_written(new_text.clone());
        cx.update(|cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.set_user_settings(&new_text, cx).result().log_err();
            })
        });
    }
    Ok(None)
}

async fn reset_project_settings(
    writes: SettingsWrites,
    project_path: ProjectPath,
    paths: Vec<&'static str>,
    cx: &mut AsyncApp,
) -> Result<Option<String>> {
    let Some(written) = writes.project(&project_path) else {
        return Ok(None);
    };
    let project = written
        .project
        .upgrade()
        .context("the project was closed")?;
    let buffer_store = project.read_with(cx, |project, _| project.buffer_store().clone());
    let buffer = buffer_store
        .update(cx, |store, cx| store.open_buffer(project_path.clone(), cx))
        .await?;
    if !buffer.read_with(cx, |buffer, _| buffer.is_dirty()) {
        feather_file::reload_buffer(&project, &buffer, cx).await?;
    }
    let current = buffer.read_with(cx, |buffer, _| buffer.text());
    if written.file.edited_elsewhere || Some(current.as_str()) != written.file.written.as_deref() {
        return Ok(Some(
            "The project settings file changed outside this dialog, so nothing was reset."
                .to_string(),
        ));
    }
    let new_text = revert_settings(written.file.original.as_deref(), &current, &|key| {
        owns(&paths, key)
    })?;
    if new_text == current {
        return Ok(None);
    }
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..buffer.len(), new_text.clone())], None, cx);
    });
    buffer_store
        .update(cx, |store, cx| store.save_buffer(buffer.clone(), cx))
        .await?;
    writes.record_project(ProjectWrite {
        project_path,
        previous_text: Some(&current),
        new_text: &new_text,
        created_directory: false,
        project: written.project,
        worktree: written.worktree,
    });
    Ok(None)
}

/// `reset_project_settings` for the settings that `.idea/feather.xml` holds as a component: the
/// rest of the file stays as it is.
pub(crate) async fn reset_project_component(
    writes: SettingsWrites,
    project_path: ProjectPath,
    paths: Vec<&'static str>,
    cx: &mut AsyncApp,
) -> Result<Option<String>> {
    let Some(written) = writes.project(&project_path) else {
        return Ok(None);
    };
    let project = written
        .project
        .upgrade()
        .context("the project was closed")?;
    let worktree = written
        .worktree
        .upgrade()
        .context("the folder was closed")?;
    let mut file = FeatherFile::open(&project, &worktree, cx).await?;
    let current_text = file.buffer().read_with(cx, |buffer, _| buffer.text());
    if written.file.edited_elsewhere
        || Some(current_text.as_str()) != written.file.written.as_deref()
    {
        return Ok(Some(
            "The project settings file changed outside this dialog, so nothing was reset."
                .to_string(),
        ));
    }
    let original = feather_file::component_json(
        written.file.original.as_deref().unwrap_or_default(),
        FeatherComponent::Settings,
    )?;
    let current = file.json(FeatherComponent::Settings)?.unwrap_or_default();
    let reverted = revert_settings(original.as_deref(), &current, &|key| owns(&paths, key))?;
    if reverted == current {
        return Ok(None);
    }
    file.set_json(FeatherComponent::Settings, &reverted)?;
    if !file.is_changed() {
        return Ok(None);
    }
    let saved = file.save(cx).await?;
    writes.record_project(ProjectWrite {
        project_path,
        previous_text: Some(&current_text),
        new_text: &saved.text,
        created_directory: false,
        project: written.project,
        worktree: written.worktree,
    });
    Ok(None)
}

pub(crate) use keymap_editor::FileChange;

/// Writes a file that a page of the dialog edits, behind the writes of the settings file, and
/// remembers what was there, for Cancel. `change` gets the content, `None` for a missing file,
/// and returns the new one, `None` to remove the file.
pub(crate) fn change_file(
    writes: SettingsWrites,
    path: PathBuf,
    change: FileChange,
    cx: &App,
) -> Task<Result<()>> {
    let done = after_user_writes(cx, move |cx| {
        Box::pin(async move {
            let fs = cx.update(|cx| <dyn Fs>::global(cx));
            apply_change(&writes, &fs, &path, change).await
        })
    });
    cx.spawn(async move |_| {
        done.await
            .context("the change was not made")
            .and_then(|result| result)
    })
}

async fn apply_change(
    writes: &SettingsWrites,
    fs: &std::sync::Arc<dyn Fs>,
    path: &Path,
    change: FileChange,
) -> Result<()> {
    let previous = if fs.is_file(path).await {
        Some(fs.load(path).await?)
    } else {
        None
    };
    let new_text = change(previous.clone())?;
    if new_text == previous {
        return Ok(());
    }
    match &new_text {
        Some(text) => {
            if let Some(parent) = path.parent() {
                fs.create_dir(parent).await?;
            }
            fs.atomic_write(path.to_path_buf(), text.clone()).await?;
        }
        None => {
            fs.remove_file(
                path,
                fs::RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                },
            )
            .await?;
        }
    }
    writes.record_file(path, previous.as_deref(), new_text.as_deref());
    Ok(())
}

/// The content of the files of the template folder, to see what a change of the templates did.
pub(crate) async fn template_files(
    fs: &std::sync::Arc<dyn Fs>,
    folder: &feather_templates::store::TemplateFolder,
) -> HashMap<PathBuf, String> {
    use futures::StreamExt as _;

    let mut paths = vec![folder.settings_path()];
    if let Ok(mut entries) = fs.read_dir(&folder.templates_directory()).await {
        while let Some(entry) = entries.next().await {
            paths.extend(entry.log_err());
        }
    }
    let mut files = HashMap::new();
    for path in paths {
        if fs.is_file(&path).await
            && let Some(text) = fs.load(&path).await.log_err()
        {
            files.insert(path, text);
        }
    }
    files
}

pub(crate) fn record_template_changes(
    writes: &SettingsWrites,
    before: &HashMap<PathBuf, String>,
    after: &HashMap<PathBuf, String>,
) {
    for (path, text) in before {
        writes.record_file(path, Some(text), after.get(path).map(String::as_str));
    }
    for (path, text) in after {
        if !before.contains_key(path) {
            writes.record_file(path, None, Some(text));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use fs::FakeFs;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use workspace::AppState;

    use super::*;
    use crate::{ProjectSettingsUpdateQueue, test::register_settings};

    const INITIAL: &str = "{\n  \"vim_mode\": false\n}\n";

    /// The dialog with its real pages.
    pub(crate) async fn open_dialog(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<SettingsWindow>, &mut VisualTestContext) {
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(paths::config_dir().as_path())
            .await
            .expect("config directory");
        fs.insert_file(paths::settings_file(), INITIAL.as_bytes().to_vec())
            .await;
        cx.update(|cx| {
            register_settings(cx);
            let app_state = AppState::test(cx);
            AppState::set_global(app_state, cx);
            <dyn Fs>::set_global(fs.clone(), cx);
            let queue = ProjectSettingsUpdateQueue::new(cx);
            cx.set_global(queue);
        });
        let (settings_window, cx) = cx.add_window_view(|window, cx| {
            let mut settings_window = SettingsWindow::test(window, cx);
            settings_window.pages.clear();
            settings_window.build_ui(window, cx);
            settings_window.build_search_index();
            settings_window.dialog.observe_user_writes(window, cx);
            window.activate_window();
            settings_window
        });
        cx.run_until_parked();
        (fs, settings_window, cx)
    }

    fn show_page(settings_window: &mut SettingsWindow, title: &str) {
        let page_index = settings_window
            .pages
            .iter()
            .position(|page| page.title == title)
            .expect("the page");
        let entry_index = settings_window
            .navbar_entries
            .iter()
            .position(|entry| entry.is_root && entry.page_index == page_index)
            .expect("its entry");
        settings_window.open_navbar_entry_page(entry_index);
    }

    async fn user_settings(fs: &Arc<FakeFs>) -> Value {
        let text = fs.load(paths::settings_file()).await.expect("settings");
        parse_settings(&text).expect("JSON")
    }

    #[gpui::test]
    async fn reset_keeps_the_changes_of_other_pages(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(cx).await;
        cx.update(|_, cx| {
            SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), |settings, _| {
                settings.vim_mode = Some(true);
                set_ligatures(settings, Some(false));
            });
        });
        cx.run_until_parked();

        settings_window.update_in(cx, |this, window, cx| {
            show_page(this, "Font");
            assert!(this.is_page_changed(cx));
            // The tree marks this page and the one of the other change.
            let marked: Vec<&str> = this
                .changed_pages(cx)
                .into_iter()
                .zip(&this.pages)
                .filter_map(|(changed, page)| changed.then_some(page.title))
                .collect();
            assert!(marked.contains(&"Font"), "{marked:?}");
            assert!(!marked.contains(&"Debugger"), "{marked:?}");
            this.reset_page(window, cx);
        });
        cx.run_until_parked();

        let settings = user_settings(&fs).await;
        assert_eq!(settings.get("vim_mode"), Some(&Value::Bool(true)));
        assert_eq!(settings.get("buffer_font_features"), None);
        settings_window.read_with(cx, |this, cx| {
            assert!(!this.is_page_changed(cx));
            assert!(this.dialog.writes.has_changes());
        });
    }

    #[gpui::test]
    async fn the_path_of_a_sub_page_names_its_section(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        settings_window.update(cx, |this, _| {
            show_page(this, "Font");
            let link = SubPageLink {
                title: "Features".into(),
                r#type: Default::default(),
                description: None,
                search_aliases: &[],
                json_path: None,
                in_json: false,
                files: USER,
                render: |_, _, _, _| gpui::Empty.into_any_element(),
            };
            this.sub_page_stack
                .push(crate::SubPage::new(link, "Editor Font".into()));
            assert_eq!(
                this.banner_crumbs(),
                ["Editor", "Font", "Editor Font", "Features"]
            );
        });
    }

    #[gpui::test]
    async fn cancel_gives_back_the_other_files_too(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(cx).await;
        let changed = paths::snippets_dir().join("rust.json");
        let added = paths::snippets_dir().join("go.json");
        fs.create_dir(paths::snippets_dir())
            .await
            .expect("snippets directory");
        fs.insert_file(&changed, b"old".to_vec()).await;

        settings_window.update(cx, |this, cx| {
            for path in [&changed, &added] {
                change_file(
                    this.dialog.writes.clone(),
                    path.clone(),
                    Box::new(|_| Ok(Some("new".to_string()))),
                    cx,
                )
                .detach_and_log_err(cx);
            }
        });
        cx.run_until_parked();
        assert_eq!(fs.load(&added).await.expect("written"), "new");

        settings_window.update_in(cx, |this, window, cx| this.cancel_dialog(window, cx));
        cx.run_until_parked();

        assert_eq!(fs.load(&changed).await.expect("restored"), "old");
        assert!(!fs.is_file(&added).await);
    }

    #[gpui::test]
    async fn a_search_marks_the_matches_and_keeps_the_options(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        settings_window.update_in(cx, |this, window, cx| {
            this.search_bar
                .update(cx, |editor, cx| editor.set_text("ligatures", window, cx));
            this.update_matches(cx);
        });
        cx.run_until_parked();

        settings_window.read_with(cx, |this, _| {
            assert_eq!(this.current_page().title, "Font");
            let page_index = this.current_page_index();
            let marks: Vec<Option<bool>> = this
                .visible_page_items()
                .map(|(item_index, _)| this.search_match(page_index, item_index))
                .collect();
            assert_eq!(marks.len(), this.current_page().items.len());
            assert!(marks.contains(&Some(true)));
            assert!(marks.contains(&Some(false)));
            let pages_in_tree: Vec<&str> = this
                .visible_navbar_entries()
                .filter(|(_, entry)| entry.is_root)
                .map(|(_, entry)| this.pages[entry.page_index].title)
                .collect();
            assert!(pages_in_tree.contains(&"Font"));
            assert!(!pages_in_tree.contains(&"Debugger"));
        });
    }

    #[gpui::test]
    async fn back_and_forward_walk_the_pages_that_were_shown(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        settings_window.update_in(cx, |this, window, cx| {
            for title in ["Font", "Debugger"] {
                show_page(this, title);
                this.visit_current_page();
            }
            this.navigate_back(window, cx);
            assert_eq!(this.current_page().title, "Font");
            this.navigate_forward(window, cx);
            assert_eq!(this.current_page().title, "Debugger");
        });
    }

    fn revert(original: &str, current: &str, paths: &[&str]) -> String {
        revert_settings(Some(original), current, &|key| owns(paths, key))
            .expect("both texts are JSON")
    }

    #[test]
    fn reset_takes_back_only_the_settings_of_the_page() {
        let original = "{\n  // mine\n  \"tab_size\": 4,\n  \"vim_mode\": false\n}\n";
        let current = "{\n  // mine\n  \"tab_size\": 2,\n  \"vim_mode\": true\n}\n";

        let reverted = revert(original, current, &["tab_size"]);

        assert_eq!(
            reverted,
            "{\n  // mine\n  \"tab_size\": 4,\n  \"vim_mode\": true\n}\n"
        );
    }

    #[test]
    fn reset_removes_what_was_not_there_before() {
        let original = "{\n  \"vim_mode\": true\n}\n";
        let current = "{\n  \"vim_mode\": true,\n  \"languages\": {\n    \"Rust\": {\n      \"tab_size\": 2\n    }\n  }\n}\n";

        let reverted = revert(original, current, &["languages.$(language).tab_size"]);

        let value = parse_settings(&reverted).expect("JSON");
        assert_eq!(value, serde_json::json!({ "vim_mode": true }));
    }

    #[test]
    fn a_path_covers_its_children_and_no_neighbour() {
        let key = |text: &str| text.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(owns(&["theme"], &key("theme mode")));
        assert!(!owns(&["theme"], &key("theme_overrides One syntax")));
        assert!(owns(&["terminal.shell$"], &key("terminal shell program")));
        assert!(owns(
            &["languages.$(language).tab_size"],
            &key("languages Rust tab_size")
        ));
        assert!(!owns(&["tab_size"], &key("languages Rust tab_size")));
    }

    #[test]
    fn the_patterns_of_a_list_are_split_at_semicolons() {
        assert_eq!(
            patterns_of(" **/{build,dist}/** ;; **/*.lock; ... ").0,
            ["**/{build,dist}/**", "**/*.lock", "..."]
        );
        assert!(patterns_of(" ; ").0.is_empty());
    }

    #[gpui::test]
    fn every_section_has_a_place_in_the_tree(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test::register_settings(cx);
            let app_state = workspace::AppState::test(cx);
            workspace::AppState::set_global(app_state, cx);
            let mut pages = page_data::settings_data(cx);
            // Replaced by a page that draws its own content.
            pages.retain(|page| page.title != "File Templates");
            let is_placed = |key: &(&'static str, &'static str)| {
                REGROUPED.iter().any(|(_, wanted)| wanted.contains(key))
            };
            let (sections, _) = sections_of(pages);
            let unplaced: Vec<_> = sections
                .iter()
                .map(|(key, _)| *key)
                .filter(|key| !is_placed(key))
                .collect();
            assert!(unplaced.is_empty(), "{unplaced:?}");

            // The language defaults stand on the pages above or behind Code Style.
            let (sections, _) = sections_of(vec![SettingsPage {
                title: LANGUAGE_DEFAULTS,
                items: page_data::language_settings_data(),
            }]);
            let unplaced: Vec<_> = sections
                .iter()
                .map(|(key, _)| *key)
                .filter(|key| {
                    !is_placed(key) && !crate::feather_code_style::SECTIONS.contains(&key.1)
                })
                .collect();
            assert!(unplaced.is_empty(), "{unplaced:?}");
        });
    }

    #[gpui::test]
    fn no_setting_is_lost_by_the_new_order(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::test::register_settings(cx);
            let app_state = workspace::AppState::test(cx);
            workspace::AppState::set_global(app_state, cx);
            let paths = |pages: Vec<SettingsPage>| {
                pages
                    .into_iter()
                    .flat_map(|page| Vec::from(page.items))
                    .filter_map(|item| match item {
                        SettingsPageItem::SettingItem(item) => item.field.json_path(),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let mut before = paths(page_data::settings_data(cx));
            before.extend(paths(vec![SettingsPage {
                title: LANGUAGE_DEFAULTS,
                items: page_data::language_settings_data(),
            }]));
            let mut after = paths(regroup(page_data::settings_data(cx)));
            after.extend(crate::feather_code_style::paths());
            for path in before {
                assert!(after.contains(&path), "{path}");
            }
            for page in regroup(page_data::settings_data(cx)) {
                assert!(!page.items.is_empty(), "{} is empty", page.title);
            }
        });
    }

    #[gpui::test]
    fn no_setting_of_the_languages_stands_twice(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test::register_settings(cx);
            let app_state = workspace::AppState::test(cx);
            workspace::AppState::set_global(app_state, cx);
            let mut seen = crate::feather_code_style::paths();
            for page in regroup(page_data::settings_data(cx)) {
                for item in page.items.iter() {
                    let path = match item {
                        SettingsPageItem::SettingItem(setting) => setting.field.json_path(),
                        SettingsPageItem::DynamicItem(dynamic) => {
                            dynamic.discriminant.field.json_path()
                        }
                        _ => None,
                    };
                    let Some(path) = path.filter(|path| path.starts_with(LANGUAGE_PATH)) else {
                        continue;
                    };
                    assert!(!seen.contains(&path), "{path} again on {}", page.title);
                    seen.push(path);
                }
            }
        });
    }

    #[gpui::test]
    fn the_catalog_has_the_pages_and_the_switches(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test::register_settings(cx);
            let app_state = workspace::AppState::test(cx);
            workspace::AppState::set_global(app_state, cx);
            let contents = catalog(cx);
            for page in ["Appearance", "Keymap", "Color Scheme", "Live Templates"] {
                assert!(contents.pages.contains(&page), "{page}");
            }
            let line_numbers = contents
                .switches
                .iter()
                .find(|switch| switch.title == "Show Line Numbers")
                .expect("the switch of the line numbers");
            let settings = SettingsStore::global(cx).merged_settings();
            assert_eq!((line_numbers.pick)(settings), Some(&true));
            assert!(
                contents
                    .switches
                    .iter()
                    .any(|switch| switch.page == "Code Style"
                        && switch.title == "Ensure Final Newline On Save")
            );
        });
    }

    #[test]
    fn ligatures_are_switched_off_and_back_on() {
        let mut content = SettingsContent::default();
        set_ligatures(&mut content, Some(false));
        assert_eq!(ligatures(&content), Some(&false));
        set_ligatures(&mut content, Some(true));
        assert_eq!(ligatures(&content), Some(&true));
        set_ligatures(&mut content, None);
        assert_eq!(ligatures(&content), None);
    }
}
