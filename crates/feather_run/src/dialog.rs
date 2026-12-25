//! The dialog "Edit Configurations": every configuration at the left, the fields of one at the
//! right. Nothing is written before the user says so, and then only what the user changed.

use std::rc::Rc;

use collections::{HashMap, HashSet};
use feather_idea::run_configuration::{
    BeforeLaunchStep, ConfigurationReference, Environment, Field, FieldFormat, RunConfiguration,
    RunConfigurationKind,
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel, Render,
    ScrollHandle, Subscription, WeakEntity, Window, point,
};
use project::WorktreeId;
use ui::{
    Banner, ContextMenu, Disclosure, DropdownMenu, DropdownStyle, KeyBinding, ListItem, Metrics,
    Modal, ModalFooter, ModalHeader, PopoverMenu, PopoverMenuHandle, SwitchField, ToggleState,
    Tooltip, WithScrollbar as _, prelude::*,
};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};
use zed_actions::editor::{MoveDown, MoveUp};

use crate::{
    ModifyOptions,
    configuration_list::kind_icon,
    runner::{Mode, named_tasks, run},
    store::{Change, ConfigurationId, Entry, Place, RunStore, Storage, can_debug, type_name},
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
    /// What new configurations of a type start with.
    Template {
        worktree_id: WorktreeId,
        kind: RunConfigurationKind,
    },
}

/// What happens after a save that went well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterSave {
    Stay,
    Close,
    /// Closes and starts the shown configuration.
    Run(Mode),
}

/// A row of the list: a type, a folder in it, or a configuration.
#[derive(Clone, Debug, PartialEq)]
enum ListRow {
    Group {
        key: GroupKey,
        depth: usize,
        is_expanded: bool,
    },
    Item {
        origin: Origin,
        depth: usize,
    },
}

/// The name of a type, and of a folder in it.
type GroupKey = (String, Option<String>);

/// An entry of “Modify options”: something that a configuration can have and does not need.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Modifier {
    /// A field of the type, by its name.
    Field(&'static str),
    Environment,
    ParallelRuns,
    BeforeLaunch,
    OpenToolWindow,
    FocusToolWindow,
}

/// The fields of a type that are not there until the user asks for them.
fn optional_fields(kind: RunConfigurationKind) -> &'static [&'static str] {
    match kind {
        RunConfigurationKind::Cargo => &["channel", "backtrace", "allFeatures"],
        RunConfigurationKind::Python => &[
            "INTERPRETER_OPTIONS",
            "ADD_CONTENT_ROOTS",
            "ADD_SOURCE_ROOTS",
        ],
        _ => &[],
    }
}

fn field_of(kind: RunConfigurationKind, name: &str) -> Option<&'static Field> {
    kind.fields().iter().find(|field| field.name == name)
}

/// The entries for a type with the titles of their sections. A compound has none, as each of its
/// members has its own.
fn modifiers(kind: RunConfigurationKind) -> Vec<(&'static str, Modifier)> {
    if kind == RunConfigurationKind::Compound {
        return Vec::new();
    }
    let title = kind.display_name();
    optional_fields(kind)
        .iter()
        .map(|&name| (title, Modifier::Field(name)))
        .chain([
            (title, Modifier::Environment),
            ("Common", Modifier::ParallelRuns),
            ("Before launch", Modifier::BeforeLaunch),
            ("Before launch", Modifier::OpenToolWindow),
            ("Before launch", Modifier::FocusToolWindow),
        ])
        .collect()
}

