//! The "Breakpoints" dialog: every breakpoint of the project and of the session, with its
//! properties. A change counts at once, as in JetBrains IDEs, and there is nothing to cancel.

use std::{path::Path, sync::Arc};

use dap::{Capabilities, adapters::DebugAdapterName};
use db::kvp::KeyValueStore;
use editor::{Editor, EditorEvent};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel,
    ScrollHandle, SharedString, Subscription, Task, WeakEntity, Window,
};
use project::{
    Project,
    debugger::{
        breakpoint_store::{
            BreakpointEditAction, BreakpointState, FunctionBreakpointEntry, SourceBreakpoint,
        },
        session::Session,
    },
};
use ui::{
    Checkbox, ListItem, Modal, ModalFooter, ModalHeader, TintColor, ToggleState, Tooltip,
    prelude::*,
};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};
use zed_actions::{ToggleEnableBreakpoint, UnsetBreakpoint};

use crate::{
    BreakpointSupport, FocusProperties, UNSUPPORTED_BY_ADAPTER, function_breakpoints, open_source,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BreakpointId {
    Line { path: Arc<Path>, row: u32 },
    Function(String),
    Exception(String),
    Data(String),
}

/// One breakpoint as the list shows it.
#[derive(Clone, Debug)]
struct Entry {
    id: BreakpointId,
    group: SharedString,
    label: SharedString,
    enabled: bool,
    temporary: bool,
    condition: Option<String>,
    hit_condition: Option<String>,
    log_message: Option<String>,
}

pub struct BreakpointsDialog {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    session: Option<Entity<Session>>,
    /// Where the function breakpoints of this workspace are kept.
    function_breakpoints_key: Option<String>,
    selected: Option<BreakpointId>,
    groups_by_file: bool,
    condition: Entity<Editor>,
    hit_condition: Entity<Editor>,
    log_message: Entity<Editor>,
    function_name: Entity<Editor>,
    /// The breakpoint whose values the fields hold, with those values as they were loaded.
    loaded: Option<Entry>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    /// The body of the dialog gets smaller than its content only with a handle of its own.
    body_scroll_handle: ScrollHandle,
    _removal: Task<()>,
    _subscriptions: Vec<Subscription>,
}

fn non_empty(editor: &Entity<Editor>, cx: &App) -> Option<String> {
    let text = editor.read(cx).text(cx);
    (!text.trim().is_empty()).then_some(text)
}

impl BreakpointsDialog {
    /// `function_breakpoints_key` is [`function_breakpoints::key`] of the workspace.
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        function_breakpoints_key: Option<String>,
        session: Option<Entity<Session>>,
        initial: Option<BreakpointId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = session.filter(|session| !session.read(cx).is_terminated());
        let field = |placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_string();
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text(&placeholder, window, cx);
                editor
            })
        };
        let condition = field("Stop only when this is true", window, cx);
        let hit_condition = field("How many hits to pass over", window, cx);
        let log_message = field("{expression} is evaluated", window, cx);
        let function_name = field("Name of a function", window, cx);

        let breakpoint_store = project.read(cx).breakpoint_store();
        let mut subscriptions = vec![cx.observe(&breakpoint_store, |_, _, cx| cx.notify())];
        if let Some(session) = &session {
            subscriptions.push(cx.observe(session, |_, _, cx| cx.notify()));
        }
        for editor in [&condition, &hit_condition, &log_message] {
            subscriptions.push(cx.subscribe(editor, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    this.apply_fields(cx);
                }
            }));
        }

        let mut this = Self {
            project,
            workspace,
            session,
            function_breakpoints_key,
            selected: None,
            groups_by_file: false,
            condition,
            hit_condition,
            log_message,
            function_name,
            loaded: None,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            body_scroll_handle: ScrollHandle::new(),
            _removal: Task::ready(()),
            _subscriptions: subscriptions,
        };
        let entries = this.entries(cx);
        let initial = initial
            .filter(|initial| entries.iter().any(|entry| entry.id == *initial))
            .or_else(|| entries.first().map(|entry| entry.id.clone()));
        this.select(initial, window, cx);
        this
    }

    pub fn selected(&self) -> Option<&BreakpointId> {
        self.selected.as_ref()
    }

    pub fn condition_field(&self) -> &Entity<Editor> {
        &self.condition
    }

    pub fn log_message_field(&self) -> &Entity<Editor> {
        &self.log_message
    }

    pub fn function_name_field(&self) -> &Entity<Editor> {
        &self.function_name
    }

    fn capabilities(&self, cx: &App) -> Option<Capabilities> {
        self.session
            .as_ref()
            .map(|session| session.read(cx).capabilities().clone())
    }

    fn support(&self, cx: &App) -> BreakpointSupport {
        BreakpointSupport::of(self.capabilities(cx).as_ref())
    }

    fn line_label(&self, breakpoint: &SourceBreakpoint, cx: &App) -> (SharedString, SharedString) {
        let project = self.project.read(cx);
        let relative = project
            .worktree_store()
            .read(cx)
            .find_worktree(&breakpoint.path, cx)
            .map(|(_, path)| path.as_unix_str().to_string())
            .unwrap_or_else(|| breakpoint.path.display().to_string());
        let name = breakpoint
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| relative.clone());
        (
            format!("{name}:{}", breakpoint.row + 1).into(),
            relative.into(),
        )
    }

    /// All breakpoints in the order of the list.
    fn entries(&self, cx: &App) -> Vec<Entry> {
        let mut entries = Vec::new();
        let store = self.project.read(cx).breakpoint_store();
        let store = store.read(cx);
        for (_, mut breakpoints) in store.all_source_breakpoints(cx) {
            breakpoints.sort_by_key(|breakpoint| breakpoint.row);
            for breakpoint in breakpoints {
                let (label, file) = self.line_label(&breakpoint, cx);
                let group = if self.groups_by_file {
                    file
                } else {
                    "Line Breakpoints".into()
                };
                entries.push(Entry {
                    id: BreakpointId::Line {
                        path: breakpoint.path,
                        row: breakpoint.row,
                    },
                    group,
                    label,
                    enabled: breakpoint.state.is_enabled(),
                    temporary: breakpoint.state.is_temporary(),
                    condition: breakpoint.condition.as_deref().map(str::to_string),
                    hit_condition: breakpoint.hit_condition.as_deref().map(str::to_string),
                    log_message: breakpoint.message.as_deref().map(str::to_string),
                });
            }
        }
        for function in store.function_breakpoints() {
            entries.push(Entry {
                id: BreakpointId::Function(function.name.clone()),
                group: "Function Breakpoints".into(),
                label: function.name.clone().into(),
                enabled: function.enabled,
                temporary: false,
                condition: function.condition.clone(),
                hit_condition: function.hit_condition.clone(),
                log_message: None,
            });
        }
        if let Some(session) = &self.session {
            let session = session.read(cx);
            for (filter, is_enabled) in session.exception_breakpoints() {
                entries.push(Entry {
                    id: BreakpointId::Exception(filter.filter.clone()),
                    group: "Exception Breakpoints".into(),
                    label: filter.label.clone().into(),
                    enabled: *is_enabled,
                    temporary: false,
                    condition: None,
                    hit_condition: None,
                    log_message: None,
                });
            }
            for data in session.data_breakpoints() {
                entries.push(Entry {
                    id: BreakpointId::Data(data.dap.data_id.clone()),
                    group: "Data Breakpoints".into(),
                    label: data.context.human_readable_label().into(),
                    enabled: data.is_enabled,
                    temporary: false,
                    condition: data.dap.condition.clone(),
                    hit_condition: data.dap.hit_condition.clone(),
                    log_message: None,
                });
            }
        }
        entries
    }

    fn entry(&self, id: &BreakpointId, cx: &App) -> Option<Entry> {
        self.entries(cx).into_iter().find(|entry| entry.id == *id)
    }

    /// The group and the label of every breakpoint, with a mark for those that are off.
    #[cfg(any(test, feature = "test-support"))]
    pub fn visible_rows(&self, cx: &App) -> Vec<String> {
        self.entries(cx)
            .into_iter()
            .map(|entry| {
                let mark = if entry.enabled { "x" } else { " " };
                format!("{} [{mark}] {}", entry.group, entry.label)
            })
            .collect()
    }

    pub fn select(
        &mut self,
        id: Option<BreakpointId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_fields(cx);
        self.selected = id;
        self.load_fields(window, cx);
        cx.notify();
    }

    fn load_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self.selected.as_ref().and_then(|id| self.entry(id, cx));
        let support = self.support(cx);
        let is_exception = entry
            .as_ref()
            .is_some_and(|entry| matches!(entry.id, BreakpointId::Exception(_)));
        let values = [
            (
                self.condition.clone(),
                entry.as_ref().and_then(|entry| entry.condition.clone()),
                support.condition,
            ),
            (
                self.hit_condition.clone(),
                entry.as_ref().and_then(|entry| entry.hit_condition.clone()),
                support.hit_condition,
            ),
            (
                self.log_message.clone(),
                entry.as_ref().and_then(|entry| entry.log_message.clone()),
                support.log_message,
            ),
        ];
        for (editor, value, is_supported) in values {
            editor.update(cx, |editor, cx| {
                editor.set_text(value.unwrap_or_default(), window, cx);
                editor.set_read_only(!is_supported || is_exception);
            });
        }
        self.loaded = entry;
    }

    /// Keeps what was typed into the fields.
    pub fn apply_fields(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        // What is gone or was changed elsewhere is left as it is.
        let Some(current) = self.entry(&loaded.id, cx) else {
            return;
        };
        let condition = non_empty(&self.condition, cx);
        let hit_condition = non_empty(&self.hit_condition, cx);
        let log_message = non_empty(&self.log_message, cx);
        if condition == loaded.condition
            && hit_condition == loaded.hit_condition
            && log_message == loaded.log_message
        {
            return;
        }
        let updated = Entry {
            condition,
            hit_condition,
            log_message,
            ..current
        };
        self.loaded = Some(updated.clone());
        self.write(updated, cx);
    }

    fn write(&mut self, entry: Entry, cx: &mut Context<Self>) {
        match &entry.id {
            BreakpointId::Line { path, row } => {
                let store = self.project.read(cx).breakpoint_store();
                store.update(cx, |store, cx| {
                    let Some((buffer, breakpoint)) = store.breakpoint_at_row(path, *row, cx) else {
                        return;
                    };
                    let mut properties = breakpoint.bp.clone();
                    properties.state = BreakpointState::new(entry.enabled, entry.temporary);
                    properties.condition = entry.condition.as_deref().map(Into::into);
                    properties.hit_condition = entry.hit_condition.as_deref().map(Into::into);
                    properties.message = entry.log_message.as_deref().map(Into::into);
                    store.toggle_breakpoint(
                        buffer,
                        breakpoint,
                        BreakpointEditAction::Set(properties),
                        cx,
                    );
                });
            }
            BreakpointId::Function(name) => {
                let mut functions = self.function_breakpoints(cx);
                if let Some(function) = functions.iter_mut().find(|other| other.name == *name) {
                    function.enabled = entry.enabled;
                    function.condition = entry.condition.clone();
                    function.hit_condition = entry.hit_condition.clone();
                    self.set_function_breakpoints(functions, cx);
                }
            }
            BreakpointId::Exception(filter) => {
                if let Some(session) = self.session.clone()
                    && self
                        .entry(&entry.id, cx)
                        .is_some_and(|current| current.enabled != entry.enabled)
                {
                    session.update(cx, |session, cx| {
                        session.toggle_exception_breakpoint(filter, cx);
                        cx.notify();
                    });
                    self.keep_exception_breakpoints(&session, cx);
                }
            }
            BreakpointId::Data(data_id) => {
                if let Some(session) = self.session.clone() {
                    let is_enabled = self.entry(&entry.id, cx).map(|current| current.enabled);
                    session.update(cx, |session, cx| {
                        if is_enabled.is_some_and(|enabled| enabled != entry.enabled) {
                            session.toggle_data_breakpoint(data_id, cx);
                        }
                        session.set_data_breakpoint(
                            data_id,
                            entry.condition.clone(),
                            entry.hit_condition.clone(),
                            cx,
                        );
                    });
                }
            }
        }
        cx.notify();
    }

    /// Exception breakpoints are remembered for the next session of the same adapter.
    fn keep_exception_breakpoints(&self, session: &Entity<Session>, cx: &mut Context<Self>) {
        let adapter: DebugAdapterName = session.read(cx).adapter();
        let dap_store = self.project.read(cx).dap_store();
        let options = dap_store.update(cx, |dap_store, cx| {
            dap_store.sync_adapter_options(session, cx)
        });
        let Some(value) = serde_json::to_string(options.as_ref()).log_err() else {
            return;
        };
        // The key of the breakpoint list of `debugger_ui`.
        let key = format!("debug_adapter_`{}`_persistence", adapter.0);
        let key_value_store = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            key_value_store.write_kvp(key, value).await.log_err();
        })
        .detach();
    }

    fn function_breakpoints(&self, cx: &App) -> Vec<FunctionBreakpointEntry> {
        self.project
            .read(cx)
            .breakpoint_store()
            .read(cx)
            .function_breakpoints()
            .to_vec()
    }

    fn set_function_breakpoints(&self, functions: Vec<FunctionBreakpointEntry>, cx: &mut App) {
        let store = self.project.read(cx).breakpoint_store();
        function_breakpoints::set(&store, self.function_breakpoints_key.clone(), functions, cx);
    }

    pub fn add_function_breakpoint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.support(cx).function_breakpoints {
            return;
        }
        let name = self.function_name.read(cx).text(cx).trim().to_string();
        if name.is_empty() {
            self.function_name.focus_handle(cx).focus(window, cx);
            return;
        }
        let mut functions = self.function_breakpoints(cx);
        if !functions.iter().any(|function| function.name == name) {
            functions.push(FunctionBreakpointEntry {
                name: name.clone(),
                condition: None,
                hit_condition: None,
                enabled: true,
            });
            self.set_function_breakpoints(functions, cx);
        }
        self.function_name
            .update(cx, |editor, cx| editor.clear(window, cx));
        self.select(Some(BreakpointId::Function(name)), window, cx);
    }

    pub fn set_enabled(&mut self, id: &BreakpointId, enabled: bool, cx: &mut Context<Self>) {
        self.apply_fields(cx);
        let Some(mut entry) = self.entry(id, cx) else {
            return;
        };
        entry.enabled = enabled;
        self.write(entry.clone(), cx);
        if self.selected.as_ref() == Some(id) {
            self.loaded = Some(entry);
        }
    }

    fn set_temporary(&mut self, temporary: bool, cx: &mut Context<Self>) {
        self.apply_fields(cx);
        let Some(mut entry) = self.loaded.clone() else {
            return;
        };
        entry.temporary = temporary;
        self.loaded = Some(entry.clone());
        self.write(entry, cx);
    }

    /// With a log message the program writes it and goes on; without one it stops.
    fn set_log_and_continue(&mut self, logs: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(label) = self.loaded.as_ref().map(|entry| entry.label.clone()) else {
            return;
        };
        self.log_message.update(cx, |editor, cx| {
            let text = if logs {
                format!("Breakpoint reached at {label}")
            } else {
                String::new()
            };
            editor.set_text(text, window, cx);
        });
        self.apply_fields(cx);
    }

    pub fn remove_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_fields(cx);
        let Some(entry) = self.selected.as_ref().and_then(|id| self.entry(id, cx)) else {
            return;
        };
        if matches!(entry.id, BreakpointId::Exception(_)) {
            return;
        }
        let lost = [
            entry.condition.as_ref().map(|_| "condition"),
            entry.hit_condition.as_ref().map(|_| "hit count"),
            entry.log_message.as_ref().map(|_| "log message"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if lost.is_empty() {
            self.remove(&entry.id, window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the breakpoint “{}”?", entry.label),
            Some(&format!("Its {} will be lost.", lost.join(" and "))),
            &["Remove", "Cancel"],
            cx,
        );
        self._removal = cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.remove(&entry.id, window, cx))
                    .log_err();
            }
        });
    }

    fn remove(&mut self, id: &BreakpointId, window: &mut Window, cx: &mut Context<Self>) {
        let position = self.entries(cx).iter().position(|entry| entry.id == *id);
        // The fields belong to what goes away.
        self.loaded = None;
        match id {
            BreakpointId::Line { path, row } => {
                let store = self.project.read(cx).breakpoint_store();
                store.update(cx, |store, cx| {
                    if let Some((buffer, breakpoint)) = store.breakpoint_at_row(path, *row, cx) {
                        store.toggle_breakpoint(
                            buffer,
                            breakpoint,
                            BreakpointEditAction::Toggle,
                            cx,
                        );
                    }
                });
            }
            BreakpointId::Function(name) => {
                let mut functions = self.function_breakpoints(cx);
                functions.retain(|function| function.name != *name);
                self.set_function_breakpoints(functions, cx);
            }
            BreakpointId::Data(data_id) => {
                if let Some(session) = &self.session {
                    session.update(cx, |session, cx| {
                        session.remove_data_breakpoint(data_id, cx);
                    });
                }
            }
            BreakpointId::Exception(_) => {}
        }
        let entries = self.entries(cx);
        let next = position
            .and_then(|position| entries.get(position.min(entries.len().saturating_sub(1))))
            .map(|entry| entry.id.clone());
        self.selected = next;
        self.load_fields(window, cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.entries(cx);
        if entries.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| entries.iter().position(|entry| entry.id == *id));
        let next = match (current, forward) {
            (Some(index), true) => (index + 1) % entries.len(),
            (Some(index), false) => (index + entries.len() - 1) % entries.len(),
            (None, _) => 0,
        };
        let id = entries.get(next).map(|entry| entry.id.clone());
        self.select(id, window, cx);
    }

    /// Opens the line of the selected breakpoint and closes the dialog.
    pub fn go_to_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_fields(cx);
        let Some(BreakpointId::Line { path, row }) = self.selected.clone() else {
            return;
        };
        let workspace = self.workspace.clone();
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_source(workspace, path, row, window, cx).detach_and_log_err(cx);
                })
                .log_err();
        });
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        self.apply_fields(cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn focus_properties(
        &mut self,
        _: &FocusProperties,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.condition.focus_handle(cx).focus(window, cx);
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entries = self.entries(cx);
        let mut group = None;
        let mut rows = Vec::new();
        for (index, entry) in entries.into_iter().enumerate() {
            if group.as_ref() != Some(&entry.group) {
                group = Some(entry.group.clone());
                rows.push(
                    div()
                        .px_2()
                        .pt_2()
                        .child(
                            Label::new(entry.group)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .into_any_element(),
                );
            }
            let id = entry.id.clone();
            let toggled_id = entry.id.clone();
            rows.push(
                ListItem::new(("breakpoint", index))
                    .aria_label(entry.label.clone())
                    .toggle_state(self.selected.as_ref() == Some(&entry.id))
                    .start_slot(
                        Checkbox::new(
                            ("breakpoint-enabled", index),
                            ToggleState::from(entry.enabled),
                        )
                        .on_click(cx.listener(
                            move |this, state: &ToggleState, _, cx| {
                                this.set_enabled(&toggled_id, state.selected(), cx);
                            },
                        )),
                    )
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            this.select(Some(id.clone()), window, cx);
                            if event.click_count() > 1 {
                                this.go_to_source(window, cx);
                            }
                        }),
                    )
                    .child(Label::new(entry.label).single_line().truncate())
                    .into_any_element(),
            );
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .p_2()
                    .child(Label::new("No breakpoints").color(Color::Muted))
                    .into_any_element(),
            );
        }
        v_flex()
            .id("breakpoint-dialog-list")
            .key_context("BreakpointList FeatherBreakpointList")
            .track_focus(&self.focus_handle)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, window, cx| this.step(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.step(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.go_to_source(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleEnableBreakpoint, _, cx| {
                if let Some(id) = this.selected.clone()
                    && let Some(entry) = this.entry(&id, cx)
                {
                    this.set_enabled(&id, !entry.enabled, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &UnsetBreakpoint, window, cx| {
                    this.remove_selected(window, cx)
                }),
            )
            .on_action(cx.listener(Self::focus_properties))
            .children(rows)
    }

    fn render_field(
        &self,
        label: &'static str,
        editor: &Entity<Editor>,
        is_supported: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        v_flex()
            .gap_1()
            .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().editor_background)
                    .child(editor.clone()),
            )
            .when(!is_supported, |this| {
                this.child(
                    Label::new(UNSUPPORTED_BY_ADAPTER)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
    }

    fn render_properties(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.selected.as_ref().and_then(|id| self.entry(id, cx)) else {
            return div()
                .p_3()
                .child(Label::new("Select a breakpoint.").color(Color::Muted))
                .into_any_element();
        };
        let support = self.support(cx);
        let is_line = matches!(entry.id, BreakpointId::Line { .. });
        let is_exception = matches!(entry.id, BreakpointId::Exception(_));
        let id = entry.id.clone();
        v_flex()
            .p_3()
            .gap_2()
            .child(Label::new(entry.label.clone()))
            .child(
                Checkbox::new("selected-enabled", ToggleState::from(entry.enabled))
                    .label("Enabled")
                    .on_click(cx.listener(move |this, state: &ToggleState, _, cx| {
                        this.set_enabled(&id, state.selected(), cx);
                    })),
            )
            .when(!is_exception, |this| {
                this.child(self.render_field("Condition", &self.condition, support.condition, cx))
                    .child(self.render_field(
                        "Hit count",
                        &self.hit_condition,
                        support.hit_condition,
                        cx,
                    ))
            })
            .when(is_line, |this| {
                this.child(self.render_field(
                    "Log message",
                    &self.log_message,
                    support.log_message,
                    cx,
                ))
                .child(
                    Checkbox::new(
                        "selected-log-and-continue",
                        ToggleState::from(entry.log_message.is_some()),
                    )
                    .label("Log and continue")
                    .disabled(!support.log_message)
                    .on_click(cx.listener(
                        |this, state: &ToggleState, window, cx| {
                            this.set_log_and_continue(state.selected(), window, cx);
                        },
                    )),
                )
                .child(
                    Checkbox::new("selected-temporary", ToggleState::from(entry.temporary))
                        .label("Remove once hit")
                        .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                            this.set_temporary(state.selected(), cx);
                        })),
                )
                .child(
                    Button::new("selected-go-to-source", "Jump to Source")
                        .for_dialog()
                        .style(ButtonStyle::Outlined)
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, window, cx| this.go_to_source(window, cx))),
                )
            })
            .when(is_exception, |this| {
                this.child(
                    Label::new("The debug adapter stops at these exceptions.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .into_any_element()
    }

    fn render_list_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let support = self.support(cx);
        let can_remove = self
            .selected
            .as_ref()
            .is_some_and(|id| !matches!(id, BreakpointId::Exception(_)));
        v_flex()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                this.add_function_breakpoint(window, cx)
                            }))
                            .child(self.function_name.clone()),
                    )
                    .child(
                        IconButton::new("add-function-breakpoint", IconName::Plus)
                            .disabled(!support.function_breakpoints)
                            .tooltip(Tooltip::text(if support.function_breakpoints {
                                "Add Function Breakpoint"
                            } else {
                                "The debug adapter of this session has no function breakpoints."
                            }))
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_function_breakpoint(window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("remove-breakpoint", IconName::Trash)
                            .disabled(!can_remove)
                            .tooltip(Tooltip::text("Remove Breakpoint"))
                            .tab_index(0isize)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.remove_selected(window, cx)),
                            ),
                    ),
            )
            .child(
                Checkbox::new("group-by-file", ToggleState::from(self.groups_by_file))
                    .label("Group by file")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.groups_by_file = state.selected();
                        cx.notify();
                    })),
            )
    }
}

