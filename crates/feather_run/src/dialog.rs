//! The dialog "Edit Configurations": every configuration at the left, the fields of one at the
//! right. Nothing is written before the user says so, and then only what the user changed.

use std::rc::Rc;

use feather_idea::run_configuration::{
    BeforeLaunchStep, ConfigurationReference, Field, FieldFormat, RunConfiguration,
    RunConfigurationKind,
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, ScrollHandle,
    Subscription, Window, point,
};
use project::WorktreeId;
use ui::{
    Banner, ContextMenu, DropdownMenu, DropdownStyle, KeyBinding, ListItem, Metrics, Modal,
    ModalFooter, ModalHeader, SwitchField, ToggleState, Tooltip, WithScrollbar as _, prelude::*,
};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};
use zed_actions::editor::{MoveDown, MoveUp};

use crate::{
    configuration_list::kind_icon,
    store::{Change, ConfigurationId, Entry, Place, RunStore, Storage, type_name},
};

const WIDTH_REMS: f32 = 60.;
const HEIGHT_REMS: f32 = 38.;
const LIST_WIDTH_REMS: f32 = 18.;
const SCRIPT_LINES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    Stored(ConfigurationId),
    New {
        worktree_id: WorktreeId,
        number: usize,
    },
}

/// One configuration with what the user changed in it.
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    origin: Origin,
    /// As it was when the user came to it.
    base: RunConfiguration,
    edited: RunConfiguration,
    base_storage: Storage,
    storage: Storage,
}

impl Draft {
    fn of_entry(entry: &Entry) -> Self {
        Self {
            origin: Origin::Stored(entry.id.clone()),
            base: entry.configuration.clone(),
            edited: entry.configuration.clone(),
            base_storage: Storage::of(entry),
            storage: Storage::of(entry),
        }
    }

    fn is_changed(&self) -> bool {
        match &self.origin {
            Origin::Stored(_) => self.edited != self.base || self.storage != self.base_storage,
            Origin::New { .. } => true,
        }
    }

    fn change(&self) -> Change {
        match &self.origin {
            Origin::Stored(id) => Change::Update {
                id: id.clone(),
                base: self.base.clone(),
                edited: self.edited.clone(),
                storage: self.storage,
            },
            Origin::New { worktree_id, .. } => Change::Add {
                worktree_id: *worktree_id,
                configuration: self.edited.clone(),
                storage: self.storage,
            },
        }
    }

    /// After a failed write: the same changes on top of what the file holds by now, so that saving
    /// again does what the user wants.
    fn rebase(&mut self, current: Option<&Entry>, number: usize) {
        match current {
            Some(entry) => {
                self.edited = self.edited.rebased(&self.base, &entry.configuration);
                self.base = entry.configuration.clone();
            }
            None => {
                self.origin = Origin::New {
                    worktree_id: self.worktree_id(),
                    number,
                };
            }
        }
    }

    fn worktree_id(&self) -> WorktreeId {
        match &self.origin {
            Origin::Stored(id) => id.worktree_id,
            Origin::New { worktree_id, .. } => *worktree_id,
        }
    }
}

/// A text field. It remembers what it showed first, because a field can show a text in another form
/// than the file has it, and a text that the user did not touch must stay as it is.
struct TextInput {
    input: Entity<InputField>,
    shown: String,
}

impl TextInput {
    fn new(
        label: Option<&'static str>,
        placeholder: &str,
        text: &str,
        lines: usize,
        window: &mut Window,
        cx: &mut Context<RunConfigurationsDialog>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = InputField::new(window, cx, placeholder).tab_index(0);
            if let Some(label) = label {
                input = input.label(label);
            }
            if lines > 1 {
                input.editor().set_multiline(Some(lines), window, cx);
            }
            input.set_text(text, window, cx);
            input
        });
        let shown = input.read(cx).text(cx);
        Self { input, shown }
    }

    /// `None` when the user did not change it.
    fn changed_text(&self, cx: &App) -> Option<String> {
        let text = self.input.read(cx).text(cx);
        (text != self.shown).then_some(text)
    }
}

struct VariableInput {
    stored: Option<(String, String)>,
    name: TextInput,
    value: TextInput,
}

