//! Feather: reads the `.idea` folder of a worktree root and hands what it says to the parts of the
//! project that use it. `feather_idea` interprets the files; this module only reads, and it never
//! opens a file that the project names outside its own folder.

use crate::{
    project_settings::{SettingsObserver, SettingsObserverEvent, SettingsObserverMode},
    trusted_worktrees::TrustedWorktrees,
};
use anyhow::{Context as _, Result};
use collections::{BTreeMap, HashMap, HashSet};
use feather_idea::{
    IdeaDocument,
    code_style::{self, CodeScheme, IndentOptions, Setting},
    feather::{self, FeatherComponent},
    paths::{PathMacros, module_directory_of, project_directory_of, rider_solution},
    project::{self as idea_project, Module, ProjectSdk, SourceFolderKind, Vcs, VcsMapping},
};
use fs::Fs;
use futures::{FutureExt as _, StreamExt as _, future::Shared};
use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use language::{
    LanguageName,
    idea_code_style::{CodeStyle, ProjectCodeStyle},
};
use settings::{InvalidSettingsError, LocalSettingsKind, LocalSettingsPath, ProjectFolder};
use std::{
    cmp::Reverse,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
};
use util::{
    ResultExt as _,
    paths::{PathStyle, home_dir},
    rel_path::RelPath,
};
use worktree::{UpdatedEntriesSet, Worktree, WorktreeId};

pub(crate) const IDEA_FOLDER: &str = ".idea";
const FEATHER_FILE: &str = "feather.xml";
const PYTHON_SDK_TYPE: &str = "Python SDK";
const WATCHED_FILES: &[&str] = &[
    FEATHER_FILE,
    "codeStyleConfig.xml",
    "Project.xml",
    "misc.xml",
    "modules.xml",
    "vcs.xml",
];

const MAX_TAB_SIZE: u32 = 128;
const MAX_RIGHT_MARGIN: u32 = 1000;

