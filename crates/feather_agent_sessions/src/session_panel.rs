//! The tool window: what it shows and how the mouse and the keyboard move in it.

use std::{ops::Range, time::Duration};

use agent_settings::AgentSettings;
use agent_ui::{Agent, AgentSessionTab, KEEP_RUNNING_ICON, SessionConversation, SessionGroupId};
use chrono::Utc;
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use feather_schedules::{ScheduledJob, pause_among};
use feather_shell::{FocusFilter, empty_state, filter_field, tree_row, tree_side_padding};
use feather_terminal_agents::TerminalAgent;
use gpui::{
    Action, Animation, AnimationExt as _, AnyElement, App, AsyncWindowContext, AvailableSpace,
    ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, KeyContext,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, Pixels, Point, Role, ScrollStrategy,
    SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, anchored,
    container_query, deferred, point, uniform_list,
};
use menu::{
    Cancel, Confirm, SecondaryConfirm, SelectChild, SelectFirst, SelectLast, SelectNext,
    SelectParent, SelectPrevious,
};
use project::{
    AgentId, Project,
    git_store::{GitStoreEvent, RepositoryEvent},
};
use settings::{Settings as _, SettingsStore, SidebarDockPosition, SidebarSide};
use ui::{
    ContextMenu, DiffStat, IconWithIndicator, Indicator, ListItem, ListItemSpacing, Metrics,
    TintColor, ToolWindowHeader, Tooltip, WithScrollbar, field_shape, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};
use zed_actions::feather_agent_sessions::{
    CopySessionId, DeleteSelected, RenameSelected, ToggleArchived, ToggleFocus, ToggleKeepRunning,
    TogglePinned, ToggleUnread,
};

use crate::{
    ACTIVATION_PRIORITY,
    model::{
        self, MORE_ROWS, ProjectKey, Row, RowId, Scope, Section, Session, Status, View, age,
        build_rows, cost_source_text, cost_text, counters,
    },
    session_list::SessionList,
};

const PANEL_KEY: &str = "AgentSessionsPanel";
const AGE_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenameTarget {
    Session(SessionConversation),
    Group(SessionGroupId),
}

pub(crate) struct Rename {
    pub target: RenameTarget,
    pub editor: Entity<Editor>,
    pub _subscription: Subscription,
}