struct Form {
    draft: Draft,
    name: TextInput,
    folder: TextInput,
    fields: Vec<(&'static Field, TextInput)>,
    variables: Vec<VariableInput>,
    /// The file has another content by now than when the user came to it.
    is_outdated: bool,
}

#[derive(PartialEq)]
struct UnsavedChanges {
    drafts: Vec<Draft>,
    removed: Vec<ConfigurationId>,
}

pub struct RunConfigurationsDialog {
    focus_handle: FocusHandle,
    list_focus_handle: FocusHandle,
    store: Entity<RunStore>,
    form: Option<Form>,
    /// The changed configurations that are not shown at the moment.
    drafts: Vec<Draft>,
    /// The stored configurations that are deleted when the user saves.
    removed: Vec<ConfigurationId>,
    next_number: usize,
    error: Option<SharedString>,
    is_saving: bool,
    /// The changes of which the user was told that closing drops them.
    warned_about: Option<UnsavedChanges>,
    list_scroll_handle: ScrollHandle,
    form_scroll_handle: ScrollHandle,
    body_scroll_handle: ScrollHandle,
    _store_observation: Subscription,
}

impl RunConfigurationsDialog {
    pub fn toggle(
        workspace: &mut Workspace,
        store: &Entity<RunStore>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if !store.read(cx).is_supported(cx) {
            crate::runner::show_notice(
                workspace,
                "Run configurations only work for projects on this computer.",
                cx,
            );
            return;
        }
        let store = store.clone();
        workspace.toggle_modal(window, cx, move |window, cx| Self::new(store, window, cx));
    }

    fn new(store: Entity<RunStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        store.update(cx, |store, cx| store.reload_all(cx));
        let observation = cx.observe_in(&store, window, |this, _, window, cx| {
            this.store_changed(window, cx)
        });
        let list_focus_handle = cx.focus_handle().tab_index(0).tab_stop(true);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            list_focus_handle,
            store,
            form: None,
            drafts: Vec::new(),
            removed: Vec::new(),
            next_number: 1,
            error: None,
            is_saving: false,
            warned_about: None,
            list_scroll_handle: ScrollHandle::new(),
            form_scroll_handle: ScrollHandle::new(),
            body_scroll_handle: ScrollHandle::new(),
            _store_observation: observation,
        };
        let selected = {
            let store = this.store.read(cx);
            store
                .selected()
                .or_else(|| store.entries().next())
                .map(Draft::of_entry)
        };
        if let Some(draft) = selected {
            this.show(draft, window, cx);
        }
        this
    }

    /// The configurations in the order of the list: the stored ones, then the new ones.
    fn origins(&self, cx: &App) -> Vec<Origin> {
        let mut origins = self
            .store
            .read(cx)
            .entries()
            .filter(|entry| !self.removed.contains(&entry.id))
            .map(|entry| Origin::Stored(entry.id.clone()))
            .collect::<Vec<_>>();
        let mut others = self
            .drafts
            .iter()
            .chain(self.form.as_ref().map(|form| &form.draft))
            .map(|draft| draft.origin.clone())
            .filter(|origin| !origins.contains(origin))
            .collect::<Vec<_>>();
        others.sort_by_key(|origin| match origin {
            Origin::Stored(_) => 0,
            Origin::New { number, .. } => *number,
        });
        origins.extend(others);
        origins
    }

    fn current(&self) -> Option<&Origin> {
        self.form.as_ref().map(|form| &form.draft.origin)
    }

    fn draft(&self, origin: &Origin, cx: &App) -> Option<Draft> {
        self.drafts
            .iter()
            .find(|draft| draft.origin == *origin)
            .cloned()
            .or_else(|| match origin {
                Origin::Stored(id) => self.store.read(cx).entry(id).map(Draft::of_entry),
                Origin::New { .. } => None,
            })
    }