/// JetBrains' language names, and what the same languages are called here. Only languages for which
/// JetBrains IDEs have a code style of their own belong here.
const LANGUAGES: &[(&str, &[&str])] = &[
    ("CSS", &["CSS"]),
    ("Dart", &["Dart"]),
    ("Groovy", &["Groovy"]),
    ("HTML", &["HTML"]),
    ("JAVA", &["Java"]),
    ("JSON", &["JSON", "JSONC"]),
    ("JavaScript", &["JavaScript"]),
    ("LESS", &["Less", "LESS"]),
    ("Markdown", &["Markdown"]),
    ("ObjectiveC", &["C", "C++"]),
    ("PHP", &["PHP"]),
    ("Python", &["Python"]),
    ("Rust", &["Rust"]),
    ("SCSS", &["SCSS"]),
    ("SQL", &["SQL"]),
    ("Scala", &["Scala"]),
    ("Shell Script", &["Shell Script"]),
    ("TOML", &["TOML"]),
    ("TypeScript", &["TypeScript", "TSX"]),
    ("Vue", &["Vue.js", "Vue"]),
    ("XML", &["XML"]),
    ("go", &["Go"]),
    ("kotlin", &["Kotlin"]),
    ("protobuf", &["Proto"]),
    ("ruby", &["Ruby"]),
    ("yaml", &["YAML"]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderKind {
    ContentRoot,
    Source,
    Test,
    Resource,
    TestResource,
    Excluded,
}

/// The folders that the modules of a project give a meaning to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleFolders(BTreeMap<Arc<RelPath>, FolderKind>);

impl ModuleFolders {
    /// The kind of exactly this folder.
    pub fn kind(&self, folder: &RelPath) -> Option<FolderKind> {
        self.0.get(folder).copied()
    }

    /// The kind of the closest such folder at or above a path.
    pub fn enclosing_kind(&self, path: &RelPath) -> Option<FolderKind> {
        if self.0.is_empty() {
            return None;
        }
        path.ancestors().find_map(|ancestor| self.kind(ancestor))
    }

    pub fn of_kind(&self, kind: FolderKind) -> impl Iterator<Item = &Arc<RelPath>> {
        self.0
            .iter()
            .filter(move |(_, other)| **other == kind)
            .map(|(folder, _)| folder)
    }

    pub fn is_excluded(&self, path: &RelPath) -> bool {
        self.enclosing_kind(path) == Some(FolderKind::Excluded)
    }
}

/// What `.idea` says about a worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdeaModel {
    pub folders: ModuleFolders,
    pub project_sdk: Option<ProjectSdk>,
    /// Where a JetBrains IDE on the same computer has that SDK, when it is still there.
    pub project_sdk_home: Option<PathBuf>,
    /// The mapped Git repositories inside the worktree, without one at its root.
    pub git_roots: Vec<Arc<RelPath>>,
}

impl IdeaModel {
    pub fn python_interpreter(&self) -> Option<&PathBuf> {
        let sdk = self.project_sdk.as_ref()?;
        if sdk.sdk_type.as_deref() != Some(PYTHON_SDK_TYPE) {
            return None;
        }
        self.project_sdk_home.as_ref()
    }
}

#[derive(Default)]
pub struct IdeaModels {
    models: HashMap<WorktreeId, Arc<IdeaModel>>,
    may_run_interpreter: HashSet<WorktreeId>,
    loads: HashMap<WorktreeId, IdeaLoad>,
}

#[derive(Clone)]
struct IdeaLoad {
    generation: usize,
    finished: Shared<Task<()>>,
}

impl Global for IdeaModels {}

impl IdeaModels {
    pub fn model(worktree_id: WorktreeId, cx: &App) -> Option<Arc<IdeaModel>> {
        cx.try_global::<Self>()?.models.get(&worktree_id).cloned()
    }

    /// The project's Python interpreter, only when the user trusts the project.
    pub fn trusted_interpreter(worktree_id: WorktreeId, cx: &App) -> Option<PathBuf> {
        let models = cx.try_global::<Self>()?;
        if !models.may_run_interpreter.contains(&worktree_id) {
            return None;
        }
        models
            .models
            .get(&worktree_id)?
            .python_interpreter()
            .cloned()
    }

    fn load(worktree_id: WorktreeId, cx: &App) -> Option<IdeaLoad> {
        cx.try_global::<Self>()?.loads.get(&worktree_id).cloned()
    }
}

pub(crate) fn python_language_name() -> LanguageName {
    LanguageName::new_static("Python")
}

/// Whether `.idea` names the toolchain of a language, trusted or not. Waits until the folder was
/// read. A caller that picks a toolchain on its own must not do so then, because the pick would
/// count as the user's choice from then on.
pub fn names_toolchain(
    worktree: &Entity<Worktree>,
    language_name: &LanguageName,
    cx: &mut App,
) -> Task<bool> {
    if ProjectFolder::get(cx) != ProjectFolder::Idea || *language_name != python_language_name() {
        return Task::ready(false);
    }
    let Some(scan_complete) = worktree
        .read(cx)
        .as_local()
        .map(|worktree| worktree.scan_complete())
    else {
        return Task::ready(false);
    };
    let worktree_id = worktree.read(cx).id();
    cx.spawn(async move |cx| {
        scan_complete.await;
        let mut awaited = None;
        while let Some(load) = cx.update(|cx| IdeaModels::load(worktree_id, cx))
            && awaited != Some(load.generation)
        {
            load.finished.await;
            awaited = Some(load.generation);
        }
        cx.update(|cx| {
            IdeaModels::model(worktree_id, cx)
                .is_some_and(|model| model.python_interpreter().is_some())
        })
    })
}

/// The store and the task inventory name the file of upstream's layout. This gives the file that
/// was read.
pub(crate) fn name_source(path: PathBuf, cx: &App) -> PathBuf {
    match component_behind(&path, cx) {
        Some(_) => feather_file_path().as_std_path().to_path_buf(),
        None => path,
    }
}

pub(crate) fn name_source_of_error(
    result: std::result::Result<(), InvalidSettingsError>,
    cx: &App,
) -> std::result::Result<(), InvalidSettingsError> {
    let named = |component: FeatherComponent, message: String| {
        (
            feather_file_path(),
            format!("{}: {message}", component.name()),
        )
    };
    result.map_err(|error| match error {
        InvalidSettingsError::LocalSettings { path, message } => {
            match component_behind(path.as_std_path(), cx) {
                Some(component) => {
                    let (path, message) = named(component, message);
                    InvalidSettingsError::LocalSettings { path, message }
                }
                None => InvalidSettingsError::LocalSettings { path, message },
            }
        }
        InvalidSettingsError::Tasks { path, message } => match component_behind(&path, cx) {
            Some(component) => {
                let (path, message) = named(component, message);
                InvalidSettingsError::Tasks {
                    path: path.as_std_path().to_path_buf(),
                    message,
                }
            }
            None => InvalidSettingsError::Tasks { path, message },
        },
        InvalidSettingsError::Debug { path, message } => match component_behind(&path, cx) {
            Some(component) => {
                let (path, message) = named(component, message);
                InvalidSettingsError::Debug {
                    path: path.as_std_path().to_path_buf(),
                    message,
                }
            }
            None => InvalidSettingsError::Debug { path, message },
        },
        other => other,
    })
}

fn component_behind(path: &Path, cx: &App) -> Option<FeatherComponent> {
    if ProjectFolder::get(cx) != ProjectFolder::Idea {
        return None;
    }
    let idea = Path::new(IDEA_FOLDER);
    if path == paths::local_settings_file_relative_path().as_std_path() {
        Some(FeatherComponent::Settings)
    } else if path == idea.join(paths::task_file_name()) {
        Some(FeatherComponent::Tasks)
    } else if path == idea.join(paths::debug_task_file_name()) {
        Some(FeatherComponent::Debug)
    } else {
        None
    }
}

pub(crate) fn relative(path: &str) -> Arc<RelPath> {
    RelPath::new(Path::new(path), PathStyle::Unix)
        .map(|path| path.into_arc())
        .log_err()
        .unwrap_or_else(RelPath::empty_arc)
}

pub(crate) fn feather_file_path() -> Arc<RelPath> {
    relative(&format!("{IDEA_FOLDER}/{FEATHER_FILE}"))
}

/// `workspace.xml` is not among these: it is per user and changes all the time.
fn is_watched(path: &RelPath) -> bool {
    path.extension() == Some("iml")
        || path.components().next() == Some(IDEA_FOLDER)
            && path
                .file_name()
                .is_some_and(|name| WATCHED_FILES.contains(&name))
}

type Documents = BTreeMap<PathBuf, IdeaDocument>;
type Problems = BTreeMap<Arc<RelPath>, String>;
type FeatherJson = BTreeMap<&'static str, String>;

/// What the settings observer remembers of one `.idea` folder.
#[derive(Default)]
pub struct IdeaFolder {
    generation: usize,
    /// The last content of each file that could be read.
    documents: Documents,
    problems: Problems,
    feather_json: FeatherJson,
}

struct LoadedFolder {
    documents: Documents,
    problems: Problems,
    feather_json: FeatherJson,
    code_style: Option<ProjectCodeStyle>,
    model: IdeaModel,
}

impl SettingsObserver {
    pub(crate) fn reload_idea_folder(
        &mut self,
        worktree: &Entity<Worktree>,
        changes: &UpdatedEntriesSet,
        cx: &mut Context<Self>,
    ) {
        let SettingsObserverMode::Local(fs) = &self.mode else {
            return;
        };
        if worktree.read(cx).is_single_file()
            || !changes.iter().any(|(path, _, _)| is_watched(path))
        {
            return;
        }

        let fs = fs.clone();
        let root = worktree.read(cx).abs_path();
        let worktree_id = worktree.read(cx).id();
        let folder = self.idea_folders.entry(worktree_id).or_default();
        folder.generation += 1;
        let generation = folder.generation;
        let previous = folder.documents.clone();

        let load = cx.background_spawn(async move { load_folder(fs, &root, previous).await });
        let weak_worktree = worktree.downgrade();
        let finished = cx
            .spawn(async move |this, cx| {
                let loaded = load.await;
                let Some(worktree) = weak_worktree.upgrade() else {
                    return;
                };
                this.update(cx, |this, cx| {
                    this.apply_idea_folder(&worktree, generation, loaded, cx)
                })
                .ok();
            })
            .shared();
        cx.default_global::<IdeaModels>().loads.insert(
            worktree_id,
            IdeaLoad {
                generation,
                finished,
            },
        );
    }

    fn apply_idea_folder(
        &mut self,
        worktree: &Entity<Worktree>,
        generation: usize,
        loaded: LoadedFolder,
        cx: &mut Context<Self>,
    ) {
        let worktree_id = worktree.read(cx).id();
        let Some(folder) = self
            .idea_folders
            .get_mut(&worktree_id)
            .filter(|folder| folder.generation == generation)
        else {
            return;
        };
        folder.documents = loaded.documents;
        let previous_problems = std::mem::replace(&mut folder.problems, loaded.problems.clone());
        let previous_json = std::mem::replace(&mut folder.feather_json, loaded.feather_json);
        let changed_json = [
            FeatherComponent::Settings,
            FeatherComponent::Tasks,
            FeatherComponent::Debug,
        ]
        .into_iter()
        .filter_map(|component| {
            let name = component.name();
            let content = folder.feather_json.get(name);
            (content != previous_json.get(name)).then(|| (component, content.cloned()))
        })
        .map(|(component, content)| {
            let (directory, kind) = match component {
                FeatherComponent::Settings => (RelPath::empty_arc(), LocalSettingsKind::Settings),
                FeatherComponent::Tasks => (relative(IDEA_FOLDER), LocalSettingsKind::Tasks),
                FeatherComponent::Debug => (relative(IDEA_FOLDER), LocalSettingsKind::Debug),
            };
            (LocalSettingsPath::InWorktree(directory), kind, content)
        })
        .collect::<Vec<_>>();

        for path in previous_problems.keys() {
            if !loaded.problems.contains_key(path) {
                cx.emit(SettingsObserverEvent::LocalSettingsUpdated(Ok(path
                    .as_std_path()
                    .to_path_buf())));
            }
        }
        for (path, message) in loaded.problems {
            if previous_problems.get(&path) == Some(&message) {
                continue;
            }
            log::error!("Failed to read {path:?}: {message}");
            cx.emit(SettingsObserverEvent::LocalSettingsUpdated(Err(
                InvalidSettingsError::LocalSettings { path, message },
            )));
        }

        ProjectCodeStyle::set(worktree_id, loaded.code_style, cx);
        let git_roots = loaded.model.git_roots.clone();
        cx.default_global::<IdeaModels>()
            .models
            .insert(worktree_id, Arc::new(loaded.model));
        self.trust_idea_interpreter(worktree_id, cx);
        scan_git_roots(worktree, git_roots, cx);

        if !changed_json.is_empty() {
            self.update_settings(worktree.clone(), changed_json, false, cx);
        }
    }

    pub(crate) fn trust_idea_interpreters(&mut self, cx: &mut Context<Self>) {
        for worktree_id in self.idea_folders.keys().copied().collect::<Vec<_>>() {
            self.trust_idea_interpreter(worktree_id, cx);
        }
    }

    fn trust_idea_interpreter(&self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        // Asking about trust can show the question to the user, so only ask when it matters.
        let has_interpreter = IdeaModels::model(worktree_id, cx)
            .is_some_and(|model| model.python_interpreter().is_some());
        let may_run = has_interpreter
            && match TrustedWorktrees::try_get_global(cx) {
                Some(trusted_worktrees) => trusted_worktrees.update(cx, |trusted_worktrees, cx| {
                    trusted_worktrees.can_trust(&self.worktree_store, worktree_id, cx)
                }),
                None => true,
            };
        let models = cx.default_global::<IdeaModels>();
        if may_run {
            models.may_run_interpreter.insert(worktree_id);
        } else {
            models.may_run_interpreter.remove(&worktree_id);
        }
    }

    pub(crate) fn forget_idea_folder(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        if self.idea_folders.remove(&worktree_id).is_none() {
            return;
        }
        ProjectCodeStyle::set(worktree_id, None, cx);
        let models = cx.default_global::<IdeaModels>();
        models.models.remove(&worktree_id);
        models.may_run_interpreter.remove(&worktree_id);
        models.loads.remove(&worktree_id);
    }
}

/// Loads the mapped repositories that the scan left out because they are too deep or ignored. The
/// scan finds their `.git` by itself once the folder is loaded.
fn scan_git_roots(worktree: &Entity<Worktree>, git_roots: Vec<Arc<RelPath>>, cx: &mut App) {
    if git_roots.is_empty() {
        return;
    }
    let Some(scan_complete) = worktree
        .read(cx)
        .as_local()
        .map(|worktree| worktree.scan_complete())
    else {
        return;
    };
    let worktree = worktree.downgrade();
    cx.spawn(async move |cx| {
        scan_complete.await;
        worktree
            .update(cx, |worktree, _| {
                let Some(worktree) = worktree.as_local() else {
                    return;
                };
                let unloaded = git_roots
                    .into_iter()
                    .filter(|root| {
                        worktree
                            .entry_for_path(root)
                            .is_none_or(|entry| entry.kind.is_unloaded())
                    })
                    .collect::<Vec<_>>();
                if !unloaded.is_empty() {
                    worktree.refresh_entries_for_paths(unloaded);
                }
            })
            .ok();
    })
    .detach();
}

async fn load_folder(fs: Arc<dyn Fs>, root: &Path, previous: Documents) -> LoadedFolder {
    let mut loader = Loader {
        fs: fs.as_ref(),
        root,
        previous,
        documents: Documents::new(),
        problems: Problems::new(),
    };
    let directories = loader.idea_directories().await;
    let feather_json = loader
        .read(
            &root.join(IDEA_FOLDER).join(FEATHER_FILE),
            read_feather_json,
        )
        .await
        .unwrap_or_default();
    let code_style = loader.code_style(&directories).await;
    let folders = loader.module_folders(&directories).await;
    let git_roots = loader.git_roots(&directories).await;
    let project_sdk = loader
        .read_first(&directories, "misc.xml", idea_project::project_sdk)
        .await
        .and_then(|(sdk, _)| sdk);
    let project_sdk_home = match &project_sdk {
        Some(sdk) => sdk_home(fs.as_ref(), sdk).await,
        None => None,
    };
    LoadedFolder {
        documents: loader.documents,
        problems: loader.problems,
        feather_json,
        code_style,
        model: IdeaModel {
            folders,
            project_sdk,
            project_sdk_home,
            git_roots,
        },
    }
}

fn read_feather_json(document: &IdeaDocument) -> Result<FeatherJson> {
    let mut contents = FeatherJson::new();
    for component in [
        FeatherComponent::Settings,
        FeatherComponent::Tasks,
        FeatherComponent::Debug,
    ] {
        let content = feather::json(document, component)
            .with_context(|| format!("component {}", component.name()))?;
        if let Some(content) = content {
            contents.insert(component.name(), content);
        }
    }
    Ok(contents)
}

struct Loader<'a> {
    fs: &'a dyn Fs,
    root: &'a Path,
    previous: Documents,
    documents: Documents,
    problems: Problems,
}

