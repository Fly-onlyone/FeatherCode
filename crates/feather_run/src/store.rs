//! The run configurations of a project: where they come from, which one is selected, and how they
//! are changed.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use feather_idea::{
    IdeaDocument,
    document::element_children,
    run_configuration::{
        ConfigurationReference, RunConfiguration, RunConfigurationKind, add_configuration,
        add_configuration_from_template, configuration_templates, copy_configuration,
        copy_configuration_as, find_configuration, new_configuration_file, remove_configuration,
        rename_references, run_configurations, run_manager_state, update_configuration,
        update_template,
    },
};
use fs::{Fs, RemoveOptions};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, Subscription, Task, WeakEntity,
};
use project::{Event as ProjectEvent, Project, WorktreeId, workspace_file};
use util::{ResultExt as _, rel_path::RelPath};

use crate::persistence::RunConfigurationsDb;

const PROJECT_FOLDER: &str = ".idea/runConfigurations";
const RUN_FOLDER: &str = ".run";
const RUN_FILE_ENDING: &str = ".run.xml";
const MAX_RUN_FOLDER_DEPTH: usize = 8;
const MAX_TEMPORARY_CONFIGURATIONS: usize = 5;
/// What the database holds instead of a place when the user chose “Current File”.
const CURRENT_FILE: &str = "current file";

/// Where a configuration is stored.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
    /// `.idea/workspace.xml`, which is only for the user of this computer.
    Workspace,
    /// A file of the project, by its path below the project with `/`.
    File(Arc<str>),
    /// Feather's own database.
    Temporary,
}

impl Place {
    /// The text for the database and for the user.
    pub fn name(&self) -> &str {
        match self {
            Self::Workspace => "workspace.xml",
            Self::File(file) => file,
            Self::Temporary => "temporary",
        }
    }

    fn from_name(name: &str) -> Self {
        match name {
            "workspace.xml" => Self::Workspace,
            "temporary" => Self::Temporary,
            file => Self::File(file.into()),
        }
    }
}

/// Where the user wants a configuration to be stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    Workspace,
    ProjectFolder,
    RunFolder,
    Temporary,
}

impl Storage {
    pub fn of(entry: &Entry) -> Self {
        match &entry.id.place {
            // `workspace.xml` holds the temporary configurations of JetBrains IDEs too.
            _ if entry.is_temporary() => Self::Temporary,
            Place::Workspace => Self::Workspace,
            Place::File(file) if file.starts_with(PROJECT_FOLDER) => Self::ProjectFolder,
            Place::File(_) => Self::RunFolder,
            Place::Temporary => Self::Temporary,
        }
    }