impl Modifier {
    fn label(self, kind: RunConfigurationKind) -> &'static str {
        match self {
            Self::Field(name) => field_of(kind, name).map_or(name, |field| field.label),
            Self::Environment => "Environment variables",
            Self::ParallelRuns => "Allow multiple instances",
            Self::BeforeLaunch => "Add before launch task",
            Self::OpenToolWindow => "Open run/debug tool window when started",
            Self::FocusToolWindow => "Focus run/debug tool window when started",
        }
    }

    /// Whether it is on, for an entry that is checked to switch something on. `None` for an entry
    /// that is checked to show a part of the form.
    fn switch(self, configuration: &RunConfiguration) -> Option<bool> {
        match self {
            Self::ParallelRuns => Some(configuration.allows_parallel_runs),
            Self::OpenToolWindow => Some(configuration.shows_tool_window),
            Self::FocusToolWindow => Some(configuration.focuses_tool_window),
            Self::Field(name) => {
                let field = field_of(configuration.kind?, name)?;
                (field.format == FieldFormat::Toggle).then(|| configuration.is_on(name))
            }
            Self::Environment | Self::BeforeLaunch => None,
        }
    }

    fn set_switch(self, configuration: &mut RunConfiguration, is_on: bool) {
        match self {
            Self::ParallelRuns => configuration.allows_parallel_runs = is_on,
            Self::OpenToolWindow => configuration.shows_tool_window = is_on,
            Self::FocusToolWindow => configuration.focuses_tool_window = is_on,
            Self::Field(name) => configuration.set_value(name, is_on.to_string()),
            Self::Environment | Self::BeforeLaunch => {}
        }
    }

    /// Whether a part of the form holds something, which keeps it in view.
    fn has_content(self, configuration: &RunConfiguration) -> bool {
        match self {
            Self::Field(name) => configuration
                .kind
                .and_then(|kind| field_of(kind, name))
                .is_some_and(|field| configuration.value(name) != field.default),
            Self::Environment => configuration.environment != Environment::default(),
            Self::BeforeLaunch => !configuration.before_launch.is_empty(),
            Self::ParallelRuns | Self::OpenToolWindow | Self::FocusToolWindow => false,
        }
    }

    /// Takes the part away. Nothing is written before the user saves.
    fn clear(self, configuration: &mut RunConfiguration) {
        match self {
            Self::Field(name) => {
                if let Some(field) = configuration.kind.and_then(|kind| field_of(kind, name)) {
                    configuration.set_value(name, field.default);
                }
            }
            Self::Environment => configuration.environment = Environment::default(),
            Self::BeforeLaunch => configuration.before_launch.clear(),
            Self::ParallelRuns | Self::OpenToolWindow | Self::FocusToolWindow => {}
        }
    }

    /// What taking the part away drops, as a sentence. `None` when it holds nothing.
    fn what_it_drops(self, configuration: &RunConfiguration) -> Option<String> {
        if !self.has_content(configuration) {
            return None;
        }
        let dropped = match self {
            Self::Environment => {
                let names = configuration
                    .environment
                    .variables
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>();
                if names.is_empty() {
                    "The variables of the system are included again.".to_string()
                } else {
                    format!("This removes the variables {}.", names.join(", "))
                }
            }
            Self::BeforeLaunch => format!(
                "This removes the steps before the launch: {}.",
                configuration
                    .before_launch
                    .iter()
                    .map(|step| describe_step(step).0)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => "It goes back to its default.".to_string(),
        };
        Some(format!("{dropped} Nothing is written until you save."))
    }
}