impl Loader<'_> {
    /// `.idea` itself, and the folder that Rider keeps for each solution inside it.
    async fn idea_directories(&self) -> Vec<PathBuf> {
        let main = self.root.join(IDEA_FOLDER);
        let mut nested = Vec::new();
        for child in child_paths(self.fs, &main).await {
            let candidate = child.join(IDEA_FOLDER);
            if rider_solution(&candidate.to_string_lossy()).is_some()
                && self.fs.is_dir(&candidate).await
            {
                nested.push(candidate);
            }
        }
        nested.sort();
        nested.insert(0, main);
        nested
    }

    /// `None` stands for a missing file. A file that cannot be read keeps the content it last had,
    /// so a file that is being written or merged changes nothing.
    async fn read<T>(
        &mut self,
        path: &Path,
        reader: impl Fn(&IdeaDocument) -> Result<T>,
    ) -> Option<T> {
        let document = match self.fs.metadata(path).await {
            Ok(None) => return None,
            Ok(Some(metadata)) if metadata.is_dir => return None,
            Ok(Some(_)) => self.fs.load(path).await.and_then(IdeaDocument::parse),
            Err(error) => Err(error),
        };
        let read = document.and_then(|document| {
            let value = reader(&document)?;
            Ok((document, value))
        });
        let (document, value) = match read {
            Ok(read) => read,
            Err(error) => {
                if let Some(path) = self.relative_path(path) {
                    self.problems.insert(path, format!("{error:#}"));
                }
                let document = self.previous.get(path)?.clone();
                let value = reader(&document).log_err()?;
                (document, value)
            }
        };
        self.documents.insert(path.to_path_buf(), document);
        Some(value)
    }

    async fn read_first<T>(
        &mut self,
        directories: &[PathBuf],
        file: &str,
        reader: impl Fn(&IdeaDocument) -> Result<T>,
    ) -> Option<(T, PathMacros)> {
        for directory in directories {
            if let Some(value) = self.read(&directory.join(file), &reader).await {
                let macros = PathMacros {
                    project_directory: project_directory_of(&directory.to_string_lossy()),
                    module_directory: None,
                    user_home: Some(home_dir().to_string_lossy().into_owned()),
                };
                return Some((value, macros));
            }
        }
        None
    }

    /// `None` for a path outside the worktree.
    fn relative_path(&self, path: impl AsRef<Path>) -> Option<Arc<RelPath>> {
        let path_style = PathStyle::local();
        let relative_path = path_style.strip_prefix(path.as_ref(), self.root).ok()?;
        Some(RelPath::new(relative_path, path_style).ok()?.into_arc())
    }

    async fn code_style(&mut self, directories: &[PathBuf]) -> Option<ProjectCodeStyle> {
        let (per_project, _) = self
            .read_first(
                directories,
                "codeStyles/codeStyleConfig.xml",
                code_style::use_per_project_settings,
            )
            .await?;
        if per_project != Some(Setting::Known(true)) {
            return None;
        }
        let (scheme, _) = self
            .read_first(
                directories,
                "codeStyles/Project.xml",
                code_style::code_scheme,
            )
            .await?;
        Some(project_code_style(&scheme?))
    }

    async fn module_folders(&mut self, directories: &[PathBuf]) -> ModuleFolders {
        let Some((references, macros)) = self
            .read_first(directories, "modules.xml", idea_project::modules)
            .await
        else {
            return ModuleFolders::default();
        };
        let mut modules = Vec::new();
        for reference in references {
            let path = match (&reference.file_path, &reference.file_url) {
                (Some(path), _) => Some(macros.expand(path)),
                (None, Some(url)) => macros.expand_url(url),
                (None, None) => None,
            };
            let Some(path) = path else {
                continue;
            };
            // A project that is not trusted must not make the app open a path of its choice, such
            // as one on a network share.
            let Some(relative_path) = self.relative_path(&path) else {
                log::debug!("The module file {path:?} is outside the project and is not read");
                continue;
            };
            let file = self.root.join(relative_path.as_std_path());
            let Some(module) = self.read(&file, idea_project::module).await else {
                log::debug!("The module file {path:?} is missing");
                continue;
            };
            let macros = PathMacros {
                module_directory: module_directory_of(&path),
                ..macros.clone()
            };
            modules.push((module, macros));
        }
        self.folders_of(&modules)
    }

    fn folders_of(&self, modules: &[(Module, PathMacros)]) -> ModuleFolders {
        let mut folders = BTreeMap::default();
        let mut content_roots = Vec::new();
        let mut source_folders = Vec::new();
        for (module, macros) in modules {
            let resolve = |url: &str| self.relative_path(macros.expand_url(url)?);
            for content in &module.content_roots {
                let excluded = content
                    .excluded_folders
                    .iter()
                    .filter_map(|url| resolve(url))
                    .filter(|path| !path.is_empty())
                    .collect::<Vec<_>>();
                content_roots.extend(resolve(&content.url).filter(|path| !excluded.contains(path)));
                folders.extend(
                    excluded
                        .into_iter()
                        .map(|path| (path, FolderKind::Excluded)),
                );
                for folder in &content.source_folders {
                    let kind = match &folder.kind {
                        SourceFolderKind::Source => FolderKind::Source,
                        SourceFolderKind::Test => FolderKind::Test,
                        SourceFolderKind::Resource => FolderKind::Resource,
                        SourceFolderKind::TestResource => FolderKind::TestResource,
                        SourceFolderKind::Unknown(kind) => {
                            log::debug!("The source folder type {kind:?} is not known");
                            continue;
                        }
                    };
                    source_folders.extend(resolve(&folder.url).map(|path| (path, kind)));
                }
            }
        }
        // A folder that one module excludes can be the root of another module.
        for path in content_roots {
            folders.insert(path, FolderKind::ContentRoot);
        }
        for (path, kind) in source_folders {
            if folders.get(&path) != Some(&FolderKind::Excluded) {
                folders.insert(path, kind);
            }
        }
        ModuleFolders(folders)
    }

    async fn git_roots(&mut self, directories: &[PathBuf]) -> Vec<Arc<RelPath>> {
        let Some((mappings, macros)) = self
            .read_first(directories, "vcs.xml", idea_project::vcs_mappings)
            .await
        else {
            return Vec::new();
        };
        let mut roots = Vec::new();
        for VcsMapping { directory, vcs } in mappings {
            if directory.is_empty() || vcs != Vcs::Git {
                continue;
            }
            let path = macros.expand(&directory);
            match self.relative_path(&path) {
                Some(root) if root.is_empty() => {}
                Some(root) => roots.push(root),
                None => log::info!("The mapped repository {path:?} is outside the project"),
            }
        }
        roots
    }
}