    /// Whether a configuration can stay where it is.
    fn includes(self, place: &Place) -> bool {
        match (self, place) {
            (Self::Temporary, _) | (Self::Workspace, Place::Workspace) => true,
            (Self::ProjectFolder, Place::File(file)) => file.starts_with(PROJECT_FOLDER),
            (Self::RunFolder, Place::File(file)) => !file.starts_with(PROJECT_FOLDER),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConfigurationId {
    pub worktree_id: WorktreeId,
    pub place: Place,
    pub reference: ConfigurationReference,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: ConfigurationId,
    pub configuration: RunConfiguration,
}

impl Entry {
    pub fn can_run(&self) -> bool {
        self.configuration.kind.is_some() && self.configuration.obstacle.is_none()
    }

    pub fn is_temporary(&self) -> bool {
        self.id.place == Place::Temporary || self.configuration.is_temporary
    }
}

/// What the dialog wants to have written.
#[derive(Clone, Debug)]
pub enum Change {
    Add {
        worktree_id: WorktreeId,
        configuration: RunConfiguration,
        storage: Storage,
        /// The user made it from the template of its type.
        from_template: bool,
    },
    Update {
        id: ConfigurationId,
        /// The configuration as it was when the user began to edit it.
        base: RunConfiguration,
        edited: RunConfiguration,
        storage: Storage,
    },
    Remove {
        id: ConfigurationId,
    },
    /// A copy with everything in it, also what Feather does not know.
    Copy {
        source: ConfigurationId,
        /// The source as it was when the user copied it.
        base: RunConfiguration,
        edited: RunConfiguration,
        storage: Storage,
    },
    /// The values that new configurations of a type start with, in `.idea/workspace.xml`.
    Template {
        worktree_id: WorktreeId,
        base: RunConfiguration,
        edited: RunConfiguration,
    },
}

type Files = BTreeMap<Place, Vec<RunConfiguration>>;

struct Selection {
    order: i64,
    place: Place,
    reference: ConfigurationReference,
}

struct Root {
    worktree_id: WorktreeId,
    path: Arc<Path>,
    /// What each file last held when it could be read.
    files: Files,
    /// The one that was used last comes first.
    temporaries: Vec<RunConfiguration>,
    entries: Vec<Entry>,
    problems: Vec<String>,
    selection: Option<Selection>,
    /// What `RunManager` has selected.
    selected_in_workspace: Option<String>,
    templates: Vec<RunConfiguration>,
    is_loaded: bool,
    /// The number of the newest load. An older one that ends later has old content.
    generation: usize,
    /// The number of the load that the content is from.
    loaded_generation: usize,
    _load: Task<()>,
}

struct LoadedRoot {
    files: Files,
    problems: Vec<String>,
    selected_in_workspace: Option<String>,
    templates: Vec<RunConfiguration>,
}

pub struct RunStore {
    project: Entity<Project>,
    roots: Vec<Root>,
    _project_subscription: Subscription,
}

#[derive(Default)]
struct RunStores(HashMap<EntityId, WeakEntity<RunStore>>);

impl Global for RunStores {}

impl RunStore {
    /// The store of a project, which lives as long as someone holds it.
    pub fn of_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let project_id = project.entity_id();
        if let Some(store) = cx
            .default_global::<RunStores>()
            .0
            .get(&project_id)
            .and_then(WeakEntity::upgrade)
        {
            return store;
        }
        let store = cx.new(|cx| Self::new(project.clone(), cx));
        let stores = cx.default_global::<RunStores>();
        stores.0.retain(|_, store| store.upgrade().is_some());
        stores.0.insert(project_id, store.downgrade());
        store
    }

    pub(crate) fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let subscription =
            cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| match event {
                ProjectEvent::WorktreeAdded(_) | ProjectEvent::WorktreeRemoved(_) => {
                    this.update_roots(cx)
                }
                ProjectEvent::WorktreeUpdatedEntries(worktree_id, changes)
                    if changes.iter().any(|(path, _, _)| is_watched(path)) =>
                {
                    this.reload(*worktree_id, cx)
                }
                _ => {}
            });
        let mut this = Self {
            project,
            roots: Vec::new(),
            _project_subscription: subscription,
        };
        this.update_roots(cx);
        this
    }

    pub fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// Run configurations are files of this computer.
    pub fn is_supported(&self, cx: &App) -> bool {
        self.project.read(cx).is_local()
    }