/// One configuration with what the user changed in it.
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    origin: Origin,
    /// The configuration of which this one is a copy, which `base` holds.
    copy_of: Option<ConfigurationId>,
    /// A new one that started as the template of its type.
    from_template: bool,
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
            copy_of: None,
            from_template: false,
            base: entry.configuration.clone(),
            edited: entry.configuration.clone(),
            base_storage: Storage::of(entry),
            storage: Storage::of(entry),
        }
    }

    fn of_template(worktree_id: WorktreeId, template: RunConfiguration) -> Option<Self> {
        Some(Self {
            origin: Origin::Template {
                worktree_id,
                kind: template.kind?,
            },
            copy_of: None,
            from_template: false,
            base: template.clone(),
            edited: template,
            base_storage: Storage::Workspace,
            storage: Storage::Workspace,
        })
    }

    fn is_changed(&self) -> bool {
        match &self.origin {
            Origin::Template { .. } => self.edited != self.base,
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
            Origin::New { worktree_id, .. } => match &self.copy_of {
                Some(source) => Change::Copy {
                    source: source.clone(),
                    base: self.base.clone(),
                    edited: self.edited.clone(),
                    storage: self.storage,
                },
                None => Change::Add {
                    worktree_id: *worktree_id,
                    configuration: self.edited.clone(),
                    storage: self.storage,
                    from_template: self.from_template,
                },
            },
            Origin::Template { worktree_id, .. } => Change::Template {
                worktree_id: *worktree_id,
                base: self.base.clone(),
                edited: self.edited.clone(),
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
            Origin::New { worktree_id, .. } | Origin::Template { worktree_id, .. } => *worktree_id,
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
    /// The parts of “Modify options” that are in view, also while they are empty.
    shown: HashSet<Modifier>,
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
    workspace: WeakEntity<Workspace>,
    form: Option<Form>,
    /// The changed configurations that are not shown at the moment.
    drafts: Vec<Draft>,
    /// The stored configurations that are deleted when the user saves.
    removed: Vec<ConfigurationId>,
    next_number: usize,
    error: Option<SharedString>,
    is_saving: bool,
    /// The list shows the templates and not the configurations.
    shows_templates: bool,
    collapsed: HashSet<GroupKey>,
    /// The tasks that can run before a launch, by their labels.
    task_labels: HashMap<WorktreeId, Vec<SharedString>>,
    /// The changes of which the user was told that closing drops them.
    warned_about: Option<UnsavedChanges>,
    options_menu: PopoverMenuHandle<ContextMenu>,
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
        let workspace_handle = workspace.weak_handle();
        workspace.toggle_modal(window, cx, move |window, cx| {
            Self::new(store, workspace_handle, window, cx)
        });
    }

    /// Opens the dialog at a configuration, which is a new temporary one until the user saves it.
    pub(crate) fn open_with(
        workspace: &mut Workspace,
        store: &Entity<RunStore>,
        worktree_id: WorktreeId,
        configuration: RunConfiguration,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if workspace.active_modal::<Self>(cx).is_none() {
            Self::toggle(workspace, store, window, cx);
        }
        let Some(dialog) = workspace.active_modal::<Self>(cx) else {
            return;
        };
        dialog.update(cx, |this, cx| {
            let stored = this
                .store
                .read(cx)
                .referenced(worktree_id, &configuration.reference())
                .map(Draft::of_entry);
            let draft = stored.unwrap_or_else(|| {
                let mut configuration = configuration;
                configuration.is_temporary = false;
                this.new_draft(worktree_id, configuration, Storage::Temporary)
            });
            this.show(draft, window, cx);
        });
    }

    fn new(
        store: Entity<RunStore>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        store.update(cx, |store, cx| store.reload_all(cx));
        let observation = cx.observe_in(&store, window, |this, _, window, cx| {
            this.store_changed(window, cx)
        });
        let list_focus_handle = cx.focus_handle().tab_index(0).tab_stop(true);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            list_focus_handle,
            store,
            workspace,
            form: None,
            drafts: Vec::new(),
            removed: Vec::new(),
            next_number: 1,
            error: None,
            is_saving: false,
            shows_templates: false,
            collapsed: HashSet::default(),
            task_labels: HashMap::default(),
            warned_about: None,
            options_menu: PopoverMenuHandle::default(),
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
        this.load_tasks(cx);
        this
    }

    fn load_tasks(&self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let project = store.project().clone();
        for worktree_id in store.worktree_ids() {
            let tasks = named_tasks(&project, worktree_id, cx);
            cx.spawn(async move |this, cx| {
                let labels = tasks
                    .await
                    .into_iter()
                    .map(|(_, template)| SharedString::from(template.label))
                    .collect();
                // The dialog can be closed by now.
                this.update(cx, |this, cx| {
                    this.task_labels.insert(worktree_id, labels);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn new_draft(
        &mut self,
        worktree_id: WorktreeId,
        configuration: RunConfiguration,
        storage: Storage,
    ) -> Draft {
        let number = self.next_number;
        self.next_number += 1;
        Draft {
            origin: Origin::New {
                worktree_id,
                number,
            },
            copy_of: None,
            from_template: false,
            base: configuration.clone(),
            edited: configuration,
            base_storage: storage,
            storage,
        }
    }

    /// The rows of the list. A configuration in a closed group has none.
    fn rows(&self, cx: &App) -> Vec<ListRow> {
        if self.shows_templates {
            let Some(worktree_id) = self.worktree_id(cx) else {
                return Vec::new();
            };
            return RunConfigurationKind::ALL
                .into_iter()
                .filter(|kind| *kind != RunConfigurationKind::Compound)
                .map(|kind| ListRow::Item {
                    origin: Origin::Template { worktree_id, kind },
                    depth: 0,
                })
                .collect();
        }
        let mut rows = Vec::new();
        let mut open: (Option<String>, Option<GroupKey>) = (None, None);
        for (origin, draft) in self.sorted_drafts(cx) {
            let type_label = type_name(&draft.edited).to_string();
            let type_key = (type_label.clone(), None);
            if open.0.as_ref() != Some(&type_label) {
                rows.push(ListRow::Group {
                    is_expanded: !self.collapsed.contains(&type_key),
                    key: type_key.clone(),
                    depth: 0,
                });
                open = (Some(type_label.clone()), None);
            }
            if self.collapsed.contains(&type_key) {
                continue;
            }
            let folder_key = draft
                .edited
                .folder
                .clone()
                .filter(|_| draft.storage != Storage::Temporary)
                .map(|folder| (type_label, Some(folder)));
            let mut depth = 1;
            if let Some(key) = folder_key {
                let is_expanded = !self.collapsed.contains(&key);
                if open.1.as_ref() != Some(&key) {
                    rows.push(ListRow::Group {
                        key: key.clone(),
                        depth: 1,
                        is_expanded,
                    });
                    open.1 = Some(key);
                }
                if !is_expanded {
                    continue;
                }
                depth = 2;
            }
            rows.push(ListRow::Item { origin, depth });
        }
        rows
    }

    /// The configurations by type. In a type the folders come first and the temporary ones last.
    fn sorted_drafts(&self, cx: &App) -> Vec<(Origin, Draft)> {
        let mut drafts = self
            .all_origins(cx)
            .into_iter()
            .filter_map(|origin| {
                let draft = match &self.form {
                    Some(form) if form.draft.origin == origin => form.draft.clone(),
                    _ => self.draft(&origin, cx)?,
                };
                Some((origin, draft))
            })
            .collect::<Vec<_>>();
        // Stable, so the order of the store stays within a folder.
        drafts.sort_by_cached_key(|(_, draft)| {
            let configuration = &draft.edited;
            let is_temporary = draft.storage == Storage::Temporary;
            (
                configuration.kind.is_none(),
                type_name(configuration).to_lowercase(),
                is_temporary,
                configuration.folder.is_none() && !is_temporary,
                configuration
                    .folder
                    .as_ref()
                    .filter(|_| !is_temporary)
                    .map(|folder| folder.to_lowercase()),
            )
        });
        drafts
    }

    /// What the arrows go through.
    fn origins(&self, cx: &App) -> Vec<Origin> {
        self.rows(cx)
            .into_iter()
            .filter_map(|row| match row {
                ListRow::Item { origin, .. } => Some(origin),
                ListRow::Group { .. } => None,
            })
            .collect()
    }

    fn worktree_id(&self, cx: &App) -> Option<WorktreeId> {
        match &self.form {
            Some(form) => Some(form.draft.worktree_id()),
            None => self.store.read(cx).worktree_ids().first().copied(),
        }
    }

    /// The stored configurations, then the new ones.
    fn all_origins(&self, cx: &App) -> Vec<Origin> {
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
            .filter(|origin| {
                !origins.contains(origin) && !matches!(origin, Origin::Template { .. })
            })
            .collect::<Vec<_>>();
        others.sort_by_key(|origin| match origin {
            Origin::Stored(_) | Origin::Template { .. } => 0,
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
                Origin::Template { worktree_id, kind } => Draft::of_template(
                    *worktree_id,
                    self.store.read(cx).template(*worktree_id, *kind),
                ),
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
            Origin::Template { worktree_id, kind } => {
                self.store.read(cx).template(*worktree_id, *kind) != draft.base
            }
            Origin::New { .. } => false,
        };
        let shown = draft
            .edited
            .kind
            .into_iter()
            .flat_map(modifiers)
            .map(|(_, modifier)| modifier)
            .filter(|modifier| {
                *modifier == Modifier::Environment || modifier.has_content(&draft.edited)
            })
            .collect();
        Form {
            draft,
            name,
            folder,
            fields,
            variables,
            shown,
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
                Origin::Template { worktree_id, kind } => {
                    let template = self.store.read(cx).template(*worktree_id, *kind);
                    (template != form.draft.base && !form.draft.is_changed())
                        .then(|| Draft::of_template(*worktree_id, template))
                        .flatten()
                }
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
            let row = self.rows(cx).iter().position(|row| match row {
                ListRow::Item { origin: other, .. } => other == origin,
                ListRow::Group { .. } => false,
            });
            if let Some(row) = row {
                self.list_scroll_handle.scroll_to_item(row);
            }
        }
    }

    fn add(&mut self, kind: RunConfigurationKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(worktree_id) = self.worktree_id(cx) else {
            self.error = Some("Open a folder first.".into());
            cx.notify();
            return;
        };
        self.shows_templates = false;
        let configuration = self.store.read(cx).template(worktree_id, kind);
        let mut draft = self.new_draft(worktree_id, configuration, Storage::Workspace);
        draft.from_template = true;
        self.show(draft, window, cx);
        self.focus_name(window, cx);
    }

    fn focus_name(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.form {
            let focus_handle = form.name.input.focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
    }

    /// Adds a copy of the shown configuration, with what the user has changed in it so far.
    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.collect(cx);
        let Some(shown) = self.form.as_ref().map(|form| form.draft.clone()) else {
            return;
        };
        let name = {
            let names = self
                .sorted_drafts(cx)
                .into_iter()
                .map(|(_, draft)| draft.edited.name)
                .collect::<Vec<_>>();
            unused_name(&shown.edited.name, &names)
        };
        let mut configuration = shown.edited.clone();
        configuration.name = name;
        configuration.is_temporary = false;
        let storage = match shown.storage {
            Storage::Temporary => Storage::Workspace,
            storage => storage,
        };
        let mut draft = self.new_draft(shown.worktree_id(), configuration, storage);
        draft.copy_of = match shown.origin {
            Origin::Stored(id) => Some(id),
            Origin::New { .. } | Origin::Template { .. } => shown.copy_of,
        };
        if draft.copy_of.is_some() {
            draft.base = shown.base;
        } else {
            draft.from_template = shown.from_template;
        }
        self.show(draft, window, cx);
        self.focus_name(window, cx);
    }

    /// Moves the shown configuration into a new folder and lets the user name it.
    fn add_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self
            .sorted_drafts(cx)
            .into_iter()
            .filter_map(|(_, draft)| draft.edited.folder)
            .collect::<Vec<_>>();
        let name = if folders.iter().any(|folder| folder == "New Folder") {
            unused_name("New Folder", &folders)
        } else {
            "New Folder".to_string()
        };
        let Some(form) = &self.form else {
            return;
        };
        form.folder.input.update(cx, |input, cx| {
            input.set_text(&name, window, cx);
        });
        let focus_handle = form.folder.input.focus_handle(cx);
        window.focus(&focus_handle, cx);
        self.collect(cx);
        cx.notify();
    }

    fn toggle_templates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_form(cx);
        self.shows_templates = !self.shows_templates;
        self.show_first(window, cx);
        cx.notify();
    }

    fn toggle_group(&mut self, key: GroupKey, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        cx.notify();
    }

    /// The stored configuration that the dialog shows, when it can start.
    fn shown_entry<'a>(&self, cx: &'a App) -> Option<&'a Entry> {
        let Origin::Stored(id) = self.current()? else {
            return None;
        };
        self.store.read(cx).entry(id)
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
    fn save(&mut self, after: AfterSave, window: &mut Window, cx: &mut Context<Self>) {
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
            .find(|draft| {
                draft.is_changed()
                    && draft.edited.name.trim().is_empty()
                    && !matches!(draft.origin, Origin::Template { .. })
            })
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
            self.finish(after, current, window, cx);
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
                        if current.as_ref() == Some(&draft.origin)
                            && !matches!(draft.origin, Origin::Template { .. })
                        {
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
                    if let Origin::Template { worktree_id, kind } = &draft.origin {
                        let template = store.template(*worktree_id, *kind);
                        draft.edited = draft.edited.rebased(&draft.base, &template);
                        draft.base = template;
                        continue;
                    }
                    let Origin::Stored(id) = draft.origin.clone() else {
                        continue;
                    };
                    draft.rebase(store.entry(&id), this.next_number);
                    this.next_number += 1;
                    if current == Some(Origin::Stored(id)) {
                        current = Some(draft.origin.clone());
                    }
                }
                if errors.is_empty() && after != AfterSave::Stay {
                    this.finish(after, current, window, cx);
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

    /// Closes the dialog, and starts what it showed when the user asked for that.
    fn finish(
        &mut self,
        after: AfterSave,
        current: Option<Origin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if after == AfterSave::Stay {
            return;
        }
        if let (AfterSave::Run(mode), Some(Origin::Stored(id))) = (after, current) {
            let workspace = self.workspace.clone();
            let store = self.store.clone();
            // The focus goes back first.
            window.defer(cx, move |window, cx| {
                store.update(cx, |store, cx| store.select(&id, cx));
                workspace
                    .update(cx, |workspace, cx| {
                        run(workspace, &store, &id, mode, window, cx)
                    })
                    .log_err();
            });
        }
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    /// Checks or unchecks an entry of “Modify options”. It asks before it drops what is filled in.
    fn choose_modifier(&mut self, modifier: Modifier, window: &mut Window, cx: &mut Context<Self>) {
        self.collect(cx);
        let Some(form) = &mut self.form else {
            return;
        };
        let configuration = &form.draft.edited;
        let Some(kind) = configuration.kind else {
            return;
        };
        if let Some(is_on) = modifier.switch(configuration) {
            modifier.set_switch(&mut form.draft.edited, !is_on);
        } else if !form.shown.contains(&modifier) && !modifier.has_content(configuration) {
            form.shown.insert(modifier);
        } else if let Some(detail) = modifier.what_it_drops(configuration) {
            let origin = form.draft.origin.clone();
            let answer = window.prompt(
                PromptLevel::Warning,
                &format!("Remove “{}”?", modifier.label(kind)),
                Some(&detail),
                &["Remove", "Cancel"],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if answer.await == Ok(0) {
                    this.update_in(cx, |this, window, cx| {
                        if this.current() == Some(&origin) {
                            this.take_away(modifier, window, cx);
                        }
                    })
                    .log_err();
                }
            })
            .detach();
        } else {
            self.take_away(modifier, window, cx);
        }
        cx.notify();
    }

    fn take_away(&mut self, modifier: Modifier, window: &mut Window, cx: &mut Context<Self>) {
        // The fields are made anew from the draft, or their texts would come back into it.
        if self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.list_focus_handle, cx);
        }
        self.collect(cx);
        let Some(mut form) = self.form.take() else {
            return;
        };
        modifier.clear(&mut form.draft.edited);
        let mut shown = form.shown;
        shown.remove(&modifier);
        let mut rebuilt = self.new_form(form.draft, window, cx);
        rebuilt.shown = shown;
        self.form = Some(rebuilt);
        cx.notify();
    }

    fn is_shown(&self, form: &Form, modifier: Modifier) -> bool {
        form.shown.contains(&modifier) || modifier.has_content(&form.draft.edited)
    }

    /// The button “Modify options” with its menu.
    fn render_modify_options(
        &self,
        form: &Form,
        kind: RunConfigurationKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let configuration = &form.draft.edited;
        let entries = modifiers(kind)
            .into_iter()
            .map(|(section, modifier)| {
                let is_checked = modifier
                    .switch(configuration)
                    .unwrap_or_else(|| self.is_shown(form, modifier));
                (section, modifier, modifier.label(kind), is_checked)
            })
            .collect::<Vec<_>>();
        let dialog = cx.entity().downgrade();
        PopoverMenu::new("modify-options")
            .with_handle(self.options_menu.clone())
            .trigger(
                Button::new("modify-options-button", "Modify options")
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::Small))
                    .label_size(LabelSize::Small)
                    .color(Color::Accent)
                    .tab_index(0isize)
                    .key_binding(KeyBinding::for_action(&ModifyOptions, cx)),
            )
            .menu(move |window, cx| {
                let entries = entries.clone();
                let dialog = dialog.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let mut current_section = "";
                    for (section, modifier, label, is_checked) in entries {
                        if section != current_section {
                            menu = menu.header(section);
                            current_section = section;
                        }
                        let dialog = dialog.clone();
                        menu = menu.toggleable_entry(
                            label,
                            is_checked,
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                dialog
                                    .update(cx, |this, cx| {
                                        this.choose_modifier(modifier, window, cx)
                                    })
                                    .log_err();
                            },
                        );
                    }
                    menu
                }))
            })
    }

    /// What is switched on, each with a button that switches it off.
    fn render_switches(
        &self,
        configuration: &RunConfiguration,
        kind: RunConfigurationKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .flex_wrap()
            .gap(Metrics::get(cx).dialog_button_gap.rems())
            .children(
                modifiers(kind)
                    .into_iter()
                    .filter(|(_, modifier)| modifier.switch(configuration) == Some(true))
                    .enumerate()
                    .map(|(index, (_, modifier))| {
                        Button::new(("option-on", index), modifier.label(kind))
                            .for_dialog()
                            .style(ButtonStyle::Outlined)
                            .label_size(LabelSize::Small)
                            .end_icon(Icon::new(IconName::Close).size(IconSize::XSmall))
                            .tab_index(0isize)
                            .tooltip(Tooltip::text("Switch off"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_modifier(modifier, window, cx)
                            }))
                    }),
            )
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
        let rows = self.rows(cx);
        if rows.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .child(Label::new("No run configurations").color(Color::Muted)),
            );
        }
        for (index, row) in rows.into_iter().enumerate() {
            let (origin, depth) = match row {
                ListRow::Item { origin, depth } => (origin, depth),
                ListRow::Group {
                    key,
                    depth,
                    is_expanded,
                } => {
                    list = list.child(self.render_group(index, key, depth, is_expanded, cx));
                    continue;
                }
            };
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
                Origin::Template { kind, .. } => kind.display_name().to_string(),
                Origin::New { .. } if draft.edited.name.is_empty() => {
                    format!("New {} configuration", type_name(&draft.edited))
                }
                Origin::New { .. } => draft.edited.name.clone(),
            };
            let is_temporary = draft.storage == Storage::Temporary;
            let can_run = entry.can_run();
            list = list.child(
                ListItem::new(("run-configuration", index))
                    .aria_label(label.clone())
                    .rounded()
                    .indent_level(depth)
                    .indent_step_size(metrics.tree_indent.pixels())
                    .toggle_state(is_current)
                    .focused(is_current && is_focused)
                    .start_slot(kind_icon(&entry))
                    .child(
                        Label::new(label)
                            .single_line()
                            .truncate()
                            .when(draft.is_changed(), |label| label.italic())
                            .color(if !can_run {
                                Color::Disabled
                            } else if is_temporary {
                                Color::Muted
                            } else {
                                Color::Default
                            }),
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

    fn render_group(
        &self,
        index: usize,
        key: GroupKey,
        depth: usize,
        is_expanded: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let label = key.1.clone().unwrap_or_else(|| key.0.clone());
        ListItem::new(("run-configuration-group", index))
            .aria_label(label.clone())
            .rounded()
            .indent_level(depth)
            .indent_step_size(Metrics::get(cx).tree_indent.pixels())
            .start_slot(Disclosure::new(
                ("run-configuration-disclosure", index),
                is_expanded,
            ))
            .child(
                Label::new(label)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .single_line()
                    .truncate(),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(key.clone(), cx)))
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
        let is_template = self
            .form
            .as_ref()
            .is_some_and(|form| matches!(form.draft.origin, Origin::Template { .. }));
        let can_change = can_remove && !is_template;
        let metrics = Metrics::get(cx);
        let icon_button = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .tab_index(0isize)
                .aria_label(label)
                .tooltip(Tooltip::text(label))
        };
        v_flex()
            .debug_selector(|| "run-configuration-list-buttons".into())
            .flex_none()
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_label_gap.rems())
            .child(
                h_flex()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        DropdownMenu::new("add-run-configuration", "Add", menu)
                            .style(DropdownStyle::Outlined)
                            .tab_index(0),
                    )
                    .child(
                        icon_button(
                            "remove-run-configuration",
                            IconName::Dash,
                            "Remove Configuration",
                        )
                        .disabled(!can_change)
                        .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
                    )
                    .child(
                        icon_button(
                            "copy-run-configuration",
                            IconName::Copy,
                            "Copy Configuration",
                        )
                        .disabled(!can_change)
                        .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
                    )
                    .child(
                        icon_button("new-folder", IconName::FolderAdd, "Move into New Folder")
                            .disabled(!can_change)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_folder(window, cx)),
                            ),
                    ),
            )
            .child(
                Button::new(
                    "edit-templates",
                    if self.shows_templates {
                        "Back to the configurations"
                    } else {
                        "Edit configuration templates…"
                    },
                )
                .label_size(LabelSize::Small)
                .color(Color::Accent)
                .disabled(self.is_saving)
                .tab_index(0isize)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_templates(window, cx))),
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
        let modifier = Modifier::Field(field.name);
        if configuration
            .kind
            .is_some_and(|kind| optional_fields(kind).contains(&field.name))
            && (field.format == FieldFormat::Toggle || !self.is_shown(form, modifier))
        {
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
        let is_template = matches!(form.draft.origin, Origin::Template { .. });
        content = content.child(
            h_flex()
                .flex_none()
                .justify_between()
                .child(
                    Label::new(kind.display_name())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .when(kind != RunConfigurationKind::Compound, |this| {
                    this.child(self.render_modify_options(form, kind, cx))
                }),
        );
        content = if is_template {
            content.child(
                Label::new(
                    "Templates are used to create new configurations. Changing a template does \
                     not affect the existing ones.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
        } else {
            content
                .child(form.name.input.clone())
                .child(self.render_storage(&form.draft, window, cx))
                .child(form.folder.input.clone())
        };
        for field in kind.fields() {
            content = content.children(self.render_field(form, field, window, cx));
        }
        if kind == RunConfigurationKind::Compound {
            content = content.child(self.render_members(&form.draft, cx));
        } else {
            if self.is_shown(form, Modifier::Environment) {
                content = content.child(self.render_variables(form, cx));
            }
            content = content.child(self.render_switches(configuration, kind, cx));
            if self.is_shown(form, Modifier::BeforeLaunch) {
                content = content.child(self.render_before_launch(&form.draft, window, cx));
            }
        }
        content.into_any_element()
    }

    /// The steps before the launch with buttons to order and remove them, and a menu with more.
    fn render_before_launch(
        &self,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let metrics = Metrics::get(cx);
        let steps = &draft.edited.before_launch;
        let count = steps.len();
        let mut rows = v_flex()
            .gap(metrics.dialog_label_gap.rems())
            .child(Label::new("Before Launch").size(LabelSize::Small));
        if steps.is_empty() {
            rows = rows.child(
                Label::new("There are no tasks to run before launch")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        }
        for (index, step) in steps.iter().enumerate() {
            let (text, color) = describe_step(step);
            let button = |id: &'static str, icon: IconName, label: &'static str| {
                IconButton::new((id, index), icon)
                    .icon_size(IconSize::Small)
                    .tab_index(0isize)
                    .aria_label(label)
                    .tooltip(Tooltip::text(label))
            };
            rows =
                rows.child(
                    h_flex()
                        .gap(metrics.row_icon_gap.rems())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(text).color(color).truncate()),
                        )
                        .child(
                            button("step-up", IconName::ArrowUp, "Move Up")
                                .disabled(index == 0)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.move_step(index, index.saturating_sub(1), cx)
                                })),
                        )
                        .child(
                            button("step-down", IconName::ArrowDown, "Move Down")
                                .disabled(index + 1 == count)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.move_step(index, index + 1, cx)
                                })),
                        )
                        .child(button("remove-step", IconName::Close, "Remove").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.update_draft(
                                    |draft| {
                                        if index < draft.edited.before_launch.len() {
                                            draft.edited.before_launch.remove(index);
                                        }
                                    },
                                    cx,
                                );
                            }),
                        )),
                );
        }
        rows.child(h_flex().child(self.render_add_step(draft, window, cx)))
    }

    fn render_add_step(
        &self,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let own_reference = draft.base.reference();
        let configurations = self
            .store
            .read(cx)
            .entries()
            .filter(|entry| {
                entry.id.worktree_id == draft.worktree_id()
                    && entry.configuration.kind.is_some()
                    && entry.id.place != Place::Temporary
                    && entry.id.reference != own_reference
            })
            .map(|entry| {
                (
                    SharedString::from(format!("Run “{}”", entry.id.reference.name)),
                    BeforeLaunchStep::RunConfiguration(entry.id.reference.clone()),
                )
            })
            .collect::<Vec<_>>();
        let tasks = self
            .task_labels
            .get(&draft.worktree_id())
            .into_iter()
            .flatten()
            .map(|label| (label.clone(), BeforeLaunchStep::Task(label.to_string())))
            .collect::<Vec<_>>();
        let dialog = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            if configurations.is_empty() && tasks.is_empty() {
                return menu.label("There is no other configuration and no task");
            }
            for (title, steps) in [
                ("Run Another Configuration", configurations),
                ("Run a Task", tasks),
            ] {
                if steps.is_empty() {
                    continue;
                }
                menu = menu.header(title);
                for (label, step) in steps {
                    let dialog = dialog.clone();
                    menu = menu.entry(label, None, move |_, cx| {
                        let step = step.clone();
                        dialog
                            .update(cx, |this, cx| {
                                this.update_draft(|draft| draft.edited.before_launch.push(step), cx)
                            })
                            .log_err();
                    });
                }
            }
            menu
        });
        DropdownMenu::new("add-step", "Add", menu)
            .style(DropdownStyle::Outlined)
            .tab_index(0)
    }

    /// Run and Debug, which save first.
    fn render_start_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = self.form.as_ref().map(|form| &form.draft);
        let can_run = !self.is_saving
            && shown.is_some_and(|draft| {
                !matches!(draft.origin, Origin::Template { .. })
                    && draft.edited.kind.is_some()
                    && draft.edited.obstacle.is_none()
            });
        // A new one is known to the store only when it is saved.
        let can_debug = can_run
            && self
                .shown_entry(cx)
                .is_none_or(|entry| can_debug(self.store.read(cx), entry));
        h_flex()
            .gap(Metrics::get(cx).dialog_button_gap.rems())
            .child(
                Button::new("run-configurations-run", "Run")
                    .for_dialog()
                    .start_icon(Icon::new(IconName::PlayOutlined).color(Color::Success))
                    .tab_index(0isize)
                    .disabled(!can_run)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save(AfterSave::Run(Mode::Run), window, cx);
                    })),
            )
            .child(
                Button::new("run-configurations-debug", "Debug")
                    .for_dialog()
                    .start_icon(Icon::new(IconName::Debug))
                    .tab_index(0isize)
                    .disabled(!can_debug)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save(AfterSave::Run(Mode::Debug), window, cx);
                    })),
            )
    }

    fn move_step(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.update_draft(
            |draft| {
                let steps = &mut draft.edited.before_launch;
                if from < steps.len() && to < steps.len() {
                    steps.swap(from, to);
                }
            },
            cx,
        );
    }
}

