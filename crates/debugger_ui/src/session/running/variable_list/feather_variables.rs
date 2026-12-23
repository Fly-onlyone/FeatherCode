//! Feather: what the variables do as in JetBrains IDEs: values that a step has changed are marked,
//! watches come back in the next session, sources are opened, and long values are shown in full.

use std::{collections::HashMap, path::Path, sync::Arc};

use anyhow::Context as _;
use feather_debug::FullValueDialog;
use gpui::{
    Action, App, Context, Global, SharedString, Task, TaskExt as _, Window, WindowId, actions,
};
use ui::{ContextMenu, ContextMenuEntry, DocumentationSide, Tooltip, prelude::*};
use util::ResultExt as _;

use super::{DapEntry, EditVariable, EntryPath, ListEntry, VariableColor, VariableList};

actions!(
    variable_list,
    [
        /// Opens the line where the selected variable is declared.
        JumpToSource,
        /// Opens the line where the value of the selected variable is declared.
        JumpToTypeSource,
        /// Shows the whole value of the selected variable.
        ViewFullValue,
    ]
);

/// Values that are longer than this, or have several lines, get a button that shows them in full.
const LONG_VALUE_CHARACTERS: usize = 80;

/// The expressions that are watched, by window.
#[derive(Default)]
struct Watches(HashMap<WindowId, Vec<SharedString>>);

impl Global for Watches {}

/// Keeps a watch for the sessions of this window that start later.
pub(crate) fn remember_watch_of(window_id: WindowId, expression: SharedString, cx: &mut App) {
    let watches = cx
        .default_global::<Watches>()
        .0
        .entry(window_id)
        .or_default();
    if !watches.contains(&expression) {
        watches.push(expression);
    }
}

/// What the previous stop showed, to mark what is different now.
pub(super) struct Changes {
    window_id: WindowId,
    shown_frame: Option<String>,
    previous_frame: Option<String>,
    previous_values: HashMap<EntryPath, String>,
    has_restored_watches: bool,
}

impl Changes {
    pub(super) fn new(window: &Window) -> Self {
        Self {
            window_id: window.window_handle().window_id(),
            shown_frame: None,
            previous_frame: None,
            previous_values: HashMap::default(),
            has_restored_watches: false,
        }
    }

    pub(super) fn shows_frame(&mut self, frame_name: Option<String>) {
        self.shown_frame = frame_name;
    }

    fn is_changed(&self, path: &EntryPath, value: &str) -> bool {
        // Another function has other variables, even where they are named alike.
        self.shown_frame == self.previous_frame
            && self
                .previous_values
                .get(path)
                .is_some_and(|previous| previous != value)
    }
}

pub(super) fn set_value_entry(menu: ContextMenu, is_supported: bool) -> ContextMenu {
    if is_supported {
        menu.action("Set Value", EditVariable.boxed_clone())
    } else {
        menu.item(disabled_entry(
            "Set Value",
            "The debug adapter of this session cannot change values.",
        ))
    }
}

pub(super) fn source_entries(
    menu: ContextMenu,
    has_declaration: bool,
    has_value_source: bool,
) -> ContextMenu {
    let entry =
        |menu: ContextMenu, label: &'static str, is_known: bool, action: Box<dyn Action>| {
            if is_known {
                menu.action(label, action)
            } else {
                menu.item(disabled_entry(
                    label,
                    "The debug adapter does not say where this is declared.",
                ))
            }
        };
    let menu = entry(
        menu,
        "Jump to Source",
        has_declaration,
        JumpToSource.boxed_clone(),
    );
    entry(
        menu,
        "Jump to Type Source",
        has_value_source,
        JumpToTypeSource.boxed_clone(),
    )
}

fn disabled_entry(label: &'static str, reason: &'static str) -> ContextMenuEntry {
    ContextMenuEntry::new(label)
        .disabled(true)
        .documentation_aside(DocumentationSide::Right, move |_| {
            Label::new(reason).into_any_element()
        })
}

impl VariableList {
    pub(super) fn remember_watch(&self, expression: SharedString, cx: &mut Context<Self>) {
        remember_watch_of(self.changes.window_id, expression, cx);
    }

    pub(super) fn forget_watch(&self, expression: &SharedString, cx: &mut Context<Self>) {
        if let Some(watches) = cx
            .default_global::<Watches>()
            .0
            .get_mut(&self.changes.window_id)
        {
            watches.retain(|watch| watch != expression);
        }
    }