    fn update_roots(&mut self, cx: &mut Context<Self>) {
        if !self.is_supported(cx) {
            return;
        }
        let worktrees = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .filter(|worktree| !worktree.read(cx).is_single_file())
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (worktree.id(), worktree.abs_path())
            })
            .collect::<Vec<_>>();
        self.roots
            .retain(|root| worktrees.iter().any(|(id, _)| *id == root.worktree_id));
        for (worktree_id, path) in worktrees {
            if self.root(worktree_id).is_some() {
                continue;
            }
            let database = RunConfigurationsDb::global(cx);
            let key = database_key(&path);
            let temporaries = database
                .temporary_configurations(key.clone())
                .log_err()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|text| configuration_of_text(text).log_err())
                .collect();
            let selection =
                database
                    .selection(key)
                    .log_err()
                    .flatten()
                    .map(|(place, type_id, name, order)| Selection {
                        order,
                        place: Place::from_name(&place),
                        reference: ConfigurationReference { type_id, name },
                    });
            self.roots.push(Root {
                worktree_id,
                path,
                files: Files::new(),
                temporaries,
                entries: Vec::new(),
                problems: Vec::new(),
                selection,
                selected_in_workspace: None,
                templates: Vec::new(),
                is_loaded: false,
                generation: 0,
                loaded_generation: 0,
                _load: Task::ready(()),
            });
            self.reload(worktree_id, cx);
        }
        cx.notify();
    }

    fn root(&self, worktree_id: WorktreeId) -> Option<&Root> {
        self.roots
            .iter()
            .find(|root| root.worktree_id == worktree_id)
    }

    fn root_mut(&mut self, worktree_id: WorktreeId) -> Option<&mut Root> {
        self.roots
            .iter_mut()
            .find(|root| root.worktree_id == worktree_id)
    }

    /// Reads everything again. Nothing reports a change of `workspace.xml`, so this has to run
    /// before the user sees the list.
    pub fn reload_all(&mut self, cx: &mut Context<Self>) {
        for worktree_id in self
            .roots
            .iter()
            .map(|root| root.worktree_id)
            .collect::<Vec<_>>()
        {
            self.reload(worktree_id, cx);
        }
    }

    fn reload(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        let load = self.start_load(worktree_id, cx);
        if let Some(root) = self.root_mut(worktree_id) {
            root._load = load;
        }
    }

    fn start_load(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) -> Task<()> {
        let fs = self.project.read(cx).fs().clone();
        let Some(root) = self.root_mut(worktree_id) else {
            return Task::ready(());
        };
        root.generation += 1;
        let generation = root.generation;
        let path = root.path.clone();
        let previous = root.files.clone();
        let load =
            cx.background_spawn(async move { load_root(fs.as_ref(), &path, previous).await });
        cx.spawn(async move |this, cx| {
            let loaded = load.await;
            this.update(cx, |this, cx| {
                if let Some(root) = this
                    .root_mut(worktree_id)
                    .filter(|root| root.generation == generation)
                {
                    for problem in &loaded.problems {
                        if !root.problems.contains(problem) {
                            log::warn!("{problem}");
                        }
                    }
                    root.files = loaded.files;
                    root.problems = loaded.problems;
                    root.selected_in_workspace = loaded.selected_in_workspace;
                    root.templates = loaded.templates;
                    root.is_loaded = true;
                    root.loaded_generation = generation;
                    root.update_entries();
                    cx.notify();
                }
            })
            .ok();
        })
    }

    pub fn is_loaded(&self) -> bool {
        self.roots.iter().all(|root| root.is_loaded)
    }

    /// Whether every load has ended. A reload keeps the old content until then.
    pub fn is_up_to_date(&self) -> bool {
        self.roots
            .iter()
            .all(|root| root.is_loaded && root.loaded_generation == root.generation)
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.roots.iter().flat_map(|root| &root.entries)
    }

    pub fn entry(&self, id: &ConfigurationId) -> Option<&Entry> {
        self.entries().find(|entry| entry.id == *id)
    }

    /// The configuration that another one of the same project names.
    pub fn referenced(
        &self,
        worktree_id: WorktreeId,
        reference: &ConfigurationReference,
    ) -> Option<&Entry> {
        self.root(worktree_id)?
            .entries
            .iter()
            .filter(|entry| entry.id.reference == *reference)
            .min_by_key(|entry| entry.is_temporary())
    }

    /// The files that cannot be read, as sentences.
    pub fn problems(&self) -> impl Iterator<Item = &str> {
        self.roots
            .iter()
            .flat_map(|root| &root.problems)
            .map(String::as_str)
    }

    /// The roots to which a configuration can be added.
    pub fn worktree_ids(&self) -> Vec<WorktreeId> {
        self.roots.iter().map(|root| root.worktree_id).collect()
    }

    pub fn root_path(&self, worktree_id: WorktreeId) -> Option<Arc<Path>> {
        self.root(worktree_id).map(|root| root.path.clone())
    }

    /// The name to show, with the place where two configurations have the same name.
    pub fn label(&self, entry: &Entry) -> String {
        let name = &entry.configuration.name;
        let has_namesake = self
            .entries()
            .any(|other| other.id != entry.id && other.configuration.name == *name);
        if has_namesake {
            format!(
                "{name} ({}, {})",
                type_name(&entry.configuration),
                entry.id.place.name()
            )
        } else {
            name.clone()
        }
    }

    /// What the user chose last. Until then, and when that is gone, what a JetBrains IDE has
    /// selected, and then the first one that can run.
    pub fn selected(&self) -> Option<&Entry> {
        if self.has_chosen_current_file() {
            return None;
        }
        self.roots
            .iter()
            .filter_map(|root| {
                let selection = root.selection.as_ref()?;
                let entry = root
                    .entries
                    .iter()
                    .filter(|entry| entry.id.reference == selection.reference)
                    .max_by_key(|entry| entry.id.place == selection.place)?;
                Some((selection.order, entry))
            })
            .max_by_key(|(order, _)| *order)
            .map(|(_, entry)| entry)
            .or_else(|| self.roots.iter().find_map(Root::selected_in_workspace))
            .or_else(|| self.entries().find(|entry| entry.can_run()))
    }

    pub(crate) fn has_chosen_current_file(&self) -> bool {
        self.roots
            .iter()
            .filter_map(|root| root.selection.as_ref())
            .max_by_key(|selection| selection.order)
            .is_some_and(|selection| selection.place.name() == CURRENT_FILE)
    }

    /// Whether Run means the file in the active editor tab: when the user chose that, and as long
    /// as nothing else can run.
    pub fn uses_current_file(&self) -> bool {
        self.has_chosen_current_file() || self.is_loaded() && self.selected().is_none()
    }

    pub fn select_current_file(&mut self, cx: &mut Context<Self>) {
        let Some(worktree_id) = self.roots.first().map(|root| root.worktree_id) else {
            return;
        };
        self.select(
            &ConfigurationId {
                worktree_id,
                place: Place::from_name(CURRENT_FILE),
                reference: ConfigurationReference {
                    type_id: String::new(),
                    name: String::new(),
                },
            },
            cx,
        );
    }

    /// What a new configuration of a type starts with.
    pub fn template(
        &self,
        worktree_id: WorktreeId,
        kind: RunConfigurationKind,
    ) -> RunConfiguration {
        self.root(worktree_id)
            .into_iter()
            .flat_map(|root| &root.templates)
            .find(|template| template.kind == Some(kind))
            .cloned()
            .unwrap_or_else(|| RunConfiguration::new(kind, ""))
    }

    pub fn select(&mut self, id: &ConfigurationId, cx: &mut Context<Self>) {
        let order = self
            .roots
            .iter()
            .filter_map(|root| root.selection.as_ref())
            .map(|selection| selection.order)
            .max()
            .unwrap_or(0)
            + 1;
        let Some(root) = self.root_mut(id.worktree_id) else {
            return;
        };
        root.selection = Some(Selection {
            order,
            place: id.place.clone(),
            reference: id.reference.clone(),
        });
        let key = database_key(&root.path);
        let place = id.place.name().to_string();
        let ConfigurationReference { type_id, name } = id.reference.clone();
        let database = RunConfigurationsDb::global(cx);
        db::write_and_log(cx, move || async move {
            database.save_selection(key, place, type_id, name).await
        });
        cx.notify();
    }

    /// Remembers what was started from an editor and selects it. A configuration of the same name
    /// that is stored already is selected instead, as the user may have changed it.
    pub fn add_temporary(
        &mut self,
        worktree_id: WorktreeId,
        configuration: RunConfiguration,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self
            .keep_temporary(worktree_id, configuration, cx)
            .log_err()
        {
            self.select(&id, cx);
        }
    }

    /// The same without selecting it.
    pub fn keep_temporary(
        &mut self,
        worktree_id: WorktreeId,
        configuration: RunConfiguration,
        cx: &mut Context<Self>,
    ) -> Result<ConfigurationId> {
        let reference = configuration.reference();
        let stored = self
            .referenced(worktree_id, &reference)
            .filter(|entry| entry.id.place != Place::Temporary)
            .map(|entry| entry.id.clone());
        if let Some(id) = stored {
            return Ok(id);
        }
        self.put_temporary(worktree_id, configuration, cx)?;
        Ok(ConfigurationId {
            worktree_id,
            place: Place::Temporary,
            reference,
        })
    }

    fn put_temporary(
        &mut self,
        worktree_id: WorktreeId,
        mut configuration: RunConfiguration,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        configuration.is_temporary = false;
        let text = text_of_configuration(&configuration)?;
        let reference = configuration.reference();
        let root = self
            .root_mut(worktree_id)
            .context("the project folder is closed")?;
        root.temporaries
            .retain(|other| other.reference() != reference);
        root.temporaries.insert(0, configuration);
        let dropped = root
            .temporaries
            .split_off(root.temporaries.len().min(MAX_TEMPORARY_CONFIGURATIONS));
        root.update_entries();
        let key = database_key(&root.path);
        let database = RunConfigurationsDb::global(cx);
        db::write_and_log(cx, move || async move {
            for configuration in dropped {
                database
                    .delete_temporary_configuration(
                        key.clone(),
                        configuration.type_id,
                        configuration.name,
                    )
                    .await?;
            }
            database
                .save_temporary_configuration(key, reference.type_id, reference.name, text)
                .await
        });
        cx.notify();
        Ok(())
    }

    fn remove_temporary(
        &mut self,
        worktree_id: WorktreeId,
        reference: &ConfigurationReference,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root_mut(worktree_id) else {
            return;
        };
        root.temporaries
            .retain(|other| other.reference() != *reference);
        root.update_entries();
        let key = database_key(&root.path);
        let ConfigurationReference { type_id, name } = reference.clone();
        let database = RunConfigurationsDb::global(cx);
        db::write_and_log(cx, move || async move {
            database
                .delete_temporary_configuration(key, type_id, name)
                .await
        });
        cx.notify();
    }

    /// Writes a change and reads the files again. Gives the configuration's new place, or `None`
    /// for one that was removed.
    pub fn apply(
        &mut self,
        change: Change,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<ConfigurationId>>> {
        let fs = self.project.read(cx).fs().clone();
        cx.spawn(async move |this, cx| {
            let previous = match &change {
                Change::Add { .. } | Change::Copy { .. } | Change::Template { .. } => None,
                Change::Update { id, .. } | Change::Remove { id } => Some(id.clone()),
            };
            let worktree_id = match &change {
                Change::Add { worktree_id, .. } | Change::Template { worktree_id, .. } => {
                    *worktree_id
                }
                Change::Update { id, .. }
                | Change::Remove { id }
                | Change::Copy { source: id, .. } => id.worktree_id,
            };
            let path = this
                .read_with(cx, |this, _| this.root_path(worktree_id))?
                .context("the project folder is closed")?;
            let (written, temporary) = match write(fs, path, change, cx).await {
                Ok(written) => written,
                Err(error) => {
                    // The dialog compares with what the files hold now.
                    let load = this.update(cx, |this, cx| this.start_load(worktree_id, cx))?;
                    load.await;
                    return Err(error);
                }
            };

            let written = written.map(|(place, reference)| ConfigurationId {
                worktree_id,
                place,
                reference,
            });
            let load = this.update(cx, |this, cx| {
                let was_selected = previous.is_some()
                    && this.selected().map(|entry| &entry.id) == previous.as_ref();
                if let Some(previous) = &previous
                    && previous.place == Place::Temporary
                    && written.as_ref() != Some(previous)
                {
                    this.remove_temporary(worktree_id, &previous.reference, cx);
                }
                if let Some(temporary) = temporary {
                    this.put_temporary(worktree_id, temporary, cx)?;
                }
                if was_selected && let Some(written) = &written {
                    this.select(written, cx);
                }
                anyhow::Ok(this.start_load(worktree_id, cx))
            })??;
            load.await;
            Ok(written)
        })
    }
}