async fn child_paths(fs: &dyn Fs, directory: &Path) -> Vec<PathBuf> {
    if !fs.is_dir(directory).await {
        return Vec::new();
    }
    match fs.read_dir(directory).await {
        Ok(children) => {
            children
                .filter_map(|child| async move { child.log_err() })
                .collect()
                .await
        }
        Err(error) => {
            log::error!("Failed to list {}: {error:#}", directory.display());
            Vec::new()
        }
    }
}

fn project_code_style(scheme: &CodeScheme) -> ProjectCodeStyle {
    let right_margin = number("RIGHT_MARGIN", &scheme.right_margin, MAX_RIGHT_MARGIN);
    let style = |options: Option<&IndentOptions>, right_margin| match options {
        Some(options) => CodeStyle {
            indent_size: number("INDENT_SIZE", &options.indent_size, MAX_TAB_SIZE),
            tab_size: number("TAB_SIZE", &options.tab_size, MAX_TAB_SIZE),
            use_tabs: known("USE_TAB_CHARACTER", &options.use_tab_character),
            right_margin,
        },
        None => CodeStyle {
            right_margin,
            ..CodeStyle::default()
        },
    };

    let mut languages = LANGUAGES
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|name| (LanguageName::new_static(name), style(None, right_margin)))
        .collect::<HashMap<_, _>>();
    for language in &scheme.languages {
        let Some((_, names)) = LANGUAGES
            .iter()
            .find(|(jetbrains_name, _)| *jetbrains_name == language.language)
        else {
            log::debug!(
                "The code style of the language {:?} has no counterpart here",
                language.language
            );
            continue;
        };
        let right_margin =
            number("RIGHT_MARGIN", &language.right_margin, MAX_RIGHT_MARGIN).or(right_margin);
        for name in names.iter() {
            languages.insert(
                LanguageName::new_static(name),
                style(language.indent_options.as_ref(), right_margin),
            );
        }
    }

    ProjectCodeStyle {
        languages,
        file_types: scheme
            .file_type_indent_options
            .iter()
            .map(|(extension, options)| (extension.clone(), style(Some(options), right_margin)))
            .collect(),
        other_files: style(scheme.indent_options.as_ref(), right_margin),
    }
}

