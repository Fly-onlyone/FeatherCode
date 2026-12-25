//! "Customize Toolbar": what the left, middle and right part of the main toolbar hold, with the
//! setting that keeps it.

use std::sync::Arc;

use command_palette_hooks::CommandPaletteFilter;
use editor::{Editor, EditorEvent};
use fs::Fs;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, ScrollHandle,
    Subscription, Window,
};
use settings::{
    MainToolbarContent, RegisterSetting, Settings, SettingsContent, update_settings_file,
};
use title_bar::platform_title_bar::TitleBarSettings;
use ui::{ListItem, ListItemSpacing, Modal, ModalFooter, ModalHeader, Section, prelude::*};
use workspace::{ModalView, Workspace};

use crate::CustomizeToolbar;

pub(crate) const RUN_WIDGET: &str = "run_widget";
pub(crate) const NEW_SESSION: &str = "new_session";
pub(crate) const SEARCH_EVERYWHERE: &str = "search_everywhere";
pub(crate) const SETTINGS: &str = "settings";
pub(crate) const SEPARATOR: &str = "separator";

/// The widgets that come with the toolbar, by their name in the settings.
const WIDGETS: [(&str, &str); 4] = [
    (RUN_WIDGET, "Run Widget"),
    (NEW_SESSION, "New Session"),
    (SEARCH_EVERYWHERE, "Search Everywhere"),
    (SETTINGS, "Settings"),
];

/// The two widgets of the title bar itself, which have settings of their own.
const PROJECT_WIDGET: &str = "Project";
const BRANCH_WIDGET: &str = "Git Branch";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarPart {
    Left,
    Center,
    Right,
}

impl ToolbarPart {
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    fn label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Center => "Center",
            Self::Right => "Right",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Center => 1,
            Self::Right => 2,
        }
    }
}

/// The items of the three parts.
#[derive(Clone, Debug, PartialEq, Eq, RegisterSetting)]
pub struct MainToolbarSettings {
    parts: [Vec<String>; 3],
}

impl Settings for MainToolbarSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let toolbar = content
            .title_bar
            .as_ref()
            .and_then(|title_bar| title_bar.main_toolbar.clone())
            .unwrap_or_default();
        Self {
            parts: [
                toolbar.left.unwrap_or_default(),
                toolbar.center.unwrap_or_default(),
                toolbar.right.unwrap_or_default(),
            ],
        }
    }
}

impl MainToolbarSettings {
    pub(crate) fn items(&self, part: ToolbarPart) -> &[String] {
        &self.parts[part.index()]
    }
}

/// What the toolbar holds without a setting of the user, as `default.json` has it.
fn default_parts() -> [Vec<String>; 3] {
    [
        Vec::new(),
        Vec::new(),
        WIDGETS.iter().map(|(name, _)| name.to_string()).collect(),
    ]
}

fn content_of(parts: &[Vec<String>; 3]) -> Option<MainToolbarContent> {
    let [left, center, right] = parts;
    (*parts != default_parts()).then(|| MainToolbarContent {
        left: Some(left.clone()),
        center: Some(center.clone()),
        right: Some(right.clone()),
    })
}

/// Takes one item out of a part at once, as the menu of the item does.
pub(crate) fn remove_item(fs: Arc<dyn Fs>, part: ToolbarPart, position: usize, cx: &App) {
    let mut parts = MainToolbarSettings::get_global(cx).parts.clone();
    let items = &mut parts[part.index()];
    if position >= items.len() {
        return;
    }
    items.remove(position);
    update_settings_file(fs, cx, move |settings, _| {
        settings.title_bar.get_or_insert_default().main_toolbar = content_of(&parts);
    });
}

/// `editor::Format` as `Editor: Format`, what the list is searched and sorted by.
pub(crate) fn action_title(name: &str) -> String {
    let (title, group) = command_palette::action_title_and_group(name);
    if group.is_empty() {
        title
    } else {
        format!("{group}: {title}")
    }
}