impl Root {
    fn update_entries(&mut self) {
        let mut entries = self
            .files
            .iter()
            .flat_map(|(place, configurations)| {
                configurations
                    .iter()
                    .map(move |configuration| (place.clone(), configuration.clone()))
            })
            .map(|(place, configuration)| self.entry(place, configuration))
            .collect::<Vec<_>>();
        // Folders come first, as in the list of a JetBrains IDE.
        entries.sort_by_cached_key(|entry| {
            let configuration = &entry.configuration;
            (
                configuration.is_temporary,
                configuration.folder.is_none(),
                configuration
                    .folder
                    .as_ref()
                    .map(|name| name.to_lowercase()),
                configuration.name.to_lowercase(),
            )
        });
        entries.extend(
            self.temporaries
                .iter()
                .map(|configuration| self.entry(Place::Temporary, configuration.clone())),
        );
        self.entries = entries;
    }

    fn entry(&self, place: Place, configuration: RunConfiguration) -> Entry {
        Entry {
            id: ConfigurationId {
                worktree_id: self.worktree_id,
                place,
                reference: configuration.reference(),
            },
            configuration,
        }
    }

    /// `RunManager` names the type by its title, which Feather knows only for its own types.
    fn selected_in_workspace(&self) -> Option<&Entry> {
        let selected = self.selected_in_workspace.as_deref()?;
        let title = |entry: &&Entry| {
            entry.configuration.kind.is_some_and(|kind| {
                format!("{}.{}", kind.display_name(), entry.configuration.name) == selected
            })
        };
        self.entries.iter().find(title).or_else(|| {
            self.entries
                .iter()
                .filter(|entry| entry.configuration.kind.is_none())
                .find(|entry| selected.ends_with(&format!(".{}", entry.configuration.name)))
        })
    }
}