    fn show(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        // The fields go away, and the keys of the dialog only work while something in it is focused.
        if self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.list_focus_handle, cx);
        }
        self.keep_form(cx);
        self.drafts.retain(|other| other.origin != draft.origin);
        self.form = Some(self.new_form(draft, window, cx));
        self.form_scroll_handle.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn new_form(&self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) -> Form {
        let configuration = &draft.edited;
        let name = TextInput::new(Some("Name"), "Name", &configuration.name, 1, window, cx);
        let folder = TextInput::new(
            Some("Folder in the List"),
            "None",
            configuration.folder.as_deref().unwrap_or(""),
            1,
            window,
            cx,
        );
        let mut fields = Vec::new();
        for field in configuration
            .kind
            .into_iter()
            .flat_map(RunConfigurationKind::fields)
        {
            let is_text = matches!(
                field.format,
                FieldFormat::Text | FieldFormat::Path | FieldFormat::FileUrl
            );
            if field.label.is_empty() || !is_text {
                continue;
            }
            let placeholder = match field.format {
                FieldFormat::Text => "",
                _ => "$PROJECT_DIR$/…",
            };
            let lines = if field.name == "SCRIPT_TEXT" {
                SCRIPT_LINES
            } else {
                1
            };
            fields.push((
                field,
                TextInput::new(
                    Some(field.label),
                    placeholder,
                    configuration.value(field.name),
                    lines,
                    window,
                    cx,
                ),
            ));
        }
        let mut variables = Vec::new();
        for (name, value) in &configuration.environment.variables {
            variables.push(VariableInput {
                stored: Some((name.clone(), value.clone())),
                name: TextInput::new(None, "Name", name, 1, window, cx),
                value: TextInput::new(None, "Value", value, 1, window, cx),
            });
        }
        let is_outdated = match &draft.origin {
            Origin::Stored(id) => self
                .store
                .read(cx)
                .entry(id)
                .is_none_or(|entry| entry.configuration != draft.base),
            Origin::New { .. } => false,
        };
        Form {
            draft,
            name,
            folder,
            fields,
            variables,
            is_outdated,
        }
    }

    /// Takes the texts of the fields over into the draft.
    fn collect(&mut self, cx: &App) {
        let Some(form) = &mut self.form else {
            return;
        };
        let edited = &mut form.draft.edited;
        if edited.kind.is_none() {
            return;
        }
        if let Some(name) = form.name.changed_text(cx) {
            edited.name = name.trim().to_string();
        }
        if let Some(folder) = form.folder.changed_text(cx) {
            let folder = folder.trim();
            edited.folder = (!folder.is_empty()).then(|| folder.to_string());
        }
        for (field, input) in &form.fields {
            if let Some(text) = input.changed_text(cx) {
                edited.set_value(field.name, text);
            }
        }
        edited.environment.variables = form
            .variables
            .iter()
            .filter_map(|variable| {
                let (stored_name, stored_value) = variable.stored.clone().unwrap_or_default();
                let name = variable
                    .name
                    .changed_text(cx)
                    .map_or(stored_name, |name| name.trim().to_string());
                let value = variable.value.changed_text(cx).unwrap_or(stored_value);
                (!name.is_empty()).then_some((name, value))
            })
            .collect();
    }

    /// Puts the shown configuration away and remembers its changes.
    fn keep_form(&mut self, cx: &App) {
        self.collect(cx);
        if let Some(form) = self.form.take()
            && form.draft.is_changed()
        {
            self.drafts.push(form.draft);
        }
    }

    fn unsaved_changes(&mut self, cx: &App) -> Option<UnsavedChanges> {
        self.collect(cx);
        let shown = self.form.as_ref().map(|form| &form.draft);
        let changes = UnsavedChanges {
            drafts: self
                .drafts
                .iter()
                .chain(shown.filter(|draft| draft.is_changed()))
                .cloned()
                .collect(),
            removed: self.removed.clone(),
        };
        (!changes.drafts.is_empty() || !changes.removed.is_empty()).then_some(changes)
    }

    fn store_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.collect(cx);
        let refreshed = match &self.form {
            None => self
                .origins(cx)
                .first()
                .and_then(|origin| self.draft(origin, cx)),
            Some(form) => match &form.draft.origin {
                Origin::New { .. } => None,
                Origin::Stored(id) => {
                    let entry = self.store.read(cx).entry(id).map(Draft::of_entry);
                    match entry {
                        Some(entry) if entry.base == form.draft.base => None,
                        // What the user typed stays. The writing sorts out who changed what.
                        _ if form.draft.is_changed() => None,
                        Some(entry) => Some(entry),
                        None => self
                            .origins(cx)
                            .iter()
                            .find(|origin| **origin != form.draft.origin)
                            .and_then(|origin| self.draft(origin, cx)),
                    }
                }
            },
        };
        if let Some(draft) = refreshed {
            self.form = None;
            self.show(draft, window, cx);
        }
        let store = self.store.read(cx);
        if let Some(form) = &mut self.form
            && let Origin::Stored(id) = &form.draft.origin
        {
            form.is_outdated = store
                .entry(id)
                .is_none_or(|entry| entry.configuration != form.draft.base);
        }
        cx.notify();
    }

    fn select(&mut self, origin: &Origin, window: &mut Window, cx: &mut Context<Self>) {
        if self.current() == Some(origin) || self.is_saving {
            return;
        }
        if let Some(draft) = self.draft(origin, cx) {
            self.show(draft, window, cx);
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let origins = self.origins(cx);
        if origins.is_empty() {
            return;
        }
        let position = self
            .current()
            .and_then(|current| origins.iter().position(|origin| origin == current));
        let next = match position {
            Some(position) if forward => (position + 1) % origins.len(),
            Some(position) => (position + origins.len() - 1) % origins.len(),
            None => 0,
        };
        if let Some(origin) = origins.get(next) {
            self.select(origin, window, cx);
            self.list_scroll_handle.scroll_to_item(next);
        }
    }

    fn add(&mut self, kind: RunConfigurationKind, window: &mut Window, cx: &mut Context<Self>) {
        let worktree_id = match &self.form {
            Some(form) => Some(form.draft.worktree_id()),
            None => self.store.read(cx).worktree_ids().first().copied(),
        };
        let Some(worktree_id) = worktree_id else {
            self.error = Some("Open a folder first.".into());
            cx.notify();
            return;
        };
        let number = self.next_number;
        self.next_number += 1;
        let configuration = RunConfiguration::new(kind, "");
        self.show(
            Draft {
                origin: Origin::New {
                    worktree_id,
                    number,
                },
                base: configuration.clone(),
                edited: configuration,
                base_storage: Storage::Workspace,
                storage: Storage::Workspace,
            },
            window,
            cx,
        );
        if let Some(form) = &self.form {
            let focus_handle = form.name.input.focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
    }

    /// The file changes only when the user saves.
    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.take() else {
            return;
        };
        if let Origin::Stored(id) = form.draft.origin {
            self.removed.push(id);
        }
        self.show_first(window, cx);
        cx.notify();
    }

    fn show_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = self
            .origins(cx)
            .first()
            .and_then(|origin| self.draft(origin, cx));
        if let Some(first) = first {
            self.show(first, window, cx);
        }
    }

    /// Writes all changes, one configuration after the other. What fails stays in the dialog.
    fn save(&mut self, closes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        self.collect(cx);
        let current = self.current().cloned();
        let unnamed = self
            .form
            .iter()
            .map(|form| &form.draft)
            .chain(&self.drafts)
            .find(|draft| draft.is_changed() && draft.edited.name.trim().is_empty())
            .cloned();
        if let Some(unnamed) = unnamed {
            if current.as_ref() != Some(&unnamed.origin) {
                self.show(unnamed, window, cx);
            }
            self.error = Some("Every configuration needs a name.".into());
            cx.notify();
            return;
        }
        let mut drafts = std::mem::take(&mut self.drafts);
        if let Some(form) = &self.form
            && form.draft.is_changed()
        {
            drafts.push(form.draft.clone());
        }
        let removed = std::mem::take(&mut self.removed);
        if drafts.is_empty() && removed.is_empty() {
            if closes {
                cx.emit(DismissEvent);
            }
            return;
        }
        self.is_saving = true;
        self.error = None;
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut current = current;
            let mut failed = Vec::new();
            let mut not_removed = Vec::new();
            let mut errors = Vec::new();
            for id in removed {
                let change = Change::Remove { id: id.clone() };
                let removal = store.update(cx, |store, cx| store.apply(change, cx));
                if let Err(error) = removal.await {
                    errors.push(format!("{error:#}"));
                    not_removed.push(id);
                }
            }
            for draft in drafts {
                let write = store.update(cx, |store, cx| store.apply(draft.change(), cx));
                match write.await {
                    Ok(id) => {
                        if current.as_ref() == Some(&draft.origin) {
                            current = id.map(Origin::Stored);
                        }
                    }
                    Err(error) => {
                        errors.push(format!("{error:#}"));
                        failed.push(draft);
                    }
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.is_saving = false;
                this.form = None;
                if let Some(first) = failed.first() {
                    current = Some(first.origin.clone());
                }
                this.drafts = failed;
                let store = this.store.read(cx);
                not_removed.retain(|id| store.entry(id).is_some());
                this.removed = not_removed;
                for draft in &mut this.drafts {
                    let Origin::Stored(id) = draft.origin.clone() else {
                        continue;
                    };
                    draft.rebase(store.entry(&id), this.next_number);
                    this.next_number += 1;
                    if current == Some(Origin::Stored(id)) {
                        current = Some(draft.origin.clone());
                    }
                }
                if errors.is_empty() && closes {
                    cx.emit(DismissEvent);
                    return;
                }
                if !errors.is_empty() {
                    errors.push("Save again to write your version.".to_string());
                    this.error = Some(errors.join("\n").into());
                }
                match current.and_then(|current| this.draft(&current, cx)) {
                    Some(draft) => this.show(draft, window, cx),
                    None => this.show_first(window, cx),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn update_draft(&mut self, change: impl FnOnce(&mut Draft), cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            change(&mut form.draft);
        }
        cx.notify();
    }

    fn render_list(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.list_focus_handle.is_focused(window);
        let metrics = Metrics::get(cx);
        let mut list = v_flex()
            .id("run-configuration-names")
            .size_full()
            .px(metrics.panel_toolbar_inset_x.rems())
            .py(metrics.panel_toolbar_inset_y.rems())
            .overflow_y_scroll()
            .track_scroll(&self.list_scroll_handle);
        let origins = self.origins(cx);
        if origins.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .child(Label::new("No run configurations").color(Color::Muted)),
            );
        }
        for (index, origin) in origins.into_iter().enumerate() {
            let is_current = self.current() == Some(&origin);
            let draft = match &self.form {
                Some(form) if is_current => Some(form.draft.clone()),
                _ => self.draft(&origin, cx),
            };
            let Some(draft) = draft else {
                continue;
            };
            let entry = Entry {
                id: ConfigurationId {
                    worktree_id: draft.worktree_id(),
                    place: Place::Workspace,
                    reference: draft.edited.reference(),
                },
                configuration: draft.edited.clone(),
            };
            let label = match &origin {
                Origin::Stored(id) => self.store.read(cx).entry(id).map_or_else(
                    || id.reference.name.clone(),
                    |entry| self.store.read(cx).label(entry),
                ),
                Origin::New { .. } if draft.edited.name.is_empty() => {
                    format!("New {} configuration", type_name(&draft.edited))
                }
                Origin::New { .. } => draft.edited.name.clone(),
            };
            let folder = draft.edited.folder.clone();
            let can_run = entry.can_run();
            list = list.child(
                ListItem::new(("run-configuration", index))
                    .rounded()
                    .toggle_state(is_current)
                    .focused(is_current && is_focused)
                    .start_slot(kind_icon(&entry))
                    .child(
                        h_flex()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                Label::new(label)
                                    .single_line()
                                    .when(draft.is_changed(), |label| label.italic())
                                    .color(if can_run {
                                        Color::Default
                                    } else {
                                        Color::Disabled
                                    }),
                            )
                            .children(folder.map(|folder| {
                                Label::new(folder)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate()
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.list_focus_handle.clone(), cx);
                        this.select(&origin, window, cx);
                    })),
            );
        }
        div()
            .id("run-configuration-list")
            .key_context("FeatherRunConfigurationsList")
            .track_focus(&self.list_focus_handle)
            .on_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.step(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.step(false, window, cx);
            }))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(list)
    }

    fn render_list_buttons(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for kind in RunConfigurationKind::ALL {
                let dialog = dialog.clone();
                menu = menu.entry(kind.display_name(), None, move |window, cx| {
                    dialog
                        .update(cx, |this, cx| this.add(kind, window, cx))
                        .log_err();
                });
            }
            menu
        });
        let can_remove = self
            .form
            .as_ref()
            .is_some_and(|form| form.draft.edited.kind.is_some())
            && !self.is_saving;
        h_flex()
            .debug_selector(|| "run-configuration-list-buttons".into())
            .flex_none()
            .px(Metrics::get(cx).dialog_inset_x.rems())
            .py(Metrics::get(cx).dialog_inset_y.rems())
            .gap(Metrics::get(cx).dialog_button_gap.rems())
            .child(
                DropdownMenu::new("add-run-configuration", "Add", menu)
                    .style(DropdownStyle::Outlined)
                    .tab_index(0),
            )
            .child(
                Button::new("remove-run-configuration", "Remove")
                    .for_dialog()
                    .disabled(!can_remove)
                    .tab_index(0isize)
                    .tooltip(Tooltip::text("Deletes the configuration from its file"))
                    .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
            )
    }

    fn render_choice(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        choices: Vec<(SharedString, bool)>,
        on_choose: impl Fn(&mut Self, usize, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = choices
            .iter()
            .find(|(_, is_chosen)| *is_chosen)
            .map_or_else(|| SharedString::from("Unknown"), |(label, _)| label.clone());
        let dialog = cx.entity().downgrade();
        let on_choose = Rc::new(on_choose);
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (index, (label, is_chosen)) in choices.into_iter().enumerate() {
                let dialog = dialog.clone();
                let on_choose = on_choose.clone();
                menu = menu.toggleable_entry(
                    label,
                    is_chosen,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        dialog
                            .update(cx, |this, cx| on_choose(this, index, cx))
                            .log_err();
                    },
                );
            }
            menu
        });
        v_flex()
            .gap(Metrics::get(cx).dialog_label_gap.rems())
            .child(Label::new(label).size(LabelSize::Small))
            .child(
                DropdownMenu::new(id, current, menu)
                    .style(DropdownStyle::Outlined)
                    .aria_label(label)
                    .tab_index(0),
            )
            .into_any_element()
    }

    fn render_field(
        &self,
        form: &Form,
        field: &'static Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let configuration = &form.draft.edited;
        if field.label.is_empty() || !is_relevant(configuration, field) {
            return None;
        }
        Some(match field.format {
            FieldFormat::Text | FieldFormat::Path | FieldFormat::FileUrl => form
                .fields
                .iter()
                .find(|(other, _)| other.name == field.name)?
                .1
                .input
                .clone()
                .into_any_element(),
            FieldFormat::Toggle => SwitchField::new(
                field.name,
                Some(field.label),
                None,
                ToggleState::from(configuration.is_on(field.name)),
                cx.listener(move |this, state: &ToggleState, _, cx| {
                    let is_on = *state == ToggleState::Selected;
                    this.update_draft(
                        |draft| draft.edited.set_value(field.name, is_on.to_string()),
                        cx,
                    );
                }),
            )
            .tab_index(0)
            .into_any_element(),
            FieldFormat::Choice(choices) => self.render_choice(
                field.name,
                field.label,
                choices
                    .iter()
                    .map(|(value, label)| {
                        (
                            SharedString::from(*label),
                            configuration.value(field.name) == *value,
                        )
                    })
                    .collect(),
                move |this, index, cx| {
                    if let Some((value, _)) = choices.get(index) {
                        this.update_draft(|draft| draft.edited.set_value(field.name, *value), cx);
                    }
                },
                window,
                cx,
            ),
        })
    }

    fn render_storage(
        &self,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut storages = vec![
            (Storage::Workspace, "Only for me (.idea/workspace.xml)"),
            (
                Storage::ProjectFolder,
                "Project file in .idea/runConfigurations",
            ),
            (Storage::RunFolder, "Project file in .run"),
        ];
        if draft.base_storage == Storage::Temporary {
            storages.insert(0, (Storage::Temporary, "Temporary"));
        }
        let choices = storages
            .iter()
            .map(|(storage, label)| (SharedString::from(*label), *storage == draft.storage))
            .collect();
        self.render_choice(
            "run-configuration-storage",
            "Store As",
            choices,
            move |this, index, cx| {
                if let Some((storage, _)) = storages.get(index) {
                    this.update_draft(|draft| draft.storage = *storage, cx);
                }
            },
            window,
            cx,
        )
    }

    fn render_variables(&self, form: &Form, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let mut rows = v_flex()
            .gap(metrics.dialog_row_gap.rems())
            .child(Label::new("Environment Variables").size(LabelSize::Small));
        for (index, variable) in form.variables.iter().enumerate() {
            rows = rows.child(
                h_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .child(div().flex_1().child(variable.name.input.clone()))
                    .child(div().flex_1().child(variable.value.input.clone()))
                    .child(
                        IconButton::new(("remove-variable", index), IconName::Close)
                            .icon_size(IconSize::Small)
                            .tab_index(0isize)
                            .aria_label("Remove this variable")
                            .tooltip(Tooltip::text("Remove this variable"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(form) = &mut this.form
                                    && index < form.variables.len()
                                {
                                    form.variables.remove(index);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        rows.child(
            h_flex().child(
                Button::new("add-variable", "Add Variable")
                    .for_dialog()
                    .tab_index(0isize)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let variable = VariableInput {
                            stored: None,
                            name: TextInput::new(None, "Name", "", 1, window, cx),
                            value: TextInput::new(None, "Value", "", 1, window, cx),
                        };
                        let focus_handle = variable.name.input.focus_handle(cx);
                        if let Some(form) = &mut this.form {
                            form.variables.push(variable);
                        }
                        window.focus(&focus_handle, cx);
                        cx.notify();
                    })),
            ),
        )
        .child(
            SwitchField::new(
                "inherit-environment",
                Some("Include the Environment Variables of the System"),
                None,
                ToggleState::from(form.draft.edited.environment.inherits),
                cx.listener(|this, state: &ToggleState, _, cx| {
                    let inherits = *state == ToggleState::Selected;
                    this.update_draft(|draft| draft.edited.environment.inherits = inherits, cx);
                }),
            )
            .tab_index(0),
        )
    }

    /// The configurations that a compound can start.
    fn render_members(&self, draft: &Draft, cx: &mut Context<Self>) -> impl IntoElement {
        let own_reference = draft.base.reference();
        let mut references: Vec<(ConfigurationReference, SharedString)> = Vec::new();
        for entry in self.store.read(cx).entries() {
            let reference = &entry.id.reference;
            if entry.id.worktree_id == draft.worktree_id()
                && entry.configuration.kind.is_some()
                && entry.id.place != Place::Temporary
                && *reference != own_reference
                && !references.iter().any(|(other, _)| other == reference)
            {
                let label = format!("{} ({})", reference.name, type_name(&entry.configuration));
                references.push((reference.clone(), label.into()));
            }
        }
        for member in &draft.edited.members {
            if !references.iter().any(|(other, _)| other == member) {
                let label = format!("{} (does not exist)", member.name);
                references.push((member.clone(), label.into()));
            }
        }
        v_flex()
            .gap(Metrics::get(cx).dialog_row_gap.rems())
            .child(Label::new("Starts These at the Same Time").size(LabelSize::Small))
            .children(
                references
                    .into_iter()
                    .enumerate()
                    .map(|(index, (reference, label))| {
                        let is_member = draft.edited.members.contains(&reference);
                        SwitchField::new(
                            ("compound-member", index),
                            Some(label),
                            None,
                            ToggleState::from(is_member),
                            cx.listener(move |this, state: &ToggleState, _, cx| {
                                let is_member = *state == ToggleState::Selected;
                                this.update_draft(
                                    |draft| {
                                        let members = &mut draft.edited.members;
                                        members.retain(|member| *member != reference);
                                        if is_member {
                                            members.push(reference.clone());
                                        }
                                    },
                                    cx,
                                );
                            }),
                        )
                        .tab_index(0)
                    }),
            )
    }

    fn render_form(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let metrics = Metrics::get(cx);
        let Some(form) = &self.form else {
            return div()
                .px(metrics.dialog_inset_x.rems())
                .py(metrics.dialog_inset_y.rems())
                .child(Label::new("Add a configuration to run this project.").color(Color::Muted))
                .into_any_element();
        };
        let configuration = &form.draft.edited;
        let Some(kind) = configuration.kind else {
            return v_flex()
                .px(metrics.dialog_inset_x.rems())
                .py(metrics.dialog_inset_y.rems())
                .gap(metrics.dialog_row_gap.rems())
                .child(Label::new(configuration.name.clone()))
                .child(
                    Label::new(format!(
                        "Feather cannot run this type ({}). It changes nothing in it.",
                        configuration.type_id
                    ))
                    .color(Color::Muted),
                )
                .into_any_element();
        };

        let mut content = v_flex()
            .id("run-configuration-form")
            .size_full()
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .overflow_y_scroll()
            .track_scroll(&self.form_scroll_handle);
        if form.is_outdated && form.draft.is_changed() {
            content = content.child(Banner::new().severity(Severity::Warning).child(Label::new(
                "The file was changed meanwhile. Saving writes only what you changed here.",
            )));
        }
        if let Some(obstacle) = configuration.obstacle {
            content = content.child(
                Banner::new()
                    .severity(Severity::Warning)
                    .child(Label::new(format!("Feather cannot run this. {obstacle}"))),
            );
        }
        content = content
            .child(
                Label::new(kind.display_name())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(form.name.input.clone())
            .child(self.render_storage(&form.draft, window, cx))
            .child(form.folder.input.clone());
        for field in kind.fields() {
            content = content.children(self.render_field(form, field, window, cx));
        }
        if kind == RunConfigurationKind::Compound {
            content = content.child(self.render_members(&form.draft, cx));
        } else {
            content = content.child(self.render_variables(form, cx)).child(
                SwitchField::new(
                    "allow-parallel-runs",
                    Some("Allow Parallel Runs"),
                    None,
                    ToggleState::from(configuration.allows_parallel_runs),
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        let is_allowed = *state == ToggleState::Selected;
                        this.update_draft(
                            |draft| draft.edited.allows_parallel_runs = is_allowed,
                            cx,
                        );
                    }),
                )
                .tab_index(0),
            );
        }
        let steps = before_launch_lines(configuration);
        if !steps.is_empty() {
            content = content.child(
                v_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .child(Label::new("Before Launch").size(LabelSize::Small))
                    .children(
                        steps
                            .into_iter()
                            .map(|(text, color)| Label::new(text).color(color)),
                    ),
            );
        }
        content.into_any_element()
    }
}

/// The steps before the launch, and which of them Feather leaves out.
fn before_launch_lines(configuration: &RunConfiguration) -> Vec<(String, Color)> {
    configuration
        .before_launch
        .iter()
        .map(|step| match step {
            BeforeLaunchStep::RunConfiguration(reference) => {
                (format!("Run “{}”", reference.name), Color::Default)
            }
            BeforeLaunchStep::DoneByTool => {
                ("Build (Cargo does this itself)".to_string(), Color::Muted)
            }
            BeforeLaunchStep::Unknown(name) => (
                format!("{name} (Feather cannot do this and skips it)"),
                Color::Warning,
            ),
        })
        .collect()
}

/// Whether a field means something next to the values of the others.
fn is_relevant(configuration: &RunConfiguration, field: &Field) -> bool {
    match configuration.kind {
        Some(RunConfigurationKind::Shell) => {
            let runs_file = configuration.is_on("EXECUTE_SCRIPT_FILE");
            match field.name {
                "SCRIPT_TEXT" => !runs_file,
                "SCRIPT_PATH" | "SCRIPT_OPTIONS" | "INTERPRETER_PATH" | "INTERPRETER_OPTIONS" => {
                    runs_file
                }
                _ => true,
            }
        }
        Some(RunConfigurationKind::GoBuild | RunConfigurationKind::GoTest) => {
            let kind = configuration.value("kind");
            match field.name {
                "package" => kind == "PACKAGE",
                "directory" => kind == "DIRECTORY",
                "filePath" => kind == "FILE",
                _ => true,
            }
        }
        _ => true,
    }
}

impl EventEmitter<DismissEvent> for RunConfigurationsDialog {}

impl Focusable for RunConfigurationsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus_handle.clone()
    }
}