impl EventEmitter<DismissEvent> for BreakpointsDialog {}

impl Focusable for BreakpointsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for BreakpointsDialog {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        self.apply_fields(cx);
        DismissDecision::Dismiss(true)
    }
}

impl Render for BreakpointsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border_variant;
        v_flex()
            .key_context("FeatherBreakpoints")
            .w(rems(46.))
            .h(rems(34.))
            .max_w(ui::modal_max_width(window))
            .max_h(ui::modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .child(
                Modal::new("breakpoints", Some(self.body_scroll_handle.clone()))
                    .header(
                        ModalHeader::new()
                            .headline("Breakpoints")
                            .show_dismiss_button(true),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .items_start()
                            .border_t_1()
                            .border_color(border)
                            .child(
                                v_flex()
                                    .h_full()
                                    .w(rems(20.))
                                    .flex_none()
                                    .border_r_1()
                                    .border_color(border)
                                    .child(self.render_list_toolbar(cx))
                                    .child(self.render_list(cx)),
                            )
                            .child(
                                div()
                                    .id("breakpoint-properties")
                                    .h_full()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_y_scroll()
                                    .child(self.render_properties(cx)),
                            ),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            Button::new("breakpoints-done", "Done")
                                .for_dialog()
                                // The default button stands out from the others.
                                .style(ButtonStyle::Tinted(TintColor::Accent))
                                .tab_index(0isize)
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                        ),
                    ),
            )
    }
}