/// JetBrains' name for the type, or the id of a type that Feather does not know.
pub(crate) fn type_name(configuration: &RunConfiguration) -> &str {
    configuration
        .kind
        .map_or(configuration.type_id.as_str(), |kind| kind.display_name())
}

fn database_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn text_of_configuration(configuration: &RunConfiguration) -> Result<String> {
    let mut document = new_configuration_file()?;
    add_configuration(&mut document, configuration)?;
    Ok(document.into_text())
}

fn configuration_of_text(text: String) -> Result<RunConfiguration> {
    run_configurations(&IdeaDocument::parse(text)?)?
        .pop()
        .map(|found| found.configuration)
        .context("a temporary run configuration is empty")
}

fn is_watched(path: &RelPath) -> bool {
    let path = path.as_unix_str();
    path.strip_prefix(PROJECT_FOLDER)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| name.ends_with(".xml") && !name.contains('/'))
        || path.starts_with(".run/") && path.ends_with(RUN_FILE_ENDING)
        // A folder can appear or go with its files as one change.
        || matches!(path, PROJECT_FOLDER | RUN_FOLDER)
}

async fn load_root(fs: &dyn Fs, root: &Path, previous: Files) -> LoadedRoot {
    let mut loaded = LoadedRoot {
        files: Files::new(),
        problems: Vec::new(),
        selected_in_workspace: None,
        templates: Vec::new(),
    };
    let workspace = workspace_file::read(fs, root).await.and_then(|document| {
        let Some(document) = document else {
            return Ok((Vec::new(), None, Vec::new()));
        };
        Ok((
            configurations(&document)?,
            run_manager_state(&document)?.selected,
            configuration_templates(&document)?,
        ))
    });
    match workspace {
        Ok((configurations, selected, templates)) => {
            loaded.files.insert(Place::Workspace, configurations);
            loaded.selected_in_workspace = selected;
            loaded.templates = templates;
        }
        Err(error) => loaded.keep_previous(Place::Workspace, &previous, &error),
    }
    for file in configuration_files(fs, root).await {
        let place = Place::File(file.as_str().into());
        let configurations =
            workspace_file::read_file(fs, root, &file)
                .await
                .and_then(|document| match document {
                    Some(document) => configurations(&document),
                    None => Ok(Vec::new()),
                });
        match configurations {
            Ok(configurations) => {
                loaded.files.insert(place, configurations);
            }
            Err(error) => loaded.keep_previous(place, &previous, &error),
        }
    }
    loaded
}