impl ModalView for RunConfigurationsDialog {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        let changes = self.unsaved_changes(cx);
        if changes.is_none() || changes == self.warned_about {
            return DismissDecision::Dismiss(true);
        }
        self.warned_about = changes;
        self.error =
            Some("There are changes that are not saved. Cancel again to drop them.".into());
        cx.notify();
        DismissDecision::Pending
    }
}

impl Render for RunConfigurationsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problems = self
            .store
            .read(cx)
            .problems()
            .map(|problem| SharedString::from(problem.to_string()))
            .collect::<Vec<_>>();
        let border = cx.theme().colors().border_variant;
        v_flex()
            .id("run-configurations")
            .key_context("FeatherRunConfigurationsDialog")
            .w(rems(WIDTH_REMS))
            .h(rems(HEIGHT_REMS))
            .max_w(vw(0.96, window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.save(true, window, cx);
            }))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .child(
                // Only a body with a scroll handle gets smaller than its content, and the footer
                // stays visible only then. The form and the list scroll on their own.
                Modal::new(
                    "run-configurations-modal",
                    Some(self.body_scroll_handle.clone()),
                )
                .header(
                    ModalHeader::new()
                        .headline("Run Configurations")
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
                                .w(rems(LIST_WIDTH_REMS))
                                .flex_none()
                                .border_r_1()
                                .border_color(border)
                                .child(self.render_list(window, cx))
                                .child(self.render_list_buttons(window, cx)),
                        )
                        .child(
                            div()
                                .h_full()
                                .flex_1()
                                .min_w_0()
                                .vertical_scrollbar_for(&self.form_scroll_handle, window, cx)
                                .child(self.render_form(window, cx)),
                        ),
                )
                .children(
                    self.error
                        .iter()
                        .cloned()
                        .map(|error| (error, Color::Error))
                        .chain(
                            problems
                                .into_iter()
                                .map(|problem| (problem, Color::Warning)),
                        )
                        .map(|(text, color)| {
                            div()
                                .px(Metrics::get(cx).dialog_inset_x.rems())
                                .child(Label::new(text).size(LabelSize::Small).color(color))
                        }),
                )
                .footer(
                    ModalFooter::new().end_slot(
                        h_flex()
                            .debug_selector(|| "run-configurations-buttons".into())
                            .gap(Metrics::get(cx).dialog_button_gap.rems())
                            .child(
                                Button::new("run-configurations-cancel", "Cancel")
                                    .for_dialog()
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(DismissEvent);
                                    })),
                            )
                            .child(
                                Button::new("run-configurations-apply", "Apply")
                                    .for_dialog()
                                    .tab_index(0isize)
                                    .disabled(self.is_saving)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("run-configurations-save", "OK")
                                    .for_dialog()
                                    .style(ButtonStyle::Filled)
                                    .tab_index(0isize)
                                    .loading(self.is_saving)
                                    .disabled(self.is_saving)
                                    .key_binding(KeyBinding::for_action(
                                        &menu::SecondaryConfirm,
                                        cx,
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(true, window, cx);
                                    })),
                            ),
                    ),
                ),
            )
    }
}

#[cfg(test)]
impl RunConfigurationsDialog {
    pub fn input(&self, label: &str, cx: &App) -> Option<Entity<editor::Editor>> {
        let form = self.form.as_ref()?;
        let input = if label == "Name" {
            &form.name
        } else {
            &form
                .fields
                .iter()
                .find(|(field, _)| field.label == label)?
                .1
        };
        crate::tests::editor_of(input.input.read(cx))
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_ref().map(|error| error.as_ref())
    }

    pub fn set_storage(&mut self, storage: Storage, cx: &mut Context<Self>) {
        self.update_draft(|draft| draft.storage = storage, cx);
    }
}