/// A step before the launch, and whether Feather leaves it out.
fn describe_step(step: &BeforeLaunchStep) -> (String, Color) {
    match step {
        BeforeLaunchStep::RunConfiguration(reference) => {
            (format!("Run “{}”", reference.name), Color::Default)
        }
        BeforeLaunchStep::Task(label) => (format!("Run the task “{label}”"), Color::Default),
        BeforeLaunchStep::DoneByTool => {
            ("Build (Cargo does this itself)".to_string(), Color::Muted)
        }
        BeforeLaunchStep::Unknown(step) => (
            format!("{} (Feather cannot do this and skips it)", step.name),
            Color::Warning,
        ),
    }
}

/// `name (1)`, or the next number that is free.
fn unused_name(name: &str, names: &[String]) -> String {
    let stem = name
        .strip_suffix(')')
        .and_then(|name| name.rsplit_once(" ("))
        .filter(|(_, number)| number.parse::<usize>().is_ok())
        .map_or(name, |(stem, _)| stem);
    (1..=names.len() + 1)
        .map(|number| format!("{stem} ({number})"))
        .find(|name| !names.contains(name))
        .unwrap_or_else(|| format!("{stem} (copy)"))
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
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &ModifyOptions, window, cx| {
                this.options_menu.toggle(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.save(AfterSave::Close, window, cx);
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
                    ModalFooter::new()
                        .start_slot(self.render_start_buttons(cx))
                        .end_slot(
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
                                            this.save(AfterSave::Stay, window, cx);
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
                                            this.save(AfterSave::Close, window, cx);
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
        } else if label == "Folder" {
            &form.folder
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

    /// The rows with their depths as spaces.
    pub fn row_labels(&self, cx: &App) -> Vec<String> {
        self.rows(cx)
            .into_iter()
            .map(|row| match row {
                ListRow::Group { key, depth, .. } => {
                    format!("{}[{}]", " ".repeat(depth), key.1.unwrap_or(key.0))
                }
                ListRow::Item { origin, depth } => format!(
                    "{}{}",
                    " ".repeat(depth),
                    self.sorted_drafts(cx)
                        .into_iter()
                        .find(|(other, _)| *other == origin)
                        .map(|(_, draft)| draft.edited.name)
                        .unwrap_or_default()
                ),
            })
            .collect()
    }

    /// The entries of “Modify options” with their check marks.
    pub fn options(&self) -> Vec<(&'static str, bool)> {
        let Some(form) = &self.form else {
            return Vec::new();
        };
        let configuration = &form.draft.edited;
        configuration
            .kind
            .into_iter()
            .flat_map(|kind| {
                modifiers(kind).into_iter().map(move |(_, modifier)| {
                    let is_checked = modifier
                        .switch(configuration)
                        .unwrap_or_else(|| self.is_shown(form, modifier));
                    (modifier.label(kind), is_checked)
                })
            })
            .collect()
    }

    pub fn choose_option(&mut self, label: &str, window: &mut Window, cx: &mut Context<Self>) {
        let modifier = self
            .form
            .as_ref()
            .and_then(|form| form.draft.edited.kind)
            .and_then(|kind| {
                modifiers(kind)
                    .into_iter()
                    .map(|(_, modifier)| modifier)
                    .find(|modifier| modifier.label(kind) == label)
            });
        if let Some(modifier) = modifier {
            self.choose_modifier(modifier, window, cx);
        }
    }

    pub fn copy_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy(window, cx);
    }

    pub fn move_into_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_folder(window, cx);
    }

    pub fn change_steps(
        &mut self,
        change: impl FnOnce(&mut Vec<BeforeLaunchStep>),
        cx: &mut Context<Self>,
    ) {
        self.update_draft(|draft| change(&mut draft.edited.before_launch), cx);
    }

    pub fn show_template(
        &mut self,
        kind: RunConfigurationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_templates(window, cx);
        if let Some(worktree_id) = self.worktree_id(cx) {
            self.select(&Origin::Template { worktree_id, kind }, window, cx);
        }
    }

    pub fn add_of_kind(
        &mut self,
        kind: RunConfigurationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add(kind, window, cx);
    }

    pub fn save_and_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(AfterSave::Run(Mode::Run), window, cx);
    }
}