impl LoadedRoot {
    /// A file that is being written or merged keeps the configurations that it last had.
    fn keep_previous(&mut self, place: Place, previous: &Files, error: &anyhow::Error) {
        self.problems.push(format!("{error:#}"));
        if let Some(configurations) = previous.get(&place) {
            self.files.insert(place, configurations.clone());
        }
    }
}

fn configurations(document: &IdeaDocument) -> Result<Vec<RunConfiguration>> {
    Ok(run_configurations(document)?
        .into_iter()
        .map(|found| found.configuration)
        .collect())
}

/// The files with run configurations, by their paths below the project.
async fn configuration_files(fs: &dyn Fs, root: &Path) -> Vec<String> {
    let mut files = child_names(fs, &root.join(PROJECT_FOLDER))
        .await
        .into_iter()
        .filter(|name| name.ends_with(".xml"))
        .map(|name| format!("{PROJECT_FOLDER}/{name}"))
        .collect::<Vec<_>>();
    let mut folders = vec![(RUN_FOLDER.to_string(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        for name in child_names(fs, &root.join(&folder)).await {
            let path = format!("{folder}/{name}");
            if name.ends_with(RUN_FILE_ENDING) {
                files.push(path);
            } else if depth < MAX_RUN_FOLDER_DEPTH && fs.is_dir(&root.join(&path)).await {
                folders.push((path, depth + 1));
            }
        }
    }
    files.sort();
    files
}

async fn child_names(fs: &dyn Fs, folder: &Path) -> Vec<String> {
    if !fs.is_dir(folder).await {
        return Vec::new();
    }
    let Some(mut children) = fs.read_dir(folder).await.log_err() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    while let Some(child) = children.next().await {
        if let Some(child) = child.log_err()
            && let Some(name) = child.file_name()
        {
            names.push(name.to_string_lossy().into_owned());
        }
    }
    names
}

type Written = (
    Option<(Place, ConfigurationReference)>,
    // A temporary configuration that the store has to remember.
    Option<RunConfiguration>,
);

async fn write(
    fs: Arc<dyn Fs>,
    root: Arc<Path>,
    change: Change,
    cx: &mut gpui::AsyncApp,
) -> Result<Written> {
    match change {
        Change::Add {
            configuration,
            storage,
            from_template,
            ..
        } => add(fs, root, configuration, storage, from_template, cx).await,
        Change::Update {
            id,
            base,
            edited,
            storage,
        } => update(fs, root, id.place, base, edited, storage, cx).await,
        Change::Remove { id } => {
            let ConfigurationId {
                place, reference, ..
            } = id;
            if place != Place::Temporary {
                cx.background_spawn(
                    async move { remove(fs.as_ref(), &root, &place, &reference).await },
                )
                .await?;
            }
            Ok((None, None))
        }
        Change::Copy {
            source,
            base,
            edited,
            storage,
        } => {
            if source.place == Place::Temporary || storage == Storage::Temporary {
                return add(fs, root, edited, storage, false, cx).await;
            }
            copy(fs, root, source, base, edited, storage, cx).await
        }
        Change::Template { base, edited, .. } => {
            cx.background_spawn(async move {
                edit(fs.as_ref(), &root, &Place::Workspace, |document| {
                    update_template(document, &base, &edited)
                })
                .await
            })
            .await?;
            Ok((None, None))
        }
    }
}

async fn copy(
    fs: Arc<dyn Fs>,
    root: Arc<Path>,
    source: ConfigurationId,
    base: RunConfiguration,
    mut edited: RunConfiguration,
    storage: Storage,
    cx: &mut gpui::AsyncApp,
) -> Result<Written> {
    edited.is_temporary = false;
    let reference = edited.reference();
    let place = cx
        .background_spawn(async move {
            let fs = fs.as_ref();
            let origin = read(fs, &root, &source.place).await?;
            if find_configuration(&origin, &source.reference)?.is_none() {
                bail!("“{}” is no longer in {}", base.name, source.place.name());
            }
            let place = new_place(fs, &root, storage, &edited.name).await?;
            // The copy has the new name already, and the rest is what the user changed in it.
            let mut renamed = base.clone();
            renamed.name.clone_from(&edited.name);
            renamed.is_temporary = false;
            edit(fs, &root, &place, |document| {
                copy_configuration_as(document, &origin, &source.reference, &edited.name)?;
                update_configuration(document, &renamed, &edited)
            })
            .await?;
            anyhow::Ok(place)
        })
        .await?;
    Ok((Some((place, reference)), None))
}

async fn add(
    fs: Arc<dyn Fs>,
    root: Arc<Path>,
    mut configuration: RunConfiguration,
    storage: Storage,
    from_template: bool,
    cx: &mut gpui::AsyncApp,
) -> Result<Written> {
    let reference = configuration.reference();
    configuration.is_temporary = false;
    if storage == Storage::Temporary {
        return Ok((Some((Place::Temporary, reference)), Some(configuration)));
    }
    let place = cx
        .background_spawn(async move {
            let place = new_place(fs.as_ref(), &root, storage, &configuration.name).await?;
            // The templates are those of `workspace.xml`, whatever file the new one goes into.
            let templates = if from_template {
                workspace_file::read(fs.as_ref(), &root).await?
            } else {
                None
            };
            edit(
                fs.as_ref(),
                &root,
                &place,
                move |document| match &templates {
                    Some(templates) => {
                        add_configuration_from_template(document, templates, &configuration)
                    }
                    None => add_configuration(document, &configuration),
                },
            )
            .await?;
            anyhow::Ok(place)
        })
        .await?;
    Ok((Some((place, reference)), None))
}

async fn update(
    fs: Arc<dyn Fs>,
    root: Arc<Path>,
    place: Place,
    base: RunConfiguration,
    mut edited: RunConfiguration,
    storage: Storage,
    cx: &mut gpui::AsyncApp,
) -> Result<Written> {
    if place == Place::Temporary {
        return add(fs, root, edited, storage, false, cx).await;
    }
    edited.is_temporary &= storage == Storage::Temporary;
    let old_reference = base.reference();
    let new_reference = edited.reference();
    let place = cx
        .background_spawn({
            let new_reference = new_reference.clone();
            async move {
                let fs = fs.as_ref();
                let new_place = if storage.includes(&place) {
                    edit(fs, &root, &place, |document| {
                        update_configuration(document, &base, &edited)
                    })
                    .await?;
                    place
                } else {
                    let source = read(fs, &root, &place).await?;
                    if find_configuration(&source, &old_reference)?.is_none() {
                        bail!("“{}” is no longer in {}", base.name, place.name());
                    }
                    let new_place = new_place(fs, &root, storage, &edited.name).await?;
                    edit(fs, &root, &new_place, |document| {
                        copy_configuration(document, &source, &old_reference)?;
                        update_configuration(document, &base, &edited)
                    })
                    .await?;
                    remove(fs, &root, &place, &old_reference)
                        .await
                        .with_context(|| {
                            format!(
                                "“{}” is now also in {}, because it could not be removed from {}",
                                base.name,
                                new_place.name(),
                                place.name()
                            )
                        })?;
                    new_place
                };
                if new_reference.name != old_reference.name {
                    rename(fs, &root, &old_reference, &new_reference.name).await?;
                }
                anyhow::Ok(new_place)
            }
        })
        .await?;
    Ok((Some((place, new_reference)), None))
}

async fn read(fs: &dyn Fs, root: &Path, place: &Place) -> Result<IdeaDocument> {
    let document = match place {
        Place::Workspace => workspace_file::read(fs, root).await?,
        Place::File(file) => workspace_file::read_file(fs, root, file).await?,
        Place::Temporary => None,
    };
    document.with_context(|| format!("{} is missing", place.name()))
}

async fn edit(
    fs: &dyn Fs,
    root: &Path,
    place: &Place,
    change: impl Fn(&mut IdeaDocument) -> Result<()>,
) -> Result<()> {
    match place {
        Place::Workspace => workspace_file::edit(fs, root, change).await,
        Place::File(file) => {
            workspace_file::edit_file(fs, root, file, new_configuration_file, change).await
        }
        Place::Temporary => Ok(()),
    }
}

async fn remove(
    fs: &dyn Fs,
    root: &Path,
    place: &Place,
    reference: &ConfigurationReference,
) -> Result<()> {
    edit(fs, root, place, |document| {
        remove_configuration(document, reference)
    })
    .await?;
    if let Place::File(file) = place {
        let is_empty = {
            let document = read(fs, root, place).await?;
            let tree = document.tree()?;
            element_children(tree.root_element()).next().is_none()
        };
        if is_empty {
            let options = RemoveOptions {
                recursive: false,
                ignore_if_not_exists: true,
            };
            fs.remove_file(&root.join(&**file), options)
                .await
                .with_context(|| format!("Failed to delete {file}"))?;
        }
    }
    Ok(())
}

/// Other configurations name this one, so they follow its new name.
async fn rename(
    fs: &dyn Fs,
    root: &Path,
    reference: &ConfigurationReference,
    new_name: &str,
) -> Result<()> {
    let places = std::iter::once(Place::Workspace).chain(
        configuration_files(fs, root)
            .await
            .into_iter()
            .map(|file| Place::File(file.into())),
    );
    for place in places {
        // A file that cannot be read is not changed, and the list already says why.
        if read(fs, root, &place).await.is_err() {
            continue;
        }
        edit(fs, root, &place, |document| {
            rename_references(document, reference, new_name).map(|_| ())
        })
        .await
        .with_context(|| {
            format!(
                "“{new_name}” was saved, but {} still names it “{}”",
                place.name(),
                reference.name
            )
        })?;
    }
    Ok(())
}

/// The file for a configuration that is new in a folder.
async fn new_place(fs: &dyn Fs, root: &Path, storage: Storage, name: &str) -> Result<Place> {
    let (folder, ending) = match storage {
        Storage::Workspace => return Ok(Place::Workspace),
        Storage::Temporary => return Ok(Place::Temporary),
        Storage::ProjectFolder => (PROJECT_FOLDER, ".xml"),
        Storage::RunFolder => (RUN_FOLDER, RUN_FILE_ENDING),
    };
    let stem = name
        .trim_end_matches(['.', ' '])
        .chars()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            // JetBrains IDEs keep spaces in the names of `.run` files only.
            ' ' if storage == Storage::ProjectFolder => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect::<String>();
    for number in 0..1000 {
        let file = if number == 0 {
            format!("{folder}/{stem}{ending}")
        } else {
            format!("{folder}/{stem}_{number}{ending}")
        };
        if fs.metadata(&root.join(&file)).await?.is_none() {
            return Ok(Place::File(file.into()));
        }
    }
    bail!("There are too many files named “{stem}” in {folder}")
}

/// Whether a configuration can be debugged: a compound can when one of its members can.
pub(crate) fn can_debug(store: &RunStore, entry: &Entry) -> bool {
    fn check(store: &RunStore, entry: &Entry, seen: &mut Vec<ConfigurationId>) -> bool {
        if !entry.can_run() || seen.contains(&entry.id) {
            return false;
        }
        seen.push(entry.id.clone());
        match entry.configuration.kind {
            Some(RunConfigurationKind::Compound) => {
                entry.configuration.members.iter().any(|member| {
                    store
                        .referenced(entry.id.worktree_id, member)
                        .is_some_and(|member| check(store, member, seen))
                })
            }
            Some(kind) => crate::launch::debug_adapter(kind).is_some(),
            None => false,
        }
    }
    check(store, entry, &mut Vec::new())
}