/// The title of a row, and at its right the group in grey.
fn row_content(text: String) -> Div {
    let (group, title) = text.split_once(": ").unwrap_or(("", text.as_str()));
    h_flex()
        .w_full()
        .gap_2()
        .justify_between()
        .child(Label::new(title.to_string()))
        .child(
            Label::new(group.to_string())
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
}

fn item_title(item: &str) -> String {
    if item == SEPARATOR {
        return "Separator".to_string();
    }
    WIDGETS
        .iter()
        .find(|(name, _)| *name == item)
        .map_or_else(|| action_title(item), |(_, title)| title.to_string())
}

/// The actions that a button can run: those that need no arguments and that the command palette
/// shows.
fn toolbar_actions(cx: &App) -> Vec<(String, String)> {
    let filter = CommandPaletteFilter::try_global(cx);
    let mut actions: Vec<(String, String)> = cx
        .all_action_names()
        .iter()
        .filter(|name| {
            cx.build_action(name, None)
                .is_ok_and(|action| !filter.is_some_and(|filter| filter.is_hidden(&*action)))
        })
        .map(|name| (name.to_string(), action_title(name)))
        .collect();
    actions.sort_by(|first, second| first.1.cmp(&second.1));
    actions
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Part(ToolbarPart),
    Project,
    Branch,
    Item(ToolbarPart, usize),
}

/// What "Add Action" offers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Offer {
    item: String,
    title: String,
}

pub struct CustomizeToolbarDialog {
    fs: Arc<dyn Fs>,
    parts: [Vec<String>; 3],
    shows_project: bool,
    shows_branch: bool,
    selected: Row,
    /// The marked offer while an action is chosen.
    adding: Option<usize>,
    search: Entity<Editor>,
    actions: Vec<(String, String)>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    _search_subscription: Subscription,
}

impl ModalView for CustomizeToolbarDialog {}

impl EventEmitter<DismissEvent> for CustomizeToolbarDialog {}

impl Focusable for CustomizeToolbarDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        // The window focuses this once the dialog is built, and what is typed in the chooser of
        // actions must reach its search field.
        if self.adding.is_some() {
            self.search.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &CustomizeToolbar, window, cx| {
        CustomizeToolbarDialog::open(workspace, false, window, cx);
    });
}

impl CustomizeToolbarDialog {
    pub(crate) fn open(
        workspace: &mut Workspace,
        is_adding: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let fs = workspace.app_state().fs.clone();
        workspace.toggle_modal(window, cx, move |window, cx| {
            let mut dialog = Self::new(fs, window, cx);
            if is_adding {
                dialog.selected = Row::Part(ToolbarPart::Right);
                dialog.start_adding(window, cx);
            }
            dialog
        });
    }