pub struct AgentSessionsPanel {
    pub(crate) workspace: WeakEntity<Workspace>,
    pub(crate) project: Entity<Project>,
    pub(crate) list: Entity<SessionList>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) search_editor: Entity<Editor>,
    pub(crate) is_searching: bool,
    pub(crate) rename: Option<Rename>,
    pub(crate) rows: Vec<Row>,
    /// Whether the list changed while the window was not to be seen.
    rows_are_stale: bool,
    pub(crate) selected: Option<RowId>,
    /// The sessions chosen with Ctrl or Shift. Empty when only one row is chosen.
    pub(crate) marked: HashSet<SessionConversation>,
    /// Where a range of chosen sessions begins.
    anchor: Option<SessionConversation>,
    /// The session whose tab is shown.
    pub(crate) shown: Option<SessionConversation>,
    pub(crate) status_filter: Option<Status>,
    pub(crate) collapsed: HashSet<Section>,
    pub(crate) more: HashMap<ProjectKey, usize>,
    pub(crate) context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    pub(crate) scroll_handle: UniformListScrollHandle,
    is_active: bool,
    age_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl AgentSessionsPanel {
    pub(crate) fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let shown = shown_session(workspace, cx);
        let workspace_entity = cx.entity();
        let list = SessionList::global(cx);
        let fs = project.read(cx).fs().clone();
        list.update(cx, |list, cx| list.use_file_system(fs, cx));

        cx.new(|cx| {
            let search_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Search sessions and projects", window, cx);
                editor
            });
            let git_store = project.read(cx).git_store().clone();
            let subscriptions = vec![
                cx.observe(&list, |this: &mut Self, _, cx| this.list_changed(cx)),
                cx.subscribe(&search_editor, |this, _, event, cx| {
                    if let EditorEvent::BufferEdited = event {
                        this.rebuild_rows(cx);
                    }
                }),
                cx.subscribe(&workspace_entity, |this, workspace, event, cx| {
                    if let workspace::Event::ActiveItemChanged = event {
                        let shown = shown_session(workspace.read(cx), cx);
                        this.follow_shown_session(shown, cx);
                    }
                }),
                cx.subscribe(&project, |this, _, event, cx| {
                    if matches!(
                        event,
                        project::Event::WorktreeAdded(_)
                            | project::Event::WorktreeRemoved(_)
                            | project::Event::WorktreePathsChanged { .. }
                    ) {
                        this.note_current_project(cx);
                        this.list.update(cx, |list, cx| list.load_recent(cx));
                        this.list_changed(cx);
                    }
                }),
                cx.subscribe(&git_store, |this, _, event, cx| {
                    if matches!(
                        event,
                        GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::HeadChanged, _)
                    ) {
                        this.list.update(cx, |list, cx| list.load_facts(cx));
                    }
                }),
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ];

            Self {
                workspace: workspace_entity.downgrade(),
                project,
                list,
                focus_handle: cx.focus_handle(),
                search_editor,
                is_searching: false,
                rename: None,
                rows: Vec::new(),
                rows_are_stale: true,
                selected: shown.map(RowId::Session),
                marked: HashSet::default(),
                anchor: shown,
                shown,
                status_filter: None,
                collapsed: HashSet::default(),
                more: HashMap::default(),
                context_menu: None,
                scroll_handle: UniformListScrollHandle::new(),
                is_active: false,
                age_task: Task::ready(()),
                _subscriptions: subscriptions,
            }
        })
    }

    fn note_current_project(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.current_key(cx) else {
            return;
        };
        let remote = self.project.read(cx).remote_connection_options(cx).cloned();
        self.list.update(cx, |list, cx| {
            let project = model::Project {
                key,
                remote,
                last_opened: None,
                listed: false,
            };
            list.note_open_project(project, cx);
        });
    }

    fn list_changed(&mut self, cx: &mut Context<Self>) {
        if self.is_active {
            self.rebuild_rows(cx);
        } else {
            self.rows_are_stale = true;
        }
    }

    /// The project of this window, as the list groups by it.
    pub(crate) fn current_key(&self, cx: &App) -> Option<ProjectKey> {
        let project = self.project.read(cx);
        let paths = project.worktree_paths(cx);
        (!paths.is_empty()).then(|| {
            ProjectKey::new(
                paths.main_worktree_path_list().clone(),
                project.remote_connection_options(cx),
            )
        })
    }

    pub(crate) fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let previous_index = self.selected_index();
        let current = self.current_key(cx);
        let query = self.search_editor.read(cx).text(cx);
        let list = self.list.read(cx);
        let view = View {
            options: list.options(),
            query: &query,
            status: self.status_filter,
            collapsed: &self.collapsed,
            more: &self.more,
            current: current.as_ref(),
            shown: self.shown,
        };
        self.rows = build_rows(&list.sessions, &list.projects, &list.groups, &view);
        self.rows_are_stale = false;

        let rows = &self.rows;
        // What is not listed cannot be acted on.
        self.marked.retain(|conversation| {
            rows.iter()
                .any(|row| row.is(&RowId::Session(*conversation)))
        });
        // The row at the same place takes over from a row that is gone.
        if self.selected.is_some()
            && self.selected_index().is_none()
            && let Some(index) = previous_index
        {
            let index = index.min(self.rows.len().saturating_sub(1));
            self.selected = self.rows.get(index).map(Row::id);
        }
        cx.notify();
    }

    fn follow_shown_session(&mut self, shown: Option<SessionConversation>, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if let Some(conversation) = shown {
            self.selected = Some(RowId::Session(conversation));
            self.anchor = Some(conversation);
            self.marked.clear();
            self.list_changed(cx);
            self.scroll_to_selected();
        }
        cx.notify();
    }

    pub(crate) fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().position(|row| row.is(selected))
    }

    pub(crate) fn selected_session(&self) -> Option<SessionConversation> {
        match self.selected {
            Some(RowId::Session(conversation)) => Some(conversation),
            _ => None,
        }
    }

    pub(crate) fn scroll_to_selected(&self) {
        if let Some(index) = self.selected_index() {
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    fn sessions_in_rows(&self) -> impl Iterator<Item = SessionConversation> + '_ {
        self.rows.iter().filter_map(|row| match row {
            Row::Session { conversation, .. } => Some(*conversation),
            _ => None,
        })
    }

    /// The sessions that an action is for: the chosen ones, or the selected one.
    pub(crate) fn targets(&self) -> Vec<SessionConversation> {
        let selected = self.selected_session();
        if self.marked.len() > 1 && selected.is_none_or(|selected| self.marked.contains(&selected))
        {
            return self
                .sessions_in_rows()
                .filter(|conversation| self.marked.contains(conversation))
                .collect();
        }
        selected.into_iter().collect()
    }

    /// With `extend`, the sessions from the anchor to this row are chosen.
    fn select_index(&mut self, index: usize, extend: bool, cx: &mut Context<Self>) {
        let Some(id) = self.rows.get(index).map(Row::id) else {
            return;
        };
        if extend {
            let anchor = self.anchor.or_else(|| self.selected_session());
            let anchor_index = anchor.and_then(|anchor| {
                let anchor = RowId::Session(anchor);
                self.rows.iter().position(|row| row.is(&anchor))
            });
            if let Some(anchor_index) = anchor_index {
                self.anchor = anchor;
                self.marked = self
                    .rows
                    .iter()
                    .skip(anchor_index.min(index))
                    .take(anchor_index.abs_diff(index) + 1)
                    .filter_map(|row| match row {
                        Row::Session { conversation, .. } => Some(*conversation),
                        _ => None,
                    })
                    .collect();
            }
        } else {
            self.marked.clear();
            if let RowId::Session(conversation) = id {
                self.anchor = Some(conversation);
            }
        }
        self.selected = Some(id);
        self.scroll_to_selected();
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let index = match self.selected_index() {
            Some(index) if index + 1 < self.rows.len() => index + 1,
            _ => 0,
        };
        self.select_index(index, false, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        let index = match self.selected_index() {
            Some(index) if index > 0 => index - 1,
            _ => self.rows.len().saturating_sub(1),
        };
        self.select_index(index, false, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(0, false, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(self.rows.len().saturating_sub(1), false, cx);
    }

    fn is_narrowed(&self, cx: &App) -> bool {
        self.status_filter.is_some() || !self.search_editor.read(cx).text(cx).trim().is_empty()
    }

    pub(crate) fn toggle_section(&mut self, section: &Section, cx: &mut Context<Self>) {
        // A search and a filter show what matches, whatever was closed.
        if self.is_narrowed(cx) {
            return;
        }
        if !self.collapsed.remove(section) {
            self.collapsed.insert(section.clone());
            if let Section::Project(project) = section {
                self.more.remove(project);
            }
        }
        self.rebuild_rows(cx);
    }

    fn show_more(&mut self, project: ProjectKey, cx: &mut Context<Self>) {
        let index = self.selected_index();
        let was_selected = self.selected == Some(RowId::ShowMore(project.clone()));
        *self.more.entry(project).or_insert(0) += MORE_ROWS;
        self.rebuild_rows(cx);
        // The first of the new rows stands where "Show more…" was.
        if was_selected && let Some(index) = index {
            self.select_index(index, false, cx);
        }
    }

    fn select_child(&mut self, _: &SelectChild, window: &mut Window, cx: &mut Context<Self>) {
        let Some(RowId::Section(section)) = self.selected.clone() else {
            return;
        };
        if self.collapsed.contains(&section) {
            self.toggle_section(&section, cx);
        } else {
            self.select_next(&SelectNext, window, cx);
        }
    }

    fn select_parent(&mut self, _: &SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        match self.selected.clone() {
            Some(RowId::Section(section)) => {
                if !self.collapsed.contains(&section) {
                    self.toggle_section(&section, cx);
                }
            }
            Some(_) => {
                let header = self
                    .rows
                    .iter()
                    .take(self.selected_index().unwrap_or(0))
                    .rposition(|row| matches!(row, Row::Section(_)));
                if let Some(header) = header {
                    self.select_index(header, false, cx);
                }
            }
            None => {}
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.is_some() {
            self.finish_rename(true, window, cx);
            return;
        }
        // Enter in the search field opens what was found first.
        let is_searching = self.search_editor.focus_handle(cx).is_focused(window);
        let selected = self.selected.clone().filter(|selected| {
            self.selected_index().is_some()
                && (!is_searching || matches!(selected, RowId::Session(_)))
        });
        match selected {
            Some(RowId::Section(section)) => self.toggle_section(&section, cx),
            Some(RowId::Session(conversation)) => self.open_conversation(conversation, window, cx),
            Some(RowId::ShowMore(project)) => self.show_more(project, cx),
            None => {
                let first = self.sessions_in_rows().next();
                if let Some(conversation) = first {
                    self.selected = Some(RowId::Session(conversation));
                    self.open_conversation(conversation, window, cx);
                }
            }
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.is_some() {
            self.finish_rename(false, window, cx);
        } else if !self.search_editor.read(cx).text(cx).is_empty() {
            self.search_editor
                .update(cx, |editor, cx| editor.set_text("", window, cx));
            self.rebuild_rows(cx);
        } else if self.is_searching {
            self.is_searching = false;
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else if !self.marked.is_empty() {
            self.marked.clear();
            cx.notify();
        } else if self.status_filter.is_some() {
            self.status_filter = None;
            self.rebuild_rows(cx);
        } else {
            // Escape then goes back to the editor.
            cx.propagate();
        }
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.is_searching = true;
        window.focus(&self.search_editor.focus_handle(cx), cx);
        cx.notify();
    }

    fn open_menu(&mut self, _: &SecondaryConfirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu_at_selection(window, cx);
    }

    fn open_menu_at_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let bounds = handle.bounds();
        let below = bounds.origin.y
            + handle.offset().y
            + Metrics::get(cx).row_height.scaled(cx) * (index + 1) as f32;
        let position = point(
            bounds.origin.x + Metrics::get(cx).tree_indent.scaled(cx),
            below.max(bounds.origin.y).min(bounds.bottom()),
        );
        self.open_row_menu(index, position, window, cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_editing(window, cx) {
            return;
        }
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "down" | "up" if keystroke.modifiers.shift => {
                let last = self.rows.len().saturating_sub(1);
                let index = match self.selected_index() {
                    Some(index) if keystroke.key == "down" => (index + 1).min(last),
                    Some(index) => index.saturating_sub(1),
                    None => 0,
                };
                self.select_index(index, true, cx);
            }
            "menu" => self.open_menu_at_selection(window, cx),
            "f10" if keystroke.modifiers.shift => self.open_menu_at_selection(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn click_row(
        &mut self,
        index: usize,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        if let Some(rename) = &self.rename
            && self.row_is_renamed(&row, rename.target)
        {
            return;
        }
        window.focus(&self.focus_handle, cx);
        match row {
            Row::Section(section) => {
                self.select_index(index, false, cx);
                self.toggle_section(&section, cx);
            }
            Row::Session { conversation, .. } => {
                if modifiers.shift {
                    self.select_index(index, true, cx);
                } else if modifiers.secondary(cx) {
                    if self.marked.is_empty() {
                        let selected = self.selected_session();
                        self.marked.extend(selected);
                    }
                    if !self.marked.remove(&conversation) {
                        self.marked.insert(conversation);
                        self.selected = Some(RowId::Session(conversation));
                        self.anchor = Some(conversation);
                    } else if self.selected_session() == Some(conversation) {
                        let other = self
                            .sessions_in_rows()
                            .find(|other| self.marked.contains(other));
                        self.selected = other.map(RowId::Session);
                    }
                    cx.notify();
                } else {
                    self.select_index(index, false, cx);
                    self.open_conversation(conversation, window, cx);
                }
            }
            Row::ShowMore { project, .. } => {
                self.select_index(index, false, cx);
                self.show_more(project, cx);
            }
        }
    }

    fn right_click_row(
        &mut self,
        index: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_marked = matches!(
            self.rows.get(index),
            Some(Row::Session { conversation, .. }) if self.marked.contains(conversation)
        );
        if is_marked {
            self.selected = self.rows.get(index).map(Row::id);
        } else {
            self.select_index(index, false, cx);
        }
        self.open_row_menu(index, event.position, window, cx);
    }

    fn row_is_renamed(&self, row: &Row, target: RenameTarget) -> bool {
        match (row, target) {
            (Row::Session { conversation, .. }, RenameTarget::Session(renamed)) => {
                *conversation == renamed
            }
            (Row::Section(Section::Group(group)), RenameTarget::Group(renamed)) => {
                *group == renamed
            }
            _ => false,
        }
    }

    /// Opens the session after or before the one that is shown or selected.
    pub(crate) fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_active || self.rows_are_stale {
            self.rebuild_rows(cx);
        }
        let sessions = self.sessions_in_rows().collect::<Vec<_>>();
        let count = sessions.len();
        let current = self.shown.or_else(|| self.selected_session());
        let position = current.and_then(|current| {
            sessions
                .iter()
                .position(|conversation| *conversation == current)
        });
        let next = match position {
            Some(position) if forward => (position + 1) % count.max(1),
            Some(position) => (position + count.saturating_sub(1)) % count.max(1),
            None if forward => 0,
            None => count.saturating_sub(1),
        };
        let Some(&conversation) = sessions.get(next) else {
            return;
        };
        self.selected = Some(RowId::Session(conversation));
        self.anchor = Some(conversation);
        self.marked.clear();
        self.scroll_to_selected();
        self.open_conversation(conversation, window, cx);
        cx.notify();
    }

    fn set_status_filter(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status_filter = (self.status_filter != Some(status)).then_some(status);
        self.rebuild_rows(cx);
    }

    fn is_editing(&self, window: &Window, cx: &App) -> bool {
        self.search_editor.focus_handle(cx).is_focused(window)
            || self
                .rename
                .as_ref()
                .is_some_and(|rename| rename.editor.focus_handle(cx).is_focused(window))
    }

    fn dispatch_context(&self, window: &Window, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults(cx.platform_info().os);
        context.add(PANEL_KEY);
        context.add("menu");
        context.add(if self.is_editing(window, cx) {
            "editing"
        } else {
            "not_editing"
        });
        context
    }

    fn render_counter(&self, status: Status, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let (id, icon, color, sentence) = match status {
            Status::NeedsInput => (
                "count-needs-input",
                IconName::Warning,
                Color::Warning,
                "need input",
            ),
            Status::Working => (
                "count-working",
                IconName::Ellipsis,
                Color::Accent,
                "are working",
            ),
            _ => (
                "count-done",
                IconName::Check,
                Color::Success,
                "are done and not read",
            ),
        };
        let is_on = self.status_filter == Some(status);
        let sentence = format!("Sessions that {sentence}: {count}");
        let hint = if is_on {
            "Click to show all sessions."
        } else {
            "Click to show only them."
        };
        Button::new(id, count.to_string())
            .start_icon(Icon::new(icon).size(IconSize::Small).color(color))
            .label_size(LabelSize::Small)
            .color(if count == 0 {
                Color::Muted
            } else {
                Color::Default
            })
            .toggle_state(is_on)
            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
            .tab_index(0_isize)
            .aria_label(format!("{sentence}. {hint}"))
            .tooltip(Tooltip::text(format!("{sentence}. {hint}")))
            .on_click(cx.listener(move |this, _, _, cx| this.set_status_filter(status, cx)))
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> ToolWindowHeader {
        let counters = counters(&self.list.read(cx).sessions);
        let counts = [
            (Status::NeedsInput, counters.needs_input),
            (Status::Working, counters.working),
            (Status::Done, counters.done),
        ];
        // The buttons are there twice, because one set is used up by measuring it.
        let measured =
            counts.map(|(status, count)| (self.render_counter(status, count, cx), count == 0));
        let shown = counts.map(|(status, count)| self.render_counter(status, count, cx));
        ToolWindowHeader::new("agent-sessions-header")
            .child(title_with_counters(measured, shown))
            // One element, so that Options stays in view as Hide does.
            .action(
                h_flex()
                    .flex_none()
                    .gap(Metrics::get(cx).action_gap.rems())
                    .child(self.render_header_menu(cx))
                    .child(workspace::hide_tool_window_button(cx.entity_id())),
            )
    }

    fn render_toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let new_session = feather_sessions::new_session_button(self.workspace.clone(), window, cx);
        let view_options = self.render_view_options(cx);
        let metrics = Metrics::get(cx);
        h_flex()
            .debug_selector(|| "agent-sessions-toolbar".into())
            .flex_none()
            .w_full()
            // A narrow tool window has no room for all of them in one row.
            .flex_wrap()
            .px(metrics.panel_toolbar_inset_x.rems())
            .py(metrics.panel_toolbar_inset_y.rems())
            .gap(metrics.action_gap.rems())
            .child(new_session)
            .child(
                IconButton::new("agent-sessions-add-folder", IconName::FolderAdd)
                    .icon_size(IconSize::Medium)
                    .tab_index(0_isize)
                    .aria_label("Add Folder")
                    .tooltip(Tooltip::text("Add Folder"))
                    .on_click(cx.listener(|this, _, window, cx| this.add_folder(window, cx))),
            )
            .child(
                h_flex()
                    .ml_auto()
                    .gap(metrics.action_gap.rems())
                    .child(view_options)
                    .child(
                        IconButton::new("agent-sessions-search", IconName::MagnifyingGlass)
                            .icon_size(IconSize::Medium)
                            .toggle_state(self.is_searching)
                            .tab_index(0_isize)
                            .aria_label("Search")
                            .tooltip(Tooltip::text("Search (Ctrl+F)"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_filter(&FocusFilter, window, cx);
                            })),
                    ),
            )
    }

    /// The icon of the agent and its name.
    pub(crate) fn agent_of(&self, session: &Session, cx: &App) -> (Icon, SharedString) {
        if let SessionConversation::Terminal(_) = session.conversation {
            return match TerminalAgent::by_id(&session.agent) {
                Some(agent) => (Icon::new(agent.icon), agent.name.into()),
                None => (Icon::new(IconName::Terminal), "Terminal".into()),
            };
        }
        let agent_id = AgentId::new(session.agent.clone());
        if let Some(agent) = self.terminal_agent_of(session, cx) {
            return (Icon::new(agent.icon), agent.name.into());
        }
        let agent = Agent::from(agent_id.clone());
        if agent.is_native() {
            return (Icon::new(IconName::ZedAgent), agent.label());
        }
        let store = self.project.read(cx).agent_server_store().read(cx);
        let icon = store
            .agent_icon(&agent_id)
            .map(Icon::from_external_svg)
            .unwrap_or_else(|| Icon::new(IconName::Sparkle));
        let name = store
            .agent_display_name(&agent_id)
            .unwrap_or_else(|| agent.label());
        (icon, name)
    }

    fn render_session(
        &self,
        index: usize,
        conversation: SessionConversation,
        with_project: bool,
        cx: &App,
    ) -> Option<ListItem> {
        let list = self.list.read(cx);
        let session = list.session(conversation)?;
        let options = list.options();
        let status = session.status();
        let time = if session.is_busy() {
            "now".to_string()
        } else {
            age(session.time, Utc::now())
        };
        let cost = options
            .show_cost
            .then(|| cost_text(&session.extras.costs))
            .flatten();
        let lines = options
            .show_changes
            .then_some(session.extras.lines)
            .flatten();
        let (icon, agent_name) = self.agent_of(session, cx);
        let state = match status {
            Status::NeedsInput => "needs input",
            Status::Working => "working",
            Status::Done => "done, not read",
            Status::Idle if session.archived => "archived",
            Status::Idle => "idle",
        };
        let mut spoken = format!("{}, {agent_name}, {state}, {time}", session.title);
        if let Some(cost) = &cost {
            spoken.push_str(", cost ");
            spoken.push_str(cost);
        }
        let jobs = if session.is_busy() {
            Vec::new()
        } else {
            list.waiting_jobs(conversation)
        };
        if jobs.iter().any(|job| !job.is_limit_reset()) {
            spoken.push_str(", waits for its next scheduled run");
        }
        let now = feather_schedules::now();
        for pause in jobs.iter().filter(|job| job.is_limit_reset()) {
            spoken.push_str(", ");
            spoken.push_str(&pause.label(now));
        }
        // Only then does the time say when the work goes on.
        let goes_on_at = pause_among(&jobs)
            .and_then(|pause| pause.runs_at)
            .map(|time| time.format("%H:%M").to_string());
        let kept = if session.is_busy() {
            Vec::new()
        } else {
            list.keep_texts(conversation)
        };
        for text in &kept {
            spoken.push_str(", ");
            spoken.push_str(text);
        }
        let project = with_project.then(|| session.project.name());
        if let Some(project) = &project {
            spoken.push_str(", in ");
            spoken.push_str(project);
        }
        let running = session.elsewhere.running;
        let (place, place_label) = if session.elsewhere.is_in_background {
            ("runs in the background", "In background")
        } else {
            ("open in another program", "Open elsewhere")
        };
        if running.is_some() {
            spoken.push_str(", ");
            spoken.push_str(place);
        }
        let hint = if running.is_some() {
            format!("{} ({agent_name}, {state}, {place})", session.title)
        } else {
            format!("{} ({agent_name}, {state})", session.title)
        };
        let hint = SharedString::from(hint);

        let title = match &self.rename {
            Some(rename) if rename.target == RenameTarget::Session(conversation) => {
                self.render_rename(&rename.editor, cx)
            }
            _ => h_flex()
                .id(("agent-session-title", index))
                .min_w_0()
                .gap_2()
                .child(
                    Label::new(session.title.clone())
                        .color(if session.archived {
                            Color::Muted
                        } else {
                            Color::Default
                        })
                        .single_line()
                        .truncate(),
                )
                .when_some(project, |this, project| {
                    this.child(
                        Label::new(project)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .single_line(),
                    )
                })
                .tooltip(Tooltip::text(hint))
                .into_any_element(),
        };

        let details = h_flex()
            .flex_none()
            .gap_2()
            .when(!jobs.is_empty(), |this| {
                this.child(
                    h_flex()
                        .id(("agent-session-jobs", index))
                        .debug_selector(move || format!("agent-session-jobs-{index}"))
                        .gap_1()
                        .child(
                            Icon::new(IconName::Clock)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .children(goes_on_at.map(|time| {
                            Label::new(time)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .single_line()
                        }))
                        .tooltip(Tooltip::text(jobs_text(&jobs))),
                )
            })
            .when(!kept.is_empty(), |this| {
                this.child(
                    div()
                        .id(("agent-session-kept", index))
                        .debug_selector(move || format!("agent-session-kept-{index}"))
                        .child(
                            Icon::new(KEEP_RUNNING_ICON)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .tooltip(Tooltip::text(kept.join("\n"))),
                )
            })
            .when(running.is_some(), |this| {
                this.child(
                    Label::new(place_label)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .single_line(),
                )
            })
            .when_some(cost, |this, cost| {
                let source = cost_source_text(&session.extras.costs, &agent_name);
                this.child(
                    div()
                        .id(("agent-session-cost", index))
                        .child(Label::new(cost).size(LabelSize::Small).color(Color::Muted))
                        .tooltip(Tooltip::text(source)),
                )
            })
            .when_some(lines, |this, lines| {
                this.child(
                    DiffStat::new(
                        ("agent-session-lines", index),
                        lines.added as usize,
                        lines.removed as usize,
                    )
                    .tooltip("Lines changed since the session began"),
                )
            })
            .child(Label::new(time).size(LabelSize::Small).color(Color::Muted));

        Some(
            tree_row(ListItem::new(("agent-session-row", index)), 1, cx)
                .aria_role(Role::TreeItem)
                .aria_label(spoken)
                .start_slot(state_icon(index, status, icon, cx))
                .child(title)
                .end_slot(details),
        )
    }

    fn render_rename(&self, editor: &Entity<Editor>, cx: &App) -> AnyElement {
        field_shape(h_flex(), true, cx)
            .flex_1()
            .min_w_0()
            .px_1()
            .child(div().flex_1().min_w_0().child(editor.clone()))
            .into_any_element()
    }

    fn render_section(&self, index: usize, section: &Section, cx: &App) -> ListItem {
        let expanded = self.is_narrowed(cx) || !self.collapsed.contains(section);
        let item = tree_row(ListItem::new(("agent-session-row", index)), 0, cx)
            .toggle(Some(expanded))
            .aria_role(Role::TreeItem);
        let icon = |name: IconName| Icon::new(name).size(IconSize::Small).color(Color::Muted);
        let label = |text: SharedString| Label::new(text).single_line().truncate();
        match section {
            Section::Pinned => item
                .aria_label("Pinned")
                .start_slot(icon(IconName::Pin))
                .child(label("Pinned".into())),
            Section::State(status) => item
                .aria_label(status.label())
                .child(label(status.label().into())),
            Section::Group(group) => {
                let name = self
                    .list
                    .read(cx)
                    .groups
                    .iter()
                    .find(|(id, _)| id == group)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_default();
                let title = match &self.rename {
                    Some(rename) if rename.target == RenameTarget::Group(*group) => {
                        self.render_rename(&rename.editor, cx)
                    }
                    _ => label(name.clone()).into_any_element(),
                };
                item.aria_label(format!("Group {name}"))
                    .start_slot(icon(IconName::Folder))
                    .child(title)
            }
            Section::Project(project) => {
                let facts = self.list.read(cx).facts(project);
                let branch = facts.and_then(|facts| facts.branch.clone());
                let is_missing = facts.is_some_and(|facts| facts.is_missing);
                let is_current = self.current_key(cx).as_ref() == Some(project);
                let name = project.name();
                let mut spoken = format!("Project {name}");
                if let Some(branch) = &branch {
                    spoken.push_str(&format!(", branch {branch}"));
                }
                let note = if is_current {
                    Some(("Opened as project", Color::Muted))
                } else if is_missing {
                    Some(("Folder not found", Color::Warning))
                } else {
                    None
                };
                if let Some((note, _)) = note {
                    spoken.push_str(&format!(", {note}"));
                }
                item.aria_label(spoken)
                    .start_slot(icon(if is_current {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    }))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_x_2()
                            // That the project is open is said only when the words fit whole: they
                            // go into a second line otherwise, which is not shown. The open folder
                            // marks the row all the same.
                            .when(is_current, |this| {
                                this.flex_wrap()
                                    .h(rems(1.25))
                                    .line_height(rems(1.25))
                                    .overflow_hidden()
                            })
                            // The note gives way first: the name is what the row is for.
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .max_w_full()
                                    .child(label(match branch {
                                        Some(branch) => format!("{name} [{branch}]").into(),
                                        None => name.into(),
                                    })),
                            )
                            .when_some(note, |this, (note, color)| {
                                this.child(
                                    Label::new(note)
                                        .size(LabelSize::Small)
                                        .color(color)
                                        .single_line()
                                        .when(!is_current, |label| label.truncate()),
                                )
                            }),
                    )
            }
        }
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.rows.get(index)?;
        let is_selected = self.selected.as_ref().is_some_and(|id| row.is(id));
        let (item, is_marked) = match row {
            Row::Section(section) => (self.render_section(index, section, cx), false),
            Row::Session {
                conversation,
                with_project,
            } => (
                self.render_session(index, *conversation, *with_project, cx)?,
                self.marked.contains(conversation),
            ),
            Row::ShowMore { hidden, .. } => (
                tree_row(ListItem::new(("agent-session-row", index)), 1, cx)
                    .aria_role(Role::TreeItem)
                    .aria_label(match hidden {
                        1 => "Show more, 1 session is not shown".to_string(),
                        hidden => format!("Show more, {hidden} sessions are not shown"),
                    })
                    .child(Label::new("Show more…").color(Color::Muted)),
                false,
            ),
        };
        Some(
            item.spacing(ListItemSpacing::Dense)
                // All rows of the list are equally high.
                .height(Metrics::get(cx).row_height.rems())
                .toggle_state(is_selected || is_marked)
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.click_row(index, event.modifiers(), window, cx);
                }))
                .on_secondary_mouse_down(cx.listener(
                    move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.right_click_row(index, event, window, cx);
                    },
                ))
                .into_any_element(),
        )
    }

    fn empty_sentence(&self, cx: &App) -> SharedString {
        let query = self.search_editor.read(cx).text(cx);
        if !query.trim().is_empty() {
            format!("No session or project matches “{}”.", query.trim()).into()
        } else if self.status_filter.is_some() {
            "No session is in this state.".into()
        } else if self.list.read(cx).options().scope == Scope::Archived {
            "No session is archived.".into()
        } else {
            "The sessions of your projects appear here.".into()
        }
    }
}

/// The name of the window and the counters, in the room that the actions leave them. Each counter
/// to measure comes with whether it counts nothing.
fn title_with_counters(
    measured: [(AnyElement, bool); 3],
    counters: [AnyElement; 3],
) -> impl IntoElement {
    container_query(move |room, window, cx| {
        let metrics = Metrics::get(cx);
        let title_gap = metrics.action_gap.scaled(cx);
        let counter_gap = metrics.row_icon_gap.scaled(cx);
        let title = || {
            Label::new("Agent Sessions")
                .size(metrics.bar_label_size())
                .weight(FontWeight::SEMIBOLD)
                .truncate()
        };
        let natural = gpui::size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let title_width = title()
            .into_any_element()
            .layout_as_root(natural, window, cx)
            .width;
        let measured = measured.map(|(mut counter, is_zero)| {
            (counter.layout_as_root(natural, window, cx).width, is_zero)
        });
        let shown = fitting_counters(room.width, title_width, title_gap, counter_gap, measured);
        h_flex()
            .debug_selector(|| "agent-sessions-title-row".into())
            .size_full()
            .gap(title_gap)
            .child(
                div()
                    .debug_selector(|| "agent-sessions-title".into())
                    .min_w_0()
                    .child(title()),
            )
            .child(
                h_flex().flex_none().gap(counter_gap).children(
                    counters
                        .into_iter()
                        .zip(shown)
                        .enumerate()
                        .filter(|(_, (_, is_shown))| *is_shown)
                        .map(|(index, (counter, _))| {
                            div()
                                .debug_selector(move || format!("agent-sessions-counter-{index}"))
                                .child(counter)
                        }),
                ),
            )
    })
}

/// Which counters stand beside the name in `room`. A count of 0 gives way first, the last one
/// first. Then the name gets shorter. A number is shown whole or not at all.
pub(crate) fn fitting_counters(
    room: Pixels,
    title: Pixels,
    title_gap: Pixels,
    counter_gap: Pixels,
    counters: [(Pixels, bool); 3],
) -> [bool; 3] {
    let width_of = |shown: [bool; 3]| {
        counters
            .iter()
            .zip(shown)
            .filter(|(_, is_shown)| *is_shown)
            .map(|((width, _), _)| *width)
            .reduce(|total, width| total + counter_gap + width)
            .unwrap_or_default()
    };
    let mut shown = [true; 3];
    for (index, (_, is_zero)) in counters.iter().enumerate().rev() {
        if *is_zero
            && title + title_gap + width_of(shown) > room
            && let Some(is_shown) = shown.get_mut(index)
        {
            *is_shown = false;
        }
    }
    for index in (0..counters.len()).rev() {
        if width_of(shown) > room
            && let Some(is_shown) = shown.get_mut(index)
        {
            *is_shown = false;
        }
    }
    shown
}

fn shown_session(workspace: &Workspace, cx: &App) -> Option<SessionConversation> {
    let tab = workspace.active_item(cx)?.downcast::<AgentSessionTab>()?;
    Some(tab.read(cx).session())
}

/// What the agent will do by itself, and when.
fn jobs_text(jobs: &[ScheduledJob]) -> String {
    let now = feather_schedules::now();
    let (pauses, jobs) = jobs
        .iter()
        .partition::<Vec<_>, _>(|job| job.is_limit_reset());
    let heading = (!jobs.is_empty()).then(|| "Waits for its next scheduled run:".to_owned());
    pauses
        .into_iter()
        .map(|pause| pause.label(now))
        .chain(heading)
        .chain(jobs.into_iter().map(|job| job.details(now)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The icon of the agent, or what its session does.
fn state_icon(index: usize, status: Status, icon: Icon, cx: &App) -> AnyElement {
    let icon = icon.size(IconSize::Small).color(Color::Muted);
    let content = match status {
        Status::Working => working_dots(index, cx).into_any_element(),
        Status::NeedsInput => Icon::new(IconName::Warning)
            .size(IconSize::Small)
            .color(Color::Warning)
            .into_any_element(),
        Status::Done => IconWithIndicator::new(icon, Some(Indicator::dot().color(Color::Accent)))
            .indicator_border_color(Some(cx.theme().colors().panel_background))
            .into_any_element(),
        Status::Idle => icon.into_any_element(),
    };
    h_flex()
        .flex_none()
        .w(rems_from_px(16_f32))
        .justify_center()
        .child(content)
        .into_any_element()
}

/// Three dots, one of them lit, in turn.
fn working_dots(index: usize, cx: &App) -> impl IntoElement {
    let color = Color::Accent.color(cx);
    h_flex().gap_0p5().children((0..3usize).map(move |dot| {
        div()
            .size(rems_from_px(3_f32))
            .rounded_full()
            .bg(color)
            .with_animation(
                ("agent-session-working", index * 3 + dot),
                Animation::new(Duration::from_secs(1))
                    .repeat()
                    .with_steps(3),
                move |this, delta| {
                    let lit = ((delta * 3.) as usize).min(2);
                    this.opacity(if lit == dot { 1. } else { 0.35 })
                },
            )
    }))
}

impl Render for AgentSessionsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.rows.is_empty() {
            empty_state(self.empty_sentence(cx)).into_any_element()
        } else {
            let list = uniform_list(
                "agent-session-rows",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|index| this.render_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .px(tree_side_padding(cx))
            .py_1()
            .track_scroll(&self.scroll_handle);
            div()
                .id("agent-session-tree")
                .role(Role::Tree)
                .aria_label("Agent sessions")
                .flex_1()
                .min_h_0()
                .size_full()
                .child(list)
                .vertical_scrollbar_for(&self.scroll_handle, window, cx)
                .into_any_element()
        };
        let search = self.is_searching.then(|| {
            let is_focused = self.search_editor.focus_handle(cx).is_focused(window);
            h_flex()
                .flex_none()
                .px(Metrics::get(cx).panel_toolbar_inset_x.rems())
                .pb(Metrics::get(cx).panel_toolbar_inset_y.rems())
                .child(filter_field(&self.search_editor, is_focused, cx))
        });
        let header = self.render_header(cx);
        let toolbar = self.render_toolbar(window, cx);

        v_flex()
            .id("agent-sessions-panel")
            .size_full()
            .overflow_hidden()
            .key_context(self.dispatch_context(window, cx))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::open_menu))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::select_child))
            .on_action(cx.listener(Self::select_parent))
            .on_action(cx.listener(|this, _: &RenameSelected, window, cx| {
                this.rename_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteSelected, window, cx| {
                this.ask_to_delete(this.targets(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePinned, _, cx| {
                this.toggle_pinned(this.targets(), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleUnread, _, cx| {
                this.toggle_unread(this.targets(), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleKeepRunning, _, cx| {
                this.toggle_keep_running(this.targets(), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleArchived, window, cx| {
                this.toggle_archived(this.targets(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopySessionId, _, cx| {
                if let Some(conversation) = this.selected_session() {
                    this.copy_session_id(conversation, cx);
                }
            }))
            // A right click beside the rows is not one on the last selected row.
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(toolbar)
            .children(search)
            .child(content)
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl Focusable for AgentSessionsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for AgentSessionsPanel {}

impl Panel for AgentSessionsPanel {
    fn persistent_name() -> &'static str {
        "Agent Sessions Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match AgentSettings::get_global(cx).sidebar_side() {
            SidebarSide::Left => DockPosition::Left,
            SidebarSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position != DockPosition::Bottom
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            let position = match position {
                DockPosition::Left => SidebarDockPosition::Left,
                DockPosition::Right | DockPosition::Bottom => SidebarDockPosition::Right,
            };
            settings
                .agent
                .get_or_insert_default()
                .set_threads_sidebar_position(Some(position));
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        AgentSettings::get_global(cx).threads_sidebar.default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        let settings = AgentSettings::get_global(cx);
        (settings.enabled(cx) && settings.button).then_some(IconName::Thread)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Agent Sessions")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        let panel = cx.entity();
        let window_id = window.window_handle().window_id();
        self.list.update(cx, |list, cx| {
            list.set_shown(&panel, window_id, active, cx);
        });
        if !active {
            self.age_task = Task::ready(());
            return;
        }
        self.note_current_project(cx);
        self.list.update(cx, |list, cx| {
            list.load_recent(cx);
            list.load_facts(cx);
        });
        self.rebuild_rows(cx);
        self.age_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGE_INTERVAL).await;
                if this.update(cx, |_, cx| cx.notify()).log_err().is_none() {
                    break;
                }
            }
        });
    }

    fn activation_priority(&self) -> u32 {
        ACTIVATION_PRIORITY
    }

    fn enabled(&self, cx: &App) -> bool {
        AgentSettings::get_global(cx).enabled(cx)
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.agent.get_or_insert_default().button = Some(false);
        }))
    }
}

pub(crate) async fn load(
    workspace: WeakEntity<Workspace>,
    mut cx: AsyncWindowContext,
) -> anyhow::Result<()> {
    workspace.update_in(&mut cx, |workspace, window, cx| {
        let panel = AgentSessionsPanel::new(workspace, window, cx);
        workspace.add_panel(panel, window, cx);
    })
}