    /// Adds the watches of earlier sessions, once, when the first frame is shown.
    pub(super) fn restore_watches(&mut self, frame_id: u64, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.changes.has_restored_watches, true) {
            return;
        }
        let watches = cx
            .try_global::<Watches>()
            .and_then(|watches| watches.0.get(&self.changes.window_id).cloned())
            .unwrap_or_default();
        for expression in watches {
            if self.session.read(cx).watchers().contains_key(&expression) {
                continue;
            }
            self.session
                .update(cx, |session, cx| {
                    session.add_watcher(expression, frame_id, cx)
                })
                .detach_and_log_err(cx);
        }
    }

    pub(super) fn remember_values(&mut self) {
        let values = self
            .entries
            .iter()
            .filter_map(|entry| match &entry.entry {
                DapEntry::Variable(variable) => Some((entry.path.clone(), variable.value.clone())),
                DapEntry::Watcher(watcher) => Some((entry.path.clone(), watcher.value.to_string())),
                DapEntry::Scope(_) => None,
            })
            .collect::<HashMap<_, _>>();
        if !values.is_empty() {
            self.changes.previous_values = values;
            self.changes.previous_frame = self.changes.shown_frame.clone();
        }
    }

    pub(super) fn mark_changed(
        &self,
        entry: &ListEntry,
        value: &str,
        mut color: VariableColor,
        cx: &Context<Self>,
    ) -> VariableColor {
        if !self.disabled && self.changes.is_changed(&entry.path, value) {
            let changed = Color::Modified.color(cx);
            color.name = Some(changed);
            color.value = Some(changed);
        }
        color
    }

    /// The names of the variables that are marked as changed.
    #[cfg(test)]
    pub(crate) fn changed_names(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.entry {
                DapEntry::Variable(variable)
                    if self.changes.is_changed(&entry.path, &variable.value) =>
                {
                    Some(variable.name.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn full_value_button(
        &self,
        entry: &ListEntry,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Option<IconButton> {
        if value.len() <= LONG_VALUE_CHARACTERS && !value.contains('\n') {
            return None;
        }
        let path = entry.path.clone();
        let id = SharedString::from(format!("view-{:?}-{:?}", path.indices, path.leaf_name));
        Some(
            IconButton::new(id, IconName::Eye)
                .icon_size(IconSize::Small)
                .aria_label("View Full Value")
                .tooltip(Tooltip::text("View Full Value"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.selection = Some(path.clone());
                    this.view_full_value(&ViewFullValue, window, cx);
                })),
        )
    }

    fn selected_entry(&self) -> Option<&ListEntry> {
        let selection = self.selection.as_ref()?;
        self.entries.iter().find(|entry| &entry.path == selection)
    }

    pub(super) fn view_full_value(
        &mut self,
        _: &ViewFullValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((name, value, expression)) =
            self.selected_entry().and_then(|entry| match &entry.entry {
                DapEntry::Variable(variable) => Some((
                    SharedString::from(variable.name.clone()),
                    variable.value.clone(),
                    variable
                        .evaluate_name
                        .clone()
                        .unwrap_or_else(|| variable.name.clone()),
                )),
                DapEntry::Watcher(watcher) => Some((
                    watcher.expression.clone(),
                    watcher.value.to_string(),
                    watcher.expression.to_string(),
                )),
                DapEntry::Scope(_) => None,
            })
        else {
            return;
        };
        let Some(workspace) = self
            .weak_running
            .read_with(cx, |running, _| running.workspace.clone())
            .log_err()
        else {
            return;
        };
        // The list may hold a shortened value, so the adapter is asked for all of it.
        let frame_id = self.selected_stack_frame_id;
        let full_value: Task<Option<String>> = self.session.update(cx, |session, cx| {
            session.evaluate_variable_value(expression, frame_id, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let value = full_value.await.unwrap_or(value);
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FullValueDialog::new(name, value, window, cx)
                });
            })
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn jump_to_source(
        &mut self,
        _: &JumpToSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reference = self
            .selected_entry()
            .and_then(|entry| entry.as_variable()?.declaration_location_reference);
        self.jump_to_reference(reference, window, cx);
    }

    pub(super) fn jump_to_type_source(
        &mut self,
        _: &JumpToTypeSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reference = self
            .selected_entry()
            .and_then(|entry| entry.as_variable()?.value_location_reference);
        self.jump_to_reference(reference, window, cx);
    }

    fn jump_to_reference(
        &mut self,
        reference: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reference) = reference else {
            return;
        };
        let Some(workspace) = self
            .weak_running
            .read_with(cx, |running, _| running.workspace.clone())
            .log_err()
        else {
            return;
        };
        let location = self.session.read(cx).location_of_reference(reference);
        cx.spawn_in(window, async move |_, cx| {
            let location = location.await?;
            let path = location
                .source
                .path
                .context("the debug adapter gave no file for this")?;
            let row = u32::try_from(location.line.saturating_sub(1))?;
            let path: Arc<Path> = Path::new(&path).into();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    feather_debug::open_source(workspace, path, row, window, cx)
                })?
                .await
        })
        .detach_and_log_err(cx);
    }
}