    fn new(fs: Arc<dyn Fs>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search actions", window, cx);
            editor
        });
        let search_subscription = cx.subscribe(&search, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) && this.adding.is_some() {
                this.adding = Some(0);
                this.scroll_handle.scroll_to_item(0);
                cx.notify();
            }
        });
        let title_bar = TitleBarSettings::get_global(cx);
        let (shows_project, shows_branch) =
            (title_bar.show_project_items, title_bar.show_branch_name);
        Self {
            fs,
            parts: MainToolbarSettings::get_global(cx).parts.clone(),
            shows_project,
            shows_branch,
            selected: Row::Part(ToolbarPart::Left),
            adding: None,
            search,
            actions: toolbar_actions(cx),
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            _search_subscription: search_subscription,
        }
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for part in ToolbarPart::ALL {
            rows.push(Row::Part(part));
            if part == ToolbarPart::Left {
                if self.shows_project {
                    rows.push(Row::Project);
                }
                if self.shows_branch {
                    rows.push(Row::Branch);
                }
            }
            rows.extend((0..self.parts[part.index()].len()).map(|index| Row::Item(part, index)));
        }
        rows
    }

    fn selected_part(&self) -> ToolbarPart {
        match self.selected {
            Row::Part(part) | Row::Item(part, _) => part,
            Row::Project | Row::Branch => ToolbarPart::Left,
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(marked) = self.adding {
            let last = self.offers(cx).len().saturating_sub(1);
            let marked = if forward {
                (marked + 1).min(last)
            } else {
                marked.saturating_sub(1)
            };
            self.adding = Some(marked);
            self.scroll_handle.scroll_to_item(marked);
        } else {
            let rows = self.rows();
            let current = rows
                .iter()
                .position(|row| *row == self.selected)
                .unwrap_or(0);
            let next = if forward {
                (current + 1).min(rows.len().saturating_sub(1))
            } else {
                current.saturating_sub(1)
            };
            if let Some(row) = rows.get(next) {
                self.selected = row.clone();
                self.scroll_handle.scroll_to_item(next);
            }
        }
        cx.notify();
    }

    /// What can be added and matches what was typed.
    fn offers(&self, cx: &App) -> Vec<Offer> {
        let query = self.search.read(cx).text(cx).to_lowercase();
        let placed = |item: &str| self.parts.iter().flatten().any(|placed| placed == item);
        let title_bar_widgets = [
            (PROJECT_WIDGET, self.shows_project),
            (BRANCH_WIDGET, self.shows_branch),
        ]
        .into_iter()
        .filter(|(_, is_shown)| !is_shown)
        .map(|(name, _)| (name.to_string(), name.to_string()));
        WIDGETS
            .iter()
            .filter(|(name, _)| !placed(name))
            .map(|(name, title)| (name.to_string(), title.to_string()))
            .chain(title_bar_widgets)
            .chain(self.actions.iter().cloned())
            .filter(|(_, title)| {
                let title = title.to_lowercase();
                query.split_whitespace().all(|word| title.contains(word))
            })
            .map(|(item, title)| Offer { item, title })
            .collect()
    }

    fn start_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = Some(0);
        self.search
            .update(cx, |search, cx| search.set_text("", window, cx));
        window.focus(&self.search.focus_handle(cx), cx);
        cx.notify();
    }

    fn stop_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Puts an item after the selected row of its part, at the end when the part is selected.
    fn insert(&mut self, item: &str) {
        if item == PROJECT_WIDGET {
            self.shows_project = true;
            self.selected = Row::Project;
            return;
        }
        if item == BRANCH_WIDGET {
            self.shows_branch = true;
            self.selected = Row::Branch;
            return;
        }
        let part = self.selected_part();
        let selected = self.selected.clone();
        let items = &mut self.parts[part.index()];
        let position = match selected {
            Row::Item(_, index) => (index + 1).min(items.len()),
            Row::Part(_) => items.len(),
            Row::Project | Row::Branch => 0,
        };
        items.insert(position, item.to_string());
        self.selected = Row::Item(part, position);
    }

    fn add_marked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(offer) = self
            .adding
            .and_then(|marked| self.offers(cx).into_iter().nth(marked))
        else {
            return;
        };
        self.insert(&offer.item);
        self.stop_adding(window, cx);
    }

    fn add_separator(&mut self, cx: &mut Context<Self>) {
        self.insert(SEPARATOR);
        cx.notify();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        match self.selected.clone() {
            Row::Project => {
                self.shows_project = false;
                self.selected = Row::Part(ToolbarPart::Left);
            }
            Row::Branch => {
                self.shows_branch = false;
                self.selected = Row::Part(ToolbarPart::Left);
            }
            Row::Item(part, index) => {
                let items = &mut self.parts[part.index()];
                if index >= items.len() {
                    return;
                }
                items.remove(index);
                self.selected = if index < items.len() {
                    Row::Item(part, index)
                } else if index > 0 {
                    Row::Item(part, index - 1)
                } else {
                    Row::Part(part)
                };
            }
            Row::Part(_) => return,
        }
        cx.notify();
    }

    /// Moves the selected item within its part.
    fn move_item(&mut self, up: bool, cx: &mut Context<Self>) {
        let Row::Item(part, index) = self.selected else {
            return;
        };
        let items = &mut self.parts[part.index()];
        let target = if up {
            index.checked_sub(1)
        } else {
            (index + 1 < items.len()).then_some(index + 1)
        };
        if let Some(target) = target {
            items.swap(index, target);
            self.selected = Row::Item(part, target);
            cx.notify();
        }
    }

    fn restore_defaults(&mut self, cx: &mut Context<Self>) {
        self.parts = default_parts();
        self.shows_project = true;
        self.shows_branch = true;
        self.selected = Row::Part(ToolbarPart::Left);
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let parts = self.parts.clone();
        let (shows_project, shows_branch) = (self.shows_project, self.shows_branch);
        let title_bar = TitleBarSettings::get_global(cx);
        let project_changed = title_bar.show_project_items != shows_project;
        let branch_changed = title_bar.show_branch_name != shows_branch;
        if parts != MainToolbarSettings::get_global(cx).parts || project_changed || branch_changed {
            update_settings_file(self.fs.clone(), cx, move |settings, _| {
                let title_bar = settings.title_bar.get_or_insert_default();
                title_bar.main_toolbar = content_of(&parts);
                if project_changed {
                    title_bar.show_project_items = Some(shows_project);
                }
                if branch_changed {
                    title_bar.show_branch_name = Some(shows_branch);
                }
            });
        }
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            self.add_marked(window, cx);
        } else if self.focus_handle.is_focused(window) {
            self.apply(cx);
        } else {
            // A focused button answers Enter itself.
            cx.propagate();
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            self.stop_adding(window, cx);
        } else {
            cx.emit(DismissEvent);
        }
    }

    fn key_down(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            return;
        }
        let key = event.keystroke.key.as_str();
        match (key, event.keystroke.modifiers.alt) {
            ("delete", false) => self.remove(cx),
            ("up", true) => self.move_item(true, cx),
            ("down", true) => self.move_item(false, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn row_label(&self, row: &Row) -> (String, bool) {
        match row {
            Row::Part(part) => (part.label().to_string(), true),
            Row::Project => (PROJECT_WIDGET.to_string(), false),
            Row::Branch => (BRANCH_WIDGET.to_string(), false),
            Row::Item(part, index) => (
                self.parts[part.index()]
                    .get(*index)
                    .map(|item| item_title(item))
                    .unwrap_or_default(),
                false,
            ),
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entries: Vec<AnyElement> = match self.adding {
            Some(marked) => self
                .offers(cx)
                .into_iter()
                .enumerate()
                .map(|(position, offer)| {
                    ListItem::new(("toolbar-offer", position))
                        .aria_label(offer.title.clone())
                        .spacing(ListItemSpacing::Dense)
                        .inset(true)
                        .toggle_state(position == marked)
                        .child(row_content(offer.title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.adding = Some(position);
                            this.add_marked(window, cx);
                        }))
                        .into_any_element()
                })
                .collect(),
            None => self
                .rows()
                .into_iter()
                .enumerate()
                .map(|(position, row)| {
                    let (label, is_part) = self.row_label(&row);
                    ListItem::new(("toolbar-row", position))
                        .aria_label(label.clone())
                        .spacing(ListItemSpacing::Dense)
                        .inset(true)
                        .toggle_state(row == self.selected)
                        .child(div().w_full().map(|this| {
                            if is_part {
                                this.child(Label::new(label).color(Color::Muted))
                            } else {
                                this.pl_4().child(row_content(label))
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.selected = row.clone();
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect(),
        };
        v_flex()
            .id("toolbar-list")
            .h(rems(20.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .children(entries)
    }
}

impl Render for CustomizeToolbarDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, label: &'static str| {
            Button::new(id, label)
                .style(ButtonStyle::OutlinedGhost)
                .tab_index(0isize)
        };
        let is_item = matches!(self.selected, Row::Item(..));
        let is_removable = !matches!(self.selected, Row::Part(_));
        let tools = h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                button("toolbar-add", "Add Action…")
                    .on_click(cx.listener(|this, _, window, cx| this.start_adding(window, cx))),
            )
            .child(
                button("toolbar-add-separator", "Add Separator")
                    .on_click(cx.listener(|this, _, _, cx| this.add_separator(cx))),
            )
            .child(
                button("toolbar-remove", "Remove")
                    .disabled(!is_removable)
                    .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
            )
            .child(
                button("toolbar-up", "Move Up")
                    .disabled(!is_item)
                    .on_click(cx.listener(|this, _, _, cx| this.move_item(true, cx))),
            )
            .child(
                button("toolbar-down", "Move Down")
                    .disabled(!is_item)
                    .on_click(cx.listener(|this, _, _, cx| this.move_item(false, cx))),
            )
            .child(
                button("toolbar-restore", "Restore Defaults")
                    .on_click(cx.listener(|this, _, _, cx| this.restore_defaults(cx))),
            );
        v_flex()
            .key_context("FeatherCustomizeToolbar menu")
            .track_focus(&self.focus_handle)
            .w(rems(36.))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.step(false, cx)))
            // A single-line editor passes these on, and keymaps bind the arrows to them.
            .on_action(
                cx.listener(|this, _: &zed_actions::editor::MoveDown, _, cx| this.step(true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &zed_actions::editor::MoveUp, _, cx| this.step(false, cx)),
            )
            .on_key_down(cx.listener(Self::key_down))
            .child(
                Modal::new("feather-customize-toolbar", None)
                    .header(
                        ModalHeader::new()
                            .headline("Customize Toolbar")
                            .show_dismiss_button(true),
                    )
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_2()
                                .child(tools)
                                .when(self.adding.is_some(), |this| {
                                    this.child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(cx.theme().colors().border)
                                            .child(self.search.clone()),
                                    )
                                })
                                .child(self.render_list(cx)),
                        ),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("toolbar-ok", "OK")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                                )
                                .child(
                                    Button::new("toolbar-cancel", "Cancel")
                                        .for_dialog()
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                                ),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use project::Project;
    use settings::SettingsStore;
    use workspace::MultiWorkspace;

    async fn open_dialog(
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<CustomizeToolbarDialog>,
        &mut VisualTestContext,
    ) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let dialog = workspace.update_in(cx, |_, window, cx| {
            let fs: Arc<dyn Fs> = fs.clone();
            cx.new(|cx| CustomizeToolbarDialog::new(fs, window, cx))
        });
        (fs, dialog, cx)
    }

    async fn settings_text(fs: &Arc<FakeFs>, cx: &mut VisualTestContext) -> String {
        cx.run_until_parked();
        let fs: Arc<dyn Fs> = fs.clone();
        SettingsStore::load_settings(&fs).await.unwrap_or_default()
    }

    #[gpui::test]
    async fn test_items_are_added_moved_and_removed(cx: &mut TestAppContext) {
        let (fs, dialog, cx) = open_dialog(cx).await;
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.selected = Row::Part(ToolbarPart::Center);
            dialog.start_adding(window, cx);
            dialog.search.update(cx, |search, cx| {
                search.set_text("search everywhere", window, cx)
            });
            // The widget is at the right already, so it is not offered as a widget again.
            assert!(
                dialog
                    .offers(cx)
                    .iter()
                    .all(|offer| offer.item != SEARCH_EVERYWHERE)
            );
            dialog.stop_adding(window, cx);
            dialog.insert("zed_actions::OpenSettings");
            dialog.add_separator(cx);
            dialog.move_item(true, cx);
            assert_eq!(
                dialog.parts[1],
                [SEPARATOR, "zed_actions::OpenSettings"].map(String::from)
            );
            // The first item of a part stays in its part.
            dialog.move_item(true, cx);
            assert_eq!(dialog.selected, Row::Item(ToolbarPart::Center, 0));
            dialog.remove(cx);
            assert_eq!(
                dialog.parts[1],
                ["zed_actions::OpenSettings"].map(String::from)
            );
            dialog.selected = Row::Branch;
            dialog.remove(cx);
            dialog.apply(cx);
        });
        let text = settings_text(&fs, cx).await;
        assert!(text.contains("zed_actions::OpenSettings"), "{text}");
        assert!(text.contains(r#""show_branch_name": false"#), "{text}");
        assert!(!text.contains("show_project_items"), "{text}");
    }

    #[gpui::test]
    async fn test_typing_right_after_adding_opens_filters_the_actions(cx: &mut TestAppContext) {
        let (_, _, cx) = open_dialog(cx).await;
        let workspace = cx.update(|window, cx| {
            let multi_workspace = window.root::<MultiWorkspace>().flatten();
            multi_workspace.map(|multi_workspace| multi_workspace.read(cx).workspace().clone())
        });
        let workspace = workspace.expect("the window has a workspace");
        workspace.update_in(cx, |workspace, window, cx| {
            CustomizeToolbarDialog::open(workspace, true, window, cx);
        });
        cx.run_until_parked();

        cx.simulate_input("separator");

        let dialog = workspace
            .update(cx, |workspace, cx| {
                workspace.active_modal::<CustomizeToolbarDialog>(cx)
            })
            .expect("the dialog is open");
        dialog.read_with(cx, |dialog, cx| {
            assert_eq!(dialog.search.read(cx).text(cx), "separator");
        });
    }

    #[gpui::test]
    async fn test_a_cancelled_dialog_changes_nothing(cx: &mut TestAppContext) {
        let (fs, dialog, cx) = open_dialog(cx).await;
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.add_separator(cx);
            dialog.cancel(&menu::Cancel, window, cx);
        });
        let text = settings_text(&fs, cx).await;
        assert!(!text.contains("main_toolbar"), "{text}");
    }

    #[gpui::test]
    async fn test_restored_defaults_leave_no_setting(cx: &mut TestAppContext) {
        let (_, dialog, cx) = open_dialog(cx).await;
        dialog.update_in(cx, |dialog, _, cx| {
            assert_eq!(dialog.parts, default_parts());
            dialog.add_separator(cx);
            assert!(content_of(&dialog.parts).is_some());
            dialog.restore_defaults(cx);
            assert!(content_of(&dialog.parts).is_none());
        });
    }
}