fn known<T: Copy>(name: &str, setting: &Option<Setting<T>>) -> Option<T> {
    match setting {
        Some(Setting::Known(value)) => Some(*value),
        Some(Setting::Unknown(value)) => {
            log::debug!("The code style option {name} has the unknown value {value:?}");
            None
        }
        None => None,
    }
}

fn number(name: &str, setting: &Option<Setting<u32>>, max: u32) -> Option<NonZeroU32> {
    known(name, setting)
        .filter(|value| *value <= max)
        .and_then(NonZeroU32::new)
}

/// Looks an SDK up in the tables of the JetBrains IDEs of this computer, the newest version first.
async fn sdk_home(fs: &dyn Fs, sdk: &ProjectSdk) -> Option<PathBuf> {
    let name = sdk.name.as_deref()?;
    let mut products = child_paths(fs, &paths::jetbrains_config_dir()?).await;
    products.sort_by_cached_key(|product| Reverse(product_version(product)));

    let macros = PathMacros {
        user_home: Some(home_dir().to_string_lossy().into_owned()),
        ..PathMacros::default()
    };
    for product in products {
        let table = product.join("options").join("jdk.table.xml");
        if !fs.is_file(&table).await {
            continue;
        }
        let jdks = fs
            .load(&table)
            .await
            .and_then(IdeaDocument::parse)
            .and_then(|document| idea_project::jdks(&document))
            .with_context(|| format!("reading {}", table.display()));
        let Some(jdks) = jdks.log_err() else {
            continue;
        };
        for jdk in jdks {
            if jdk.name.as_deref() != Some(name) || jdk.sdk_type != sdk.sdk_type {
                continue;
            }
            let Some(home) = jdk.home_path.map(|home| macros.expand(&home)) else {
                continue;
            };
            let home = if cfg!(windows) {
                PathBuf::from(home.replace('/', "\\"))
            } else {
                PathBuf::from(home)
            };
            if home.is_absolute() && matches!(fs.metadata(&home).await, Ok(Some(_))) {
                return Some(home);
            }
        }
    }
    log::info!("No JetBrains IDE on this computer has the project SDK {name:?}");
    None
}

/// `[2026, 2]` for `PyCharm2026.2`.
fn product_version(directory: &Path) -> Vec<u32> {
    let name = directory.file_name().unwrap_or_default().to_string_lossy();
    name.trim_start_matches(|character: char| !character.is_ascii_digit())
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect()
}
