//! The changes of a project: which files and lines Git shows as changed, in which changelist they
//! are, and which of them the user has ticked. Ticks and changelists never touch Git's index.

use crate::{
    changelists::{ChangeKind, ChangeLists, ListedLines, lists_of_ranges},
    modules::{self, Module},
    patch::FilePatch,
    shelf::{
        ChosenLines, FileToShelve, Shelf, ShelvedFile, ShelvedList, VersionToShelve, join_renamed,
        read_if_exists, write_all,
    },
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::{BTreeMap, HashMap, HashSet};
use feather_idea::paths::PathMacros;
use fs::{Fs, RemoveOptions};
use futures::lock::Mutex;
use git::{
    repository::{
        AskPassDelegate, ChosenCommit, ChosenFile, CommitOptions, CommitOutcome, FileHunks,
        HunkPart, RepoPath, UnfinishedOperation, UnpushedCommit,
    },
    status::{FileStatus, StatusCode},
};
use gpui::{App, AsyncApp, Context, Entity, EventEmitter, Subscription, Task, TaskExt as _};
use project::{
    Project,
    git_store::{GitStoreEvent, Repository, RepositoryEvent, RepositoryId},
    workspace_file,
};
use std::{
    collections::{BTreeSet, hash_map::DefaultHasher},
    hash::{Hash as _, Hasher as _},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use ui::ToggleState;
use util::{ResultExt as _, paths::home_dir};

const WRITE_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub repository: Entity<Repository>,
    pub repository_id: RepositoryId,
    pub repo_path: RepoPath,
    /// The absolute path with forward slashes, by which changelists know the file.
    pub path: String,
    pub status: FileStatus,
    pub kind: ChangeKind,
}

impl ChangedFile {
    pub fn is_unversioned(&self) -> bool {
        self.status.is_untracked()
    }
}

/// A hunk by its text and by its place in the last commit, so that it is still the same one after
/// an edit somewhere else in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct HunkKey {
    text: u64,
    old_start: usize,
}

type TickedHunks = HashMap<HunkKey, HunkPart>;

/// A line of a changed file, counted from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangedLine {
    /// In the last commit.
    Old(usize),
    /// In the file on disk.
    New(usize),
}

#[derive(Clone, Debug)]
struct Lines {
    hunks: Arc<FileHunks>,
    keys: Vec<HunkKey>,
}

#[derive(Clone, Debug)]
enum LoadedLines {
    /// `None` for a file that can only be taken as a whole.
    Loaded(Option<Lines>),
    Loading,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tick {
    Whole,
    Hunks(TickedHunks),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangesEvent {
    /// The changelists could not be read or written.
    Problem(String),
}

/// What of one repository is committed or shelved.
#[derive(Clone)]
pub struct ChosenChanges {
    pub repository: Entity<Repository>,
    pub repository_id: RepositoryId,
    files: Vec<ChosenChange>,
}

#[derive(Clone)]
struct ChosenChange {
    file: ChangedFile,
    /// `None` for the whole file.
    hunks: Option<TickedHunks>,
}

impl ChosenChanges {
    pub fn files(&self) -> impl Iterator<Item = &ChangedFile> {
        self.files.iter().map(|change| &change.file)
    }

    /// The files of which only some lines are chosen.
    pub fn partial_files(&self) -> impl Iterator<Item = &ChangedFile> {
        self.files
            .iter()
            .filter(|change| change.hunks.is_some())
            .map(|change| &change.file)
    }
}

/// Changes that are on the shelf only for the time of another operation.
pub struct SetAside {
    list: ShelvedList,
    /// The changelists by the paths of the files.
    changelists: HashMap<String, String>,
    replaced: ReplacedFiles,
}

/// What stayed behind of the shelved files that come back as a whole. Nothing but another content
/// says that such a file has got changes of somebody else, which it would undo.
type ReplacedFiles = BTreeMap<PathBuf, u64>;

#[derive(Clone, Default)]
pub struct CommitRequest {
    pub message: String,
    pub options: CommitOptions,
    /// The name and the address, when they are not the ones that Git knows.
    pub author: Option<(String, String)>,
    /// The commit that is amended, when it is not the last one.
    pub target: Option<String>,
}

#[derive(Debug, Default)]
pub struct CommitReport {
    pub outcomes: Vec<(String, CommitOutcome)>,
}

pub struct Changes {
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    root: Option<PathBuf>,
    files: BTreeMap<String, ChangedFile>,
    lists: ChangeLists,
    /// The lists as they are in the project's file.
    stored_lists: ChangeLists,
    lines: HashMap<String, LoadedLines>,
    ticks: HashMap<String, Tick>,
    operations: HashMap<RepositoryId, UnfinishedOperation>,
    /// Git has answered for these at least once. Before that, a missing change means nothing.
    scanned: HashSet<RepositoryId>,
    shelved: Vec<ShelvedList>,
    modules: Vec<Module>,
    /// The changelists that files go to as soon as Git shows a change of them.
    expected: HashMap<String, String>,
    edit_lock: Arc<Mutex<()>>,
    pending_edits: usize,
    line_loads: HashMap<String, Task<()>>,
    repository_loads: HashMap<RepositoryId, Task<()>>,
    write_later: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChangesEvent> for Changes {}

impl Changes {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let subscriptions = vec![
            cx.subscribe(&git_store, |this, _, event, cx| match event {
                GitStoreEvent::RepositoryUpdated(
                    id,
                    RepositoryEvent::StatusesChanged | RepositoryEvent::HeadChanged,
                    _,
                ) => {
                    this.refresh(cx);
                    this.load_repository(*id, cx);
                }
                GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_) => {
                    this.load_everything(cx);
                }
                _ => {}
            }),
            cx.subscribe(&project, |this, project, event, cx| {
                if let project::Event::WorktreeUpdatedEntries(worktree_id, entries) = event
                    && let Some(worktree) = project.read(cx).worktree_for_id(*worktree_id, cx)
                {
                    // The status of a changed file stays the same when it is edited again.
                    let worktree = worktree.read(cx);
                    let edited: Vec<String> = entries
                        .iter()
                        .map(|(path, _, _)| key_of(&worktree.absolutize(path)))
                        .filter(|path| this.lines.contains_key(path))
                        .collect();
                    for path in edited {
                        this.load_lines(&path, cx);
                    }
                }
            }),
        ];
        let mut this = Self {
            fs: project.read(cx).fs().clone(),
            root: None,
            files: BTreeMap::default(),
            lists: ChangeLists::default(),
            stored_lists: ChangeLists::default(),
            lines: HashMap::default(),
            ticks: HashMap::default(),
            operations: HashMap::default(),
            scanned: HashSet::default(),
            shelved: Vec::new(),
            modules: Vec::new(),
            expected: HashMap::default(),
            edit_lock: Arc::default(),
            pending_edits: 0,
            line_loads: HashMap::default(),
            repository_loads: HashMap::default(),
            write_later: None,
            _subscriptions: subscriptions,
            project,
        };
        this.load_everything(cx);
        this
    }

    fn repositories(&self, cx: &App) -> Vec<Entity<Repository>> {
        self.project
            .read(cx)
            .repositories(cx)
            .values()
            .cloned()
            .collect()
    }

    fn load_everything(&mut self, cx: &mut Context<Self>) {
        self.refresh(cx);
        let ids: Vec<RepositoryId> = self
            .project
            .read(cx)
            .repositories(cx)
            .keys()
            .copied()
            .collect();
        for id in ids {
            self.load_repository(id, cx);
        }
        self.reload_files(cx);
    }

    /// Reads what another program may have written: the changelists, the shelf and the modules.
    pub fn reload_files(&mut self, cx: &mut Context<Self>) {
        self.reload_lists(cx).detach();
        self.reload_shelf(cx).detach();
        self.reload_modules(cx);
    }

    /// Asks Git again, and reads the files of the project.
    pub fn refresh_everything(&mut self, cx: &mut Context<Self>) {
        for repository in self.repositories(cx) {
            repository.update(cx, |repository, cx| repository.rescan(cx));
        }
        self.reload_files(cx);
    }

    fn reload_modules(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let fs = self.fs.clone();
        let macros = self.macros();
        cx.spawn(async move |this, cx| {
            let modules = modules::read(fs.as_ref(), &root, &macros).await;
            this.update(cx, |this, cx| {
                // The files are only grouped by the modules, so an error is no reason to stop.
                let modules = modules.log_err().unwrap_or_default();
                if this.modules != modules {
                    this.modules = modules;
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }

    pub fn modules(&self) -> &[Module] {
        &self.modules
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn lists(&self) -> &ChangeLists {
        &self.lists
    }

    pub fn shelved(&self) -> &[ShelvedList] {
        &self.shelved
    }

    pub fn file(&self, path: &str) -> Option<&ChangedFile> {
        self.files.get(path)
    }

    pub fn count(&self) -> usize {
        self.files.len()
    }

    pub fn has_several_repositories(&self, cx: &App) -> bool {
        self.project.read(cx).repositories(cx).len() > 1
    }

    pub fn unversioned(&self) -> impl Iterator<Item = &ChangedFile> {
        self.files.values().filter(|file| file.is_unversioned())
    }

    pub fn conflicted(&self) -> impl Iterator<Item = &ChangedFile> {
        self.files
            .values()
            .filter(|file| file.status.is_conflicted())
    }

    /// The files of a changelist. A file with lines in several lists is in each of them.
    pub fn files_in(&self, list: &str) -> impl Iterator<Item = &ChangedFile> {
        self.files
            .values()
            .filter(|file| !file.is_unversioned())
            .filter(move |file| match self.lists_of_hunks(&file.path) {
                Some(lists) => lists.iter().any(|hunk_list| hunk_list == list),
                None => self.lists.list_of(&file.path).id == list,
            })
    }

    /// The unfinished merges and the like, which make every commit hold all changes.
    pub fn operations(&self) -> impl Iterator<Item = (RepositoryId, UnfinishedOperation)> {
        self.operations
            .iter()
            .map(|(id, operation)| (*id, *operation))
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if !project.is_local() {
            return;
        }
        self.root = project_root(project, cx);
        let mut files = BTreeMap::default();
        for (id, repository) in project.repositories(cx) {
            let snapshot = repository.read(cx);
            for entry in snapshot.cached_status() {
                let Some(kind) = kind_of(entry.status) else {
                    continue;
                };
                let path = key_of(&snapshot.repo_path_to_abs_path(&entry.repo_path));
                files.insert(
                    path.clone(),
                    ChangedFile {
                        repository: repository.clone(),
                        repository_id: *id,
                        repo_path: entry.repo_path,
                        path,
                        status: entry.status,
                        kind,
                    },
                );
            }
        }
        let repositories = project.repositories(cx);
        self.scanned.retain(|id| repositories.contains_key(id));
        self.operations
            .retain(|id, _| repositories.contains_key(id));
        self.files = files;
        self.ticks.retain(|path, _| self.files.contains_key(path));
        self.lines.retain(|path, _| self.files.contains_key(path));
        self.line_loads
            .retain(|path, _| self.files.contains_key(path));
        self.update_lists(cx);
        let loaded: Vec<String> = self.lines.keys().cloned().collect();
        for path in loaded {
            self.load_lines(&path, cx);
        }
        self.move_expected_files(cx);
        cx.notify();
    }

    /// Puts files into the list that was chosen for them before Git had seen their change.
    fn move_expected_files(&mut self, cx: &mut Context<Self>) {
        if self.expected.is_empty() {
            return;
        }
        let mut lists: BTreeMap<String, Vec<(String, ChangeKind)>> = BTreeMap::default();
        for file in self.files.values().filter(|file| !file.is_unversioned()) {
            if let Some(list) = self.expected.remove(&file.path) {
                lists
                    .entry(list)
                    .or_default()
                    .push((file.path.clone(), file.kind));
            }
        }
        if lists.is_empty() {
            return;
        }
        self.edit_lists(
            move |changelists| {
                for (list, files) in &lists {
                    for (path, kind) in files {
                        changelists.move_file(path, *kind, list)?;
                    }
                }
                Ok(())
            },
            cx,
        )
        .detach_and_log_err(cx);
    }

    fn load_repository(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if !project.is_local() {
            return;
        }
        let Some(repository) = project.repositories(cx).get(&id).cloned() else {
            return;
        };
        let operation = repository.update(cx, |repository, _| {
            repository.feather_job("read unfinished operation", None, |git, _| async move {
                Ok(git.unfinished_operation())
            })
        });
        let task = cx.spawn(async move |this, cx| {
            // The job waits for the first scan, which was queued before it.
            let Ok(operation) = operation.await else {
                return;
            };
            this.update(cx, |this, cx| {
                match operation.log_err().flatten() {
                    Some(operation) => this.operations.insert(id, operation),
                    None => this.operations.remove(&id),
                };
                this.scanned.insert(id);
                this.refresh(cx);
            })
            .log_err();
        });
        self.repository_loads.insert(id, task);
    }

    fn macros(&self) -> PathMacros {
        PathMacros {
            project_directory: self
                .root
                .as_ref()
                .map(|root| root.to_string_lossy().into_owned()),
            module_directory: None,
            user_home: Some(home_dir().to_string_lossy().into_owned()),
        }
    }

    // Changelists

    fn listed_changes(&self) -> Vec<(String, ChangeKind)> {
        self.files
            .values()
            .filter(|file| !file.is_unversioned())
            .map(|file| (file.path.clone(), file.kind))
            .collect()
    }

    /// The files of repositories that were scanned and have no change any more.
    fn gone(&self, cx: &App) -> BTreeSet<String> {
        let project = self.project.read(cx);
        let roots: Vec<String> = project
            .repositories(cx)
            .iter()
            .filter(|(id, _)| self.scanned.contains(id))
            .map(|(_, repository)| {
                format!("{}/", key_of(&repository.read(cx).work_directory_abs_path))
            })
            .collect();
        self.lists
            .lists()
            .iter()
            .chain(self.stored_lists.lists())
            .flat_map(|list| list.files.keys())
            .filter(|path| {
                self.files
                    .get(*path)
                    .is_none_or(ChangedFile::is_unversioned)
            })
            .filter(|path| roots.iter().any(|root| path.starts_with(root)))
            .cloned()
            .collect()
    }

    /// Takes over what Git says now, and writes it later when the project's file knows lists.
    fn update_lists(&mut self, cx: &mut Context<Self>) {
        if self.pending_edits > 0 {
            return;
        }
        let gone = self.gone(cx);
        self.lists.forget(|path| gone.contains(path));
        self.lists.settle(&self.listed_changes());
        self.update_listed_lines();
        // One list is what every IDE makes up by itself, so nothing is written for it.
        if self.lists.is_default()
            || self.lists.is_stored_as(&self.stored_lists)
            || self.scanned.is_empty()
        {
            return;
        }
        self.write_later = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WRITE_DELAY).await;
            this.update(cx, |this, cx| {
                this.edit_lists(|_| Ok(()), cx).detach_and_log_err(cx)
            })
            .log_err();
        }));
    }

    /// Lines that moved keep their list.
    fn update_listed_lines(&mut self) {
        let split: Vec<String> = self
            .files
            .keys()
            .filter(|path| self.lists.is_split(path))
            .cloned()
            .collect();
        for path in split {
            if let Some(lines) = self.current_lines(&path)
                && let Some(file) = self.files.get(&path)
            {
                self.lists.set_lines(&path, file.kind, lines).log_err();
            }
        }
    }

    fn current_lines(&self, path: &str) -> Option<Vec<ListedLines>> {
        let lines = self.loaded_lines(path)?;
        let lists = self.lists_of_hunks(path)?;
        Some(
            lines
                .hunks
                .hunks
                .iter()
                .zip(lists)
                .map(|(hunk, list)| ListedLines {
                    old: hunk.old.clone(),
                    new: hunk.new.clone(),
                    list,
                })
                .collect(),
        )
    }

    fn reload_lists(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let Some(root) = self.root.clone() else {
            return Task::ready(());
        };
        let fs = self.fs.clone();
        let macros = self.macros();
        let lock = self.edit_lock.clone();
        cx.spawn(async move |this, cx| {
            let _guard = lock.lock().await;
            let lists = read_lists(fs.as_ref(), &root, &macros).await;
            this.update(cx, |this, cx| this.adopt_lists(lists, cx))
                .log_err();
        })
    }

    fn adopt_lists(&mut self, lists: Result<Option<ChangeLists>>, cx: &mut Context<Self>) {
        // An edit that waits reads the file again and then comes here once more.
        if self.pending_edits > 0 {
            return;
        }
        match lists {
            Ok(Some(lists)) => {
                self.stored_lists = lists.clone();
                self.lists = lists;
            }
            // The lists of a project without a file are only in memory.
            Ok(None) => {}
            Err(error) => cx.emit(ChangesEvent::Problem(format!(
                "The changelists cannot be read: {error:#}"
            ))),
        }
        let split: Vec<String> = self
            .files
            .keys()
            .filter(|path| self.lists.is_split(path) && !self.lines.contains_key(*path))
            .cloned()
            .collect();
        for path in split {
            self.load_lines(&path, cx);
        }
        self.update_lists(cx);
        cx.notify();
    }

    /// Changes the lists in the newest version of the project's file.
    fn edit_lists(
        &mut self,
        change: impl Fn(&mut ChangeLists) -> Result<()> + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let Some(root) = self.root.clone() else {
            return Task::ready(Err(anyhow!("Changelists need a project folder.")));
        };
        let changes = self.listed_changes();
        let gone = self.gone(cx);
        let prepare = move |lists: &mut ChangeLists| {
            lists.forget(|path| gone.contains(path));
            lists.settle(&changes);
        };
        let mut lists = self.lists.clone();
        prepare(&mut lists);
        if let Err(error) = change(&mut lists) {
            return Task::ready(Err(error));
        }
        let memory = self.lists.clone();
        // Lines have moved since the file was written, and only the memory knows.
        let moved_lines: Vec<(String, ChangeKind, Vec<ListedLines>)> = self
            .files
            .values()
            .filter_map(|file| {
                let lines = memory.lines(&file.path)?.to_vec();
                Some((file.path.clone(), file.kind, lines))
            })
            .collect();
        self.lists = lists;
        self.write_later = None;
        self.pending_edits += 1;
        cx.notify();

        let fs = self.fs.clone();
        let macros = self.macros();
        let lock = self.edit_lock.clone();
        cx.spawn(async move |this, cx| {
            let _guard = lock.lock().await;
            let result = workspace_file::edit(fs.as_ref(), &root, |document| {
                let mut lists = if ChangeLists::are_in(document)? {
                    ChangeLists::read(document, &macros)?
                } else {
                    memory.clone()
                };
                for (path, kind, lines) in &moved_lines {
                    if lists.is_split(path) {
                        lists.set_lines(path, *kind, lines.clone()).log_err();
                    }
                }
                prepare(&mut lists);
                change(&mut lists)?;
                lists.write(document, &macros)
            })
            .await
            .context("The changelists cannot be written");
            let lists = read_lists(fs.as_ref(), &root, &macros).await;
            this.update(cx, |this, cx| {
                this.pending_edits -= 1;
                if result.is_err() {
                    this.lists = memory;
                }
                this.adopt_lists(lists, cx);
            })?;
            result
        })
    }

    pub fn create_list(&mut self, name: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        let id = uuid::Uuid::new_v4().to_string();
        self.edit_lists(move |lists| lists.create_with_id(&id, &name), cx)
    }

    pub fn rename_list(
        &mut self,
        id: String,
        name: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.edit_lists(move |lists| lists.rename(&id, &name), cx)
    }

    pub fn delete_list(&mut self, id: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.edit_lists(move |lists| lists.delete(&id), cx)
    }

    pub fn set_active_list(&mut self, id: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.edit_lists(move |lists| lists.set_active(&id), cx)
    }

    /// Moves the lines of these files that are in the list `from`, which is all of a file that is
    /// in one list only.
    pub fn move_files(
        &mut self,
        paths: Vec<String>,
        from: &str,
        to: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let mut whole = Vec::new();
        let mut parts = Vec::new();
        for path in paths {
            let Some(file) = self.files.get(&path) else {
                continue;
            };
            if file.is_unversioned() {
                continue;
            }
            match self.current_lines(&path) {
                Some(mut lines) => {
                    for lines in &mut lines {
                        if lines.list == from {
                            lines.list = to.clone();
                        }
                    }
                    parts.push((path, file.kind, lines));
                }
                None => whole.push((path, file.kind)),
            }
        }
        self.edit_lists(
            move |lists| {
                for (path, kind) in &whole {
                    lists.move_file(path, *kind, &to)?;
                }
                for (path, kind, lines) in &parts {
                    lists.set_lines(path, *kind, lines.clone())?;
                }
                Ok(())
            },
            cx,
        )
    }

    pub fn move_hunk(
        &mut self,
        path: &str,
        index: usize,
        to: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let Some((file, lines)) = self.files.get(path).zip(self.loaded_lines(path)) else {
            return Task::ready(Err(anyhow!("This change does not exist any more.")));
        };
        let lists = self.lists_of_hunks(path);
        let whole_list = self.lists.list_of(path).id.clone();
        let mut listed: Vec<ListedLines> = lines
            .hunks
            .hunks
            .iter()
            .enumerate()
            .map(|(index, hunk)| ListedLines {
                old: hunk.old.clone(),
                new: hunk.new.clone(),
                list: lists
                    .as_ref()
                    .and_then(|lists| lists.get(index))
                    .unwrap_or(&whole_list)
                    .clone(),
            })
            .collect();
        if let Some(lines) = listed.get_mut(index) {
            lines.list = to;
        }
        let path = path.to_string();
        let kind = file.kind;
        self.edit_lists(
            move |lists| lists.set_lines(&path, kind, listed.clone()),
            cx,
        )
    }

    // Lines

    fn loaded_lines(&self, path: &str) -> Option<&Lines> {
        match self.lines.get(path)? {
            LoadedLines::Loaded(lines) => lines.as_ref(),
            LoadedLines::Loading => None,
        }
    }

    pub fn is_loading_lines(&self, path: &str) -> bool {
        matches!(self.lines.get(path), Some(LoadedLines::Loading))
    }

    pub fn hunks(&self, path: &str) -> Option<&Arc<FileHunks>> {
        self.loaded_lines(path).map(|lines| &lines.hunks)
    }

    /// For each hunk its list. `None` for a file that is in one list as a whole.
    fn lists_of_hunks(&self, path: &str) -> Option<Vec<String>> {
        let listed = self.lists.lines(path)?;
        let lines = self.loaded_lines(path)?;
        let ranges: Vec<(Range<usize>, Range<usize>)> = lines
            .hunks
            .hunks
            .iter()
            .map(|hunk| (hunk.old.clone(), hunk.new.clone()))
            .collect();
        Some(lists_of_ranges(&ranges, listed, &self.lists.active().id))
    }

    /// The hunks of a file that belong to a list, as positions among its hunks.
    pub fn hunks_in(&self, path: &str, list: Option<&str>) -> Vec<usize> {
        let count = self.hunks(path).map_or(0, |hunks| hunks.hunks.len());
        match (self.lists_of_hunks(path), list) {
            (Some(lists), Some(list)) => (0..count)
                .filter(|index| lists.get(*index).is_some_and(|hunk_list| hunk_list == list))
                .collect(),
            _ => (0..count).collect(),
        }
    }

    pub fn load_lines(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let has_hunks = file.kind == ChangeKind::Modified && !file.status.is_conflicted();
        if !has_hunks {
            self.lines
                .insert(path.to_string(), LoadedLines::Loaded(None));
            return;
        }
        self.lines
            .entry(path.to_string())
            .or_insert(LoadedLines::Loading);
        let repo_path = file.repo_path.clone();
        let hunks = file.repository.update(cx, |repository, _| {
            repository.feather_job(
                "load changed lines",
                None,
                move |git, environment| async move { git.hunks(&repo_path, &environment).await },
            )
        });
        let key = path.to_string();
        let task = cx.spawn(async move |this, cx| {
            let Ok(hunks) = hunks.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let lines = hunks.log_err().flatten().map(|hunks| Lines {
                    keys: keys_of(&hunks),
                    hunks: Arc::new(hunks),
                });
                this.adopt_lines(key, lines, cx);
            })
            .log_err();
        });
        self.line_loads.insert(path.to_string(), task);
    }

    fn adopt_lines(&mut self, path: String, lines: Option<Lines>, cx: &mut Context<Self>) {
        if let Some(Tick::Hunks(ticked)) = self.ticks.get(&path) {
            let ticked = ticks_after_reload(ticked, self.loaded_lines(&path), lines.as_ref());
            if ticked.is_empty() {
                self.ticks.remove(&path);
            } else {
                self.ticks.insert(path.clone(), Tick::Hunks(ticked));
            }
        }
        self.lines.insert(path, LoadedLines::Loaded(lines));
        self.update_lists(cx);
        cx.notify();
    }

    // Ticks

    /// Whether a file cannot be left out, because a merge or the like is not finished.
    pub fn is_forced(&self, path: &str) -> bool {
        self.files.get(path).is_some_and(|file| {
            !file.is_unversioned() && self.operations.contains_key(&file.repository_id)
        })
    }

    pub fn tick_of(&self, path: &str, list: Option<&str>) -> ToggleState {
        if self.is_forced(path) {
            return ToggleState::Selected;
        }
        match self.ticks.get(path) {
            None => ToggleState::Unselected,
            Some(Tick::Whole) => ToggleState::Selected,
            Some(Tick::Hunks(_)) if self.loaded_lines(path).is_none() => ToggleState::Indeterminate,
            Some(Tick::Hunks(_)) => joined_state(
                self.hunks_in(path, list)
                    .into_iter()
                    .map(|index| self.tick_of_hunk(path, index)),
            ),
        }
    }

    pub fn tick_of_hunk(&self, path: &str, index: usize) -> ToggleState {
        if self.is_forced(path) {
            return ToggleState::Selected;
        }
        match self.ticks.get(path) {
            None => ToggleState::Unselected,
            Some(Tick::Whole) => ToggleState::Selected,
            Some(Tick::Hunks(ticked)) => {
                let part = self
                    .loaded_lines(path)
                    .and_then(|lines| lines.keys.get(index))
                    .and_then(|key| ticked.get(key));
                match part {
                    None => ToggleState::Unselected,
                    Some(HunkPart::Whole) => ToggleState::Selected,
                    Some(HunkPart::Lines { .. }) => ToggleState::Indeterminate,
                }
            }
        }
    }

    /// The hunk that a line belongs to, and the position of the line in its side of the hunk.
    pub fn hunk_at(&self, path: &str, line: ChangedLine) -> Option<(usize, usize)> {
        let hunks = &self.hunks(path)?.hunks;
        let range = |index: usize| {
            hunks.get(index).map(|hunk| match line {
                ChangedLine::Old(_) => hunk.old.clone(),
                ChangedLine::New(_) => hunk.new.clone(),
            })
        };
        let (ChangedLine::Old(row) | ChangedLine::New(row)) = line;
        // The hunks are in the order of the file.
        let index = hunks.partition_point(|hunk| match line {
            ChangedLine::Old(row) => hunk.old.end <= row,
            ChangedLine::New(row) => hunk.new.end <= row,
        });
        let range = range(index)?;
        range.contains(&row).then(|| (index, row - range.start))
    }

    pub fn is_line_ticked(&self, path: &str, line: ChangedLine) -> Option<bool> {
        let (index, position) = self.hunk_at(path, line)?;
        if self.is_forced(path) {
            return Some(true);
        }
        Some(match self.ticks.get(path) {
            None => false,
            Some(Tick::Whole) => true,
            Some(Tick::Hunks(ticked)) => {
                let key = self.loaded_lines(path)?.keys.get(index)?;
                match (ticked.get(key), line) {
                    (None, _) => false,
                    (Some(HunkPart::Whole), _) => true,
                    (Some(HunkPart::Lines { old, .. }), ChangedLine::Old(_)) => {
                        old.contains(&position)
                    }
                    (Some(HunkPart::Lines { new, .. }), ChangedLine::New(_)) => {
                        new.contains(&position)
                    }
                }
            }
        })
    }

    pub fn set_line_ticked(
        &mut self,
        path: &str,
        line: ChangedLine,
        is_ticked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((index, position)) = self.hunk_at(path, line) else {
            return;
        };
        let Some((key, old_count, new_count)) = self.loaded_lines(path).and_then(|lines| {
            let hunk = lines.hunks.hunks.get(index)?;
            Some((*lines.keys.get(index)?, hunk.old.len(), hunk.new.len()))
        }) else {
            return;
        };
        let mut ticked = self.ticked_hunks(path);
        let (mut old, mut new) = match ticked.remove(&key) {
            None => (BTreeSet::new(), BTreeSet::new()),
            Some(HunkPart::Whole) => ((0..old_count).collect(), (0..new_count).collect()),
            Some(HunkPart::Lines { old, new }) => (old, new),
        };
        let side = match line {
            ChangedLine::Old(_) => &mut old,
            ChangedLine::New(_) => &mut new,
        };
        if is_ticked {
            side.insert(position);
        } else {
            side.remove(&position);
        }
        if old.len() == old_count && new.len() == new_count {
            ticked.insert(key, HunkPart::Whole);
        } else if !old.is_empty() || !new.is_empty() {
            ticked.insert(key, HunkPart::Lines { old, new });
        }
        self.store_ticked_hunks(path, ticked, cx);
    }

    /// The ticks of a file hunk by hunk, also when the whole file is ticked.
    fn ticked_hunks(&self, path: &str) -> TickedHunks {
        match self.ticks.get(path) {
            None => HashMap::default(),
            Some(Tick::Whole) => self
                .loaded_lines(path)
                .map(|lines| {
                    lines
                        .keys
                        .iter()
                        .map(|key| (*key, HunkPart::Whole))
                        .collect()
                })
                .unwrap_or_default(),
            Some(Tick::Hunks(ticked)) => ticked.clone(),
        }
    }

    fn store_ticked_hunks(&mut self, path: &str, ticked: TickedHunks, cx: &mut Context<Self>) {
        let is_whole = self.loaded_lines(path).is_some_and(|lines| {
            lines
                .keys
                .iter()
                .all(|key| ticked.get(key) == Some(&HunkPart::Whole))
        });
        if ticked.is_empty() {
            self.ticks.remove(path);
        } else if is_whole && !self.lists.is_split(path) {
            // The whole file, also with the edits that are still to come.
            self.ticks.insert(path.to_string(), Tick::Whole);
        } else {
            self.ticks.insert(path.to_string(), Tick::Hunks(ticked));
        }
        cx.notify();
    }

    pub fn set_ticked(
        &mut self,
        path: &str,
        list: Option<&str>,
        is_ticked: bool,
        cx: &mut Context<Self>,
    ) {
        if self.lists.is_split(path) {
            for index in self.hunks_in(path, list) {
                self.set_hunk_ticked(path, index, is_ticked, cx);
            }
            return;
        }
        if is_ticked && self.files.contains_key(path) {
            self.ticks.insert(path.to_string(), Tick::Whole);
        } else {
            self.ticks.remove(path);
        }
        cx.notify();
    }

    pub fn set_hunk_ticked(
        &mut self,
        path: &str,
        index: usize,
        is_ticked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self
            .loaded_lines(path)
            .and_then(|lines| lines.keys.get(index))
            .copied()
        else {
            return;
        };
        let mut ticked = self.ticked_hunks(path);
        if is_ticked {
            ticked.insert(key, HunkPart::Whole);
        } else {
            ticked.remove(&key);
        }
        self.store_ticked_hunks(path, ticked, cx);
    }

    pub fn clear_ticks(&mut self, cx: &mut Context<Self>) {
        self.ticks.clear();
        cx.notify();
    }

    pub fn has_ticks(&self) -> bool {
        !self.ticks.is_empty() || !self.operations.is_empty()
    }

    pub fn tick_active_list(&mut self, cx: &mut Context<Self>) {
        let active = self.lists.active().id.clone();
        let paths: Vec<String> = self
            .files_in(&active)
            .map(|file| file.path.clone())
            .collect();
        for path in paths {
            self.set_ticked(&path, Some(&active), true, cx);
        }
    }

    /// What the ticks choose, for each repository.
    pub fn chosen(&self) -> Vec<ChosenChanges> {
        self.chosen_by(|file| match self.ticks.get(&file.path) {
            _ if self.is_forced(&file.path) => Some(None),
            None => None,
            Some(Tick::Whole) => Some(None),
            Some(Tick::Hunks(ticked)) => Some(Some(ticked.clone())),
        })
    }

    /// These files as a whole, whatever is ticked.
    pub fn whole_files(&self, paths: &[String]) -> Vec<ChosenChanges> {
        self.chosen_by(|file| paths.contains(&file.path).then_some(None))
    }

    fn chosen_by(
        &self,
        choose: impl Fn(&ChangedFile) -> Option<Option<TickedHunks>>,
    ) -> Vec<ChosenChanges> {
        let mut repositories: BTreeMap<RepositoryId, ChosenChanges> = BTreeMap::default();
        for file in self.files.values() {
            let Some(hunks) = choose(file) else {
                continue;
            };
            repositories
                .entry(file.repository_id)
                .or_insert_with(|| ChosenChanges {
                    repository: file.repository.clone(),
                    repository_id: file.repository_id,
                    files: Vec::new(),
                })
                .files
                .push(ChosenChange {
                    file: file.clone(),
                    hunks,
                });
        }
        repositories.into_values().collect()
    }

    /// The repository that an amended commit without chosen files belongs to.
    pub fn active_repository(&self, cx: &App) -> Option<ChosenChanges> {
        let repository = self.project.read(cx).active_repository(cx)?;
        Some(ChosenChanges {
            repository_id: repository.read(cx).id,
            repository,
            files: Vec::new(),
        })
    }

    // Commit

    /// Commits in each repository in turn. When one commit fails, the ones before it are named in
    /// the error, because they stay.
    pub fn commit(
        &mut self,
        chosen: Vec<(ChosenChanges, AskPassDelegate)>,
        request: CommitRequest,
        cx: &mut Context<Self>,
    ) -> Task<Result<CommitReport>> {
        if request.message.trim().is_empty() {
            return Task::ready(Err(anyhow!("Write a commit message first.")));
        }
        if chosen.is_empty() {
            return Task::ready(Err(anyhow!("Choose the changes to commit first.")));
        }
        if request.target.is_some() && chosen.len() > 1 {
            return Task::ready(Err(anyhow!(
                "Tick only changes of the repository whose commit is amended."
            )));
        }
        cx.spawn(async move |this, cx| {
            let mut report = CommitReport::default();
            for (chosen, askpass) in chosen {
                let name = chosen
                    .repository
                    .read_with(cx, |repository, _| repository.display_name().to_string());
                let result = commit_one(&chosen, request.clone(), askpass, cx).await;
                match result {
                    Ok(outcome) => {
                        this.update(cx, |this, cx| this.forget_ticks(&chosen, cx))?;
                        chosen
                            .repository
                            .update(cx, |repository, cx| repository.rescan(cx));
                        report.outcomes.push((name, outcome));
                    }
                    Err(error) if report.outcomes.is_empty() => return Err(error),
                    Err(error) => {
                        let committed: Vec<&str> = report
                            .outcomes
                            .iter()
                            .map(|(name, _)| name.as_str())
                            .collect();
                        return Err(error.context(format!(
                            "The commit in {} was made, but the one in {name} failed",
                            committed.join(", ")
                        )));
                    }
                }
            }
            Ok(report)
        })
    }

    /// The lines of each chosen file that a commit adds or changes. `None` stands for all lines of a
    /// new file. Files that are deleted or are not text are left out.
    pub fn added_lines(
        &self,
        chosen: ChosenChanges,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<(ChangedFile, Option<BTreeSet<usize>>)>>> {
        let repository = chosen.repository.clone();
        let lines = repository.update(cx, |repository, _| {
            repository.feather_job(
                "read lines for the commit checks",
                None,
                move |git, environment| async move {
                    let mut files = Vec::new();
                    for change in chosen.files {
                        let kind = change.file.kind;
                        if kind == ChangeKind::Added {
                            files.push((change.file, None));
                            continue;
                        }
                        if kind == ChangeKind::Deleted {
                            continue;
                        }
                        let path = change.file.repo_path.clone();
                        let Some(hunks) = git.hunks(&path, &environment).await? else {
                            continue;
                        };
                        let mut lines = BTreeSet::new();
                        for (key, hunk) in keys_of(&hunks).iter().zip(&hunks.hunks) {
                            let part = match &change.hunks {
                                None => Some(&HunkPart::Whole),
                                Some(ticked) => ticked.get(key),
                            };
                            match part {
                                None => {}
                                Some(HunkPart::Whole) => lines.extend(hunk.new.clone()),
                                Some(HunkPart::Lines { new, .. }) => lines
                                    .extend(new.iter().map(|position| hunk.new.start + position)),
                            }
                        }
                        files.push((change.file, Some(lines)));
                    }
                    Ok(files)
                },
            )
        });
        cx.spawn(async move |_, _| lines.await?)
    }

    fn forget_ticks(&mut self, chosen: &ChosenChanges, cx: &mut Context<Self>) {
        for change in &chosen.files {
            self.ticks.remove(&change.file.path);
        }
        cx.notify();
    }

    /// The name and the folder of the innermost repository that holds a path.
    pub fn repository_of(&self, path: &str, cx: &App) -> Option<(String, String)> {
        self.repositories(cx)
            .into_iter()
            .filter_map(|repository| {
                let repository = repository.read(cx);
                let folder = key_of(&repository.work_directory_abs_path);
                let is_inside = path
                    .strip_prefix(&folder)
                    .is_some_and(|rest| rest.starts_with('/'));
                is_inside.then(|| (repository.display_name().to_string(), folder))
            })
            .max_by_key(|(_, folder)| folder.len())
    }

    /// Brings files back to the last commit. New files go to the recycle bin.
    pub fn discard(&mut self, paths: &[String], cx: &mut Context<Self>) -> Task<Result<()>> {
        let mut repositories: BTreeMap<RepositoryId, (Entity<Repository>, Vec<ChangedFile>)> =
            BTreeMap::default();
        for path in paths {
            let Some(file) = self.files.get(path) else {
                continue;
            };
            if self.operations.contains_key(&file.repository_id) || file.status.is_conflicted() {
                return Task::ready(Err(anyhow!(
                    "{} is part of an unfinished merge or the like. Finish or abort that first.",
                    file.repo_path.as_unix_str()
                )));
            }
            repositories
                .entry(file.repository_id)
                .or_insert_with(|| (file.repository.clone(), Vec::new()))
                .1
                .push(file.clone());
        }
        let fs = self.fs.clone();
        cx.spawn(async move |_, cx| {
            for (repository, files) in repositories.into_values() {
                let fs = fs.clone();
                let done = repository.update(cx, |repository, _| {
                    repository.feather_job(
                        "discard changes",
                        Some("Discarding changes".into()),
                        move |git, environment| async move {
                            let (new, known): (Vec<_>, Vec<_>) = files
                                .into_iter()
                                .partition(|file| file.kind == ChangeKind::Added);
                            for file in &new {
                                let path =
                                    git.working_directory().join(file.repo_path.as_std_path());
                                fs.trash(&path, RemoveOptions::default()).await?;
                            }
                            let new: Vec<RepoPath> =
                                new.into_iter().map(|file| file.repo_path).collect();
                            let known: Vec<RepoPath> =
                                known.into_iter().map(|file| file.repo_path).collect();
                            git.reset_index(&new, &environment).await?;
                            git.check_out_from_head(&known, &environment).await
                        },
                    )
                });
                let result = done.await?;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                result?;
            }
            Ok(())
        })
    }

    /// The files of a commit of the active repository, for an amended commit. `None` stands for the
    /// last one.
    pub fn files_of_commit(
        &self,
        commit: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<(char, RepoPath)>>> {
        let Some(repository) = self.project.read(cx).active_repository(cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        let files = repository.update(cx, |repository, _| {
            repository.feather_job("read last commit", None, |git, environment| async move {
                let commit = commit.as_deref().unwrap_or("HEAD");
                git.files_of_commit(commit, &environment).await
            })
        });
        cx.spawn(async move |_, _| files.await?)
    }

    /// The commits of the active repository that can be amended, the newest first.
    pub fn unpushed_commits(&self, cx: &mut Context<Self>) -> Task<Result<Vec<UnpushedCommit>>> {
        let Some(repository) = self.project.read(cx).active_repository(cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        let commits = repository.update(cx, |repository, _| {
            repository.feather_job(
                "list commits that are not pushed",
                None,
                |git, environment| async move { git.unpushed_commits(&environment).await },
            )
        });
        cx.spawn(async move |_, _| commits.await?)
    }

    // Shelf

    fn load_shelf(&self, cx: &App) -> Task<Result<Option<(Shelf, Vec<ShelvedList>)>>> {
        let Some(root) = self.root.clone() else {
            return Task::ready(Ok(None));
        };
        let fs = self.fs.clone();
        let macros = self.macros();
        let repositories: Vec<PathBuf> = self
            .project
            .read(cx)
            .repositories(cx)
            .values()
            .map(|repository| repository.read(cx).work_directory_abs_path.to_path_buf())
            .collect();
        cx.spawn(async move |_| {
            // The shelf is there even when this file cannot be read.
            let workspace = workspace_file::read(fs.as_ref(), &root)
                .await
                .log_err()
                .flatten();
            let shelf = Shelf::new(&root, repositories, macros, workspace.as_ref());
            let lists = shelf.load(fs.as_ref()).await?;
            Ok(Some((shelf, lists)))
        })
    }

    pub fn reload_shelf(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let shelf = self.load_shelf(cx);
        cx.spawn(async move |this, cx| {
            let shelf = shelf.await;
            this.update(cx, |this, cx| {
                match shelf {
                    Ok(shelf) => {
                        this.shelved = shelf.map(|(_, lists)| lists).unwrap_or_default();
                    }
                    Err(error) => cx.emit(ChangesEvent::Problem(format!(
                        "The shelf cannot be read: {error:#}"
                    ))),
                }
                cx.notify();
            })
            .log_err();
        })
    }

    /// Runs a change of the shelf and shows the new state, also after an error.
    fn with_shelf<Fut, R>(
        &mut self,
        change: impl FnOnce(Shelf, Arc<dyn Fs>, AsyncApp) -> Fut + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<R>>
    where
        Fut: Future<Output = Result<R>> + 'static,
        R: 'static,
    {
        let shelf = self.load_shelf(cx);
        let fs = self.fs.clone();
        cx.spawn(async move |this, cx| {
            let (shelf, _) = shelf
                .await?
                .context("The shelf needs a project folder on this computer.")?;
            let result = change(shelf, fs, cx.clone()).await;
            this.update(cx, |this, cx| {
                for repository in this.repositories(cx) {
                    repository.update(cx, |repository, cx| repository.rescan(cx));
                }
                this.reload_shelf(cx)
            })?
            .await;
            result
        })
    }

    /// Puts the chosen changes on the shelf and takes them out of the working tree.
    pub fn shelve(
        &mut self,
        chosen: Vec<ChosenChanges>,
        description: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let shelved = self.shelve_list(chosen, description, cx);
        cx.spawn(async move |_, _| shelved.await.map(|_| ()))
    }

    /// Like [`Self::shelve`], and gives the new list with what stayed behind.
    fn shelve_list(
        &mut self,
        chosen: Vec<ChosenChanges>,
        description: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(ShelvedList, ReplacedFiles)>> {
        for changes in &chosen {
            if let Some(operation) = self.operations.get(&changes.repository_id) {
                return Task::ready(Err(anyhow!(
                    "Finish the {} first. Its changes cannot go to the shelf.",
                    operation.name()
                )));
            }
        }
        if chosen.is_empty() {
            return Task::ready(Err(anyhow!("Choose the changes to shelve first.")));
        }
        let this = cx.weak_entity();
        self.with_shelf(
            move |shelf, fs, mut cx| async move {
                let mut files = Vec::new();
                let mut taken = Vec::new();
                for changes in &chosen {
                    let read = read_chosen(changes, &fs, &mut cx).await?;
                    taken.push((changes.repository.clone(), read.clone()));
                    files.extend(join_renamed(
                        read.into_iter().map(|(_, file)| file).collect(),
                    ));
                }
                let (list, rest) = shelf.write(fs.as_ref(), &description, &files).await?;
                let rest: HashMap<PathBuf, Vec<u8>> = files
                    .into_iter()
                    .zip(rest)
                    .filter(|(file, _)| file.chosen_lines.is_some())
                    .filter_map(|(file, rest)| Some((file.after?.path, rest?)))
                    .collect();
                for (repository, files) in taken {
                    take_out(&repository, files, &rest, &fs, &mut cx)
                        .await
                        .with_context(|| {
                            format!(
                                "All of the changes are on the shelf in \"{}\", but not all of them \
                                 could be taken out of the files",
                                list.description
                            )
                        })?;
                }
                let whole_files: Vec<ShelvedFile> = list
                    .files
                    .iter()
                    .filter(|file| matches!(file, ShelvedFile::Binary(_)))
                    .cloned()
                    .collect();
                let mut replaced = ReplacedFiles::default();
                for path in shelf.paths_of(&whole_files)? {
                    // A file that cannot be read counts as changed when the list comes back.
                    if let Some(content) = read_if_exists(fs.as_ref(), &path).await.log_err() {
                        replaced.insert(path, fingerprint(&content));
                    } else {
                        replaced.insert(path, 0);
                    }
                }
                this.update(&mut cx, |this, cx| {
                    for changes in &chosen {
                        this.forget_ticks(changes, cx);
                    }
                })?;
                Ok((list, replaced))
            },
            cx,
        )
    }

    /// Puts whole files on the shelf that come back soon, and remembers their changelists.
    pub fn set_aside(
        &mut self,
        paths: &[String],
        description: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<SetAside>> {
        let changelists: HashMap<String, String> = paths
            .iter()
            .map(|path| (path.clone(), self.lists.list_of(path).id.clone()))
            .collect();
        let chosen = self.whole_files(paths);
        let shelved = self.shelve_list(chosen, description, cx);
        cx.spawn(async move |_, _| {
            let (list, replaced) = shelved.await?;
            Ok(SetAside {
                list,
                changelists,
                replaced,
            })
        })
    }

    /// Puts them back into the changelists that they came from.
    pub fn bring_back(&mut self, set_aside: SetAside, cx: &mut Context<Self>) -> Task<Result<()>> {
        let SetAside {
            list,
            changelists,
            replaced,
        } = set_aside;
        self.expected.clear();
        self.put_back(
            list.files.clone(),
            move |path| changelists.get(path).cloned(),
            Some(list),
            replaced,
            true,
            cx,
        )
    }

    /// Whether the files that Git lists as changed are known here, and these other ones are not
    /// listed as changed any more.
    pub fn is_current(
        &self,
        repository_id: RepositoryId,
        changed: &[RepoPath],
        unchanged: &[RepoPath],
    ) -> bool {
        let known: HashSet<&RepoPath> = self
            .files
            .values()
            .filter(|file| file.repository_id == repository_id && !file.is_unversioned())
            .map(|file| &file.repo_path)
            .collect();
        changed.iter().all(|path| known.contains(path))
            && !unchanged.iter().any(|path| known.contains(path))
    }

    pub fn paths_of(&self, repository_id: RepositoryId, files: &[RepoPath]) -> Vec<String> {
        let files: HashSet<&RepoPath> = files.iter().collect();
        self.files
            .values()
            .filter(|file| file.repository_id == repository_id && files.contains(&file.repo_path))
            .map(|file| file.path.clone())
            .collect()
    }

    /// Puts several lists back in turn. The first one that has no place stops the others.
    pub fn unshelve_all(
        &mut self,
        parts: Vec<(ShelvedList, Option<Vec<ShelvedFile>>)>,
        target: Option<String>,
        is_removed: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.expected.clear();
        cx.spawn(async move |this, cx| {
            let mut done = Vec::new();
            for (list, files) in parts {
                let name = format!("\"{}\"", list.description);
                let result = this
                    .update(cx, |this, cx| {
                        this.unshelve(list, files, target.clone(), is_removed, cx)
                    })?
                    .await;
                match result {
                    Ok(()) => done.push(name),
                    Err(error) if done.is_empty() => return Err(error),
                    Err(error) => {
                        return Err(error.context(format!(
                            "{} was put back, but {name} was not",
                            done.join(", ")
                        )));
                    }
                }
            }
            Ok(())
        })
    }

    /// `files` is `None` for the whole list. What was put back leaves the list when `is_removed`. The
    /// files go to the changelist `target`, or to the active one.
    fn unshelve(
        &mut self,
        list: ShelvedList,
        files: Option<Vec<ShelvedFile>>,
        target: Option<String>,
        is_removed: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if let Some(problem) = &list.problem {
            return Task::ready(Err(anyhow!("This list cannot be read: {problem}")));
        }
        let files = files.unwrap_or_else(|| list.files.clone());
        self.put_back(
            files,
            move |_| target.clone(),
            is_removed.then_some(list),
            ReplacedFiles::default(),
            true,
            cx,
        )
    }

    /// Applies patches whose paths start at the project folder: all of them, or none.
    pub fn apply(
        &mut self,
        patches: Vec<FilePatch>,
        target: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let files = patches.into_iter().map(ShelvedFile::Text).collect();
        if target.is_some() {
            self.expected.clear();
        }
        self.put_back(
            files,
            move |_| target.clone(),
            None,
            ReplacedFiles::default(),
            false,
            cx,
        )
    }

    fn put_back(
        &mut self,
        files: Vec<ShelvedFile>,
        // The changelist of each file. Without one it goes to the active list.
        target: impl Fn(&str) -> Option<String> + 'static,
        applied_list: Option<ShelvedList>,
        replaced: ReplacedFiles,
        // A list from the shelf is still there while its conflicts wait. A patch is not, so it is
        // applied as a whole or not at all.
        leaves_conflicts: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let saves = self.save_open_files(cx);
        let changed: HashSet<String> = self.files.keys().cloned().collect();
        let repositories = self.repositories(cx);
        let this = cx.weak_entity();
        let worktree_store = self.project.read(cx).worktree_store();
        self.with_shelf(
            move |shelf, fs, mut cx| async move {
                saves.await?;
                let paths = shelf.paths_of(&files)?;
                let kept = cx.update(|cx| {
                    project::feather_local_history::before_files_change(
                        "Before Applying a Patch",
                        paths,
                        &worktree_store,
                        cx,
                    )
                });
                kept.await;
                let mut changed_since = HashSet::default();
                for (path, known) in &replaced {
                    if fingerprint(&read_if_exists(fs.as_ref(), path).await?) != *known {
                        changed_since.insert(path.clone());
                    }
                }
                let has_changes =
                    |path: &Path| changed.contains(&key_of(path)) || changed_since.contains(path);
                let written = match shelf.unshelve(fs.as_ref(), &files, has_changes).await {
                    Ok(written) => written,
                    Err(error) if !leaves_conflicts => return Err(error),
                    // The list stays on the shelf until the user has merged the files.
                    Err(error) => {
                        return shelf
                            .unshelve_with_conflicts(
                                fs.as_ref(),
                                &files,
                                error,
                                &repositories,
                                has_changes,
                                &mut cx,
                            )
                            .await;
                    }
                };
                let removed = match applied_list {
                    Some(list) => shelf.keep_rest(fs.as_ref(), &list, &files).await.context(
                        "The changes are in the project, but they are also still on the shelf",
                    ),
                    None => Ok(()),
                };
                this.update(&mut cx, |this, _| {
                    // A file with changes of its own stays in its list.
                    this.expected.extend(
                        written
                            .iter()
                            .map(|path| key_of(path))
                            .filter(|path| !changed.contains(path))
                            .filter_map(|path| {
                                let target = target(&path)?;
                                Some((path, target))
                            }),
                    );
                })?;
                removed
            },
            cx,
        )
    }

    /// The changes as patches whose paths start at the project folder.
    pub fn patches_of(
        &mut self,
        chosen: Vec<ChosenChanges>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<FilePatch>>> {
        if chosen.is_empty() {
            return Task::ready(Err(anyhow!("Choose the changes for the patch first.")));
        }
        let shelf = self.load_shelf(cx);
        let fs = self.fs.clone();
        cx.spawn(async move |_, cx| {
            let (shelf, _) = shelf
                .await?
                .context("A patch needs a project folder on this computer.")?;
            let mut files = Vec::new();
            for changes in &chosen {
                let read = read_chosen(changes, &fs, cx).await?;
                files.extend(join_renamed(
                    read.into_iter().map(|(_, file)| file).collect(),
                ));
            }
            shelf.patches_of(&files)
        })
    }

    /// The difference between two versions of a file of the project, `None` for no file.
    pub fn patch_between(
        &self,
        path: PathBuf,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
        cx: &mut Context<Self>,
    ) -> Task<Result<FilePatch>> {
        let shelf = self.load_shelf(cx);
        cx.spawn(async move |_, _| {
            let (shelf, _) = shelf
                .await?
                .context("A patch needs a project folder on this computer.")?;
            shelf.patch_between(&path, before, after)
        })
    }

    /// Where a patch from anywhere starts: finds the folder that its paths fit to.
    pub fn locate_patches(
        &self,
        patches: Vec<FilePatch>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<FilePatch>>> {
        let shelf = self.load_shelf(cx);
        let fs = self.fs.clone();
        cx.spawn(async move |_, _| {
            let (shelf, _) = shelf
                .await?
                .context("A patch needs a project folder on this computer.")?;
            shelf.locate(fs.as_ref(), patches).await
        })
    }

    /// Puts patches on the shelf without applying them.
    pub fn import_patches(
        &mut self,
        lists: Vec<(String, Vec<FilePatch>)>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.with_shelf(
            move |shelf, fs, _| async move {
                for (name, patches) in &lists {
                    shelf.import(fs.as_ref(), name, patches).await?;
                }
                Ok(())
            },
            cx,
        )
    }

    /// Writes a file of the project after its old content went into Local History.
    pub fn write_file(
        &mut self,
        path: PathBuf,
        content: Option<Vec<u8>>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let saves = self.save_open_files(cx);
        let worktree_store = self.project.read(cx).worktree_store();
        let fs = self.fs.clone();
        cx.spawn(async move |this, cx| {
            saves.await?;
            let kept = cx.update(|cx| {
                project::feather_local_history::before_files_change(
                    "Before Getting a File from Git",
                    vec![path.clone()],
                    &worktree_store,
                    cx,
                )
            });
            kept.await;
            let original = read_if_exists(fs.as_ref(), &path).await?;
            write_all(
                fs.as_ref(),
                &[(path.clone(), content)],
                &[(path, original)].into(),
            )
            .await?;
            this.update(cx, |this, cx| {
                for repository in this.repositories(cx) {
                    repository.update(cx, |repository, cx| repository.rescan(cx));
                }
            })
        })
    }

    /// Any open file can be one that the shelf changes.
    fn save_open_files(&self, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.project.update(cx, |project, cx| {
            let buffer_store = project.buffer_store().clone();
            let edited: Vec<_> = buffer_store
                .read(cx)
                .buffers()
                .filter(|buffer| {
                    let buffer = buffer.read(cx);
                    buffer.has_unsaved_edits()
                        && buffer.file().is_some_and(|file| file.disk_state().exists())
                })
                .collect();
            let saves: Vec<_> = buffer_store.update(cx, |store, cx| {
                edited
                    .into_iter()
                    .map(|buffer| store.save_buffer(buffer, cx))
                    .collect()
            });
            cx.spawn(async move |_, _| {
                // A file that cannot be written must not stop the others halfway.
                let results = futures::future::join_all(saves).await;
                results.into_iter().collect::<Result<()>>()
            })
        })
    }

    pub fn rename_shelved(
        &mut self,
        list: ShelvedList,
        name: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.with_shelf(
            move |shelf, fs, _| async move { shelf.rename(fs.as_ref(), &list, &name).await },
            cx,
        )
    }

    pub fn set_shelved_deleted(
        &mut self,
        list: ShelvedList,
        is_deleted: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.with_shelf(
            move |shelf, fs, _| async move {
                shelf.set_deleted(fs.as_ref(), &list, is_deleted).await
            },
            cx,
        )
    }

    pub fn delete_shelved_for_good(
        &mut self,
        list: ShelvedList,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.with_shelf(
            move |shelf, fs, _| async move { shelf.delete_for_good(fs.as_ref(), &list).await },
            cx,
        )
    }
}

async fn commit_one(
    chosen: &ChosenChanges,
    request: CommitRequest,
    askpass: AskPassDelegate,
    cx: &mut AsyncApp,
) -> Result<CommitOutcome> {
    save_chosen(chosen, cx).await?;
    let changes = chosen.files.clone();
    let result = chosen.repository.update(cx, |repository, _| {
        repository.feather_job(
            "commit chosen changes",
            Some("git commit".into()),
            move |git, environment| async move {
                let mut files = Vec::new();
                for change in changes {
                    let path = change.file.repo_path;
                    let content = match change.hunks {
                        None => None,
                        Some(ticked) => {
                            let (hunks, chosen) =
                                find_ticked(&path, git.hunks(&path, &environment).await?, &ticked)?;
                            Some(hunks.compose_parts(&chosen))
                        }
                    };
                    files.push(ChosenFile { path, content });
                }
                let commit = ChosenCommit {
                    message: request.message,
                    author: request.author,
                    options: request.options,
                    files,
                };
                match request.target {
                    Some(target) => git.amend_commit(&target, commit, &environment).await,
                    None => git.commit(commit, askpass, &environment).await,
                }
            },
        )
    });
    result.await?
}

async fn save_chosen(chosen: &ChosenChanges, cx: &mut AsyncApp) -> Result<()> {
    let paths: Vec<RepoPath> = chosen
        .files
        .iter()
        .map(|change| change.file.repo_path.clone())
        .collect();
    chosen
        .repository
        .update(cx, |repository, cx| repository.save_open_files(&paths, cx))
        .await
}

/// Finds the ticked hunks in the file as it is now. Every one of them must still be there, because
/// only what the user has seen may be taken.
fn find_ticked(
    path: &RepoPath,
    hunks: Option<FileHunks>,
    ticked: &TickedHunks,
) -> Result<(FileHunks, BTreeMap<usize, HunkPart>)> {
    let changed = || {
        format!(
            "{} has changed since its lines were ticked. Check the ticks and try again.",
            path.as_unix_str()
        )
    };
    let hunks = hunks.with_context(changed)?;
    let chosen: BTreeMap<usize, HunkPart> = keys_of(&hunks)
        .iter()
        .enumerate()
        .filter_map(|(index, key)| Some((index, ticked.get(key)?.clone())))
        .collect();
    ensure!(chosen.len() == ticked.len(), changed());
    Ok((hunks, chosen))
}

async fn read_chosen(
    chosen: &ChosenChanges,
    fs: &Arc<dyn Fs>,
    cx: &mut AsyncApp,
) -> Result<Vec<(RepoPath, FileToShelve)>> {
    save_chosen(chosen, cx).await?;
    for change in &chosen.files {
        ensure!(
            !change.file.status.is_conflicted(),
            "{} has conflicts. Resolve them first.",
            change.file.repo_path.as_unix_str()
        );
    }
    let changes = chosen.files.clone();
    let fs = fs.clone();
    let files = chosen.repository.update(cx, |repository, _| {
        repository.feather_job(
            "read changes for the shelf",
            None,
            move |git, environment| async move {
                let mut files = Vec::new();
                for change in changes {
                    let repo_path = change.file.repo_path;
                    let path = git.working_directory().join(repo_path.as_std_path());
                    let name = repo_path.as_unix_str();
                    let metadata = fs.metadata(&path).await?;
                    if let Some(metadata) = &metadata {
                        ensure!(
                            !metadata.is_symlink && !metadata.is_dir,
                            "{name} is a link or a folder, which a shelf cannot hold."
                        );
                    }
                    let head = git.head_file(&repo_path, &environment).await?;
                    let content = read_if_exists(fs.as_ref(), &path).await?;
                    ensure!(
                        head.is_some() || content.is_some(),
                        "{name} does not exist any more."
                    );
                    let was_executable = head.as_ref().is_some_and(|head| head.is_executable);
                    let is_executable = match &head {
                        Some(head) => head.is_executable != head.is_mode_changed,
                        // Windows calls a file executable for its name.
                        None => {
                            cfg!(unix) && metadata.is_some_and(|metadata| metadata.is_executable)
                        }
                    };
                    let chosen_lines = match &change.hunks {
                        None => None,
                        Some(ticked) => {
                            let (hunks, chosen) = find_ticked(
                                &repo_path,
                                git.hunks(&repo_path, &environment).await?,
                                ticked,
                            )?;
                            Some(ChosenLines {
                                ranges: hunks
                                    .hunks
                                    .into_iter()
                                    .map(|hunk| (hunk.old, hunk.new))
                                    .collect(),
                                chosen,
                            })
                        }
                    };
                    files.push((
                        repo_path.clone(),
                        FileToShelve {
                            is_converted: head.as_ref().is_some_and(|head| head.is_converted),
                            before: head.map(|head| VersionToShelve {
                                path: path.clone(),
                                content: head.content,
                                is_executable: was_executable,
                            }),
                            after: content.map(|content| VersionToShelve {
                                path,
                                content,
                                is_executable,
                            }),
                            chosen_lines,
                        },
                    ));
                }
                Ok(files)
            },
        )
    });
    files.await?
}

/// Brings the shelved files back to the last commit, or to what was not shelved of them.
async fn take_out(
    repository: &Entity<Repository>,
    files: Vec<(RepoPath, FileToShelve)>,
    rest: &HashMap<PathBuf, Vec<u8>>,
    fs: &Arc<dyn Fs>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let rest = rest.clone();
    let fs = fs.clone();
    let done = repository.update(cx, |repository, _| {
        repository.feather_job(
            "take shelved changes out",
            Some("Shelving".into()),
            move |git, environment| async move {
                let mut checked_out = Vec::new();
                let mut reset = Vec::new();
                let mut changes = Vec::new();
                let mut originals = std::collections::BTreeMap::new();
                for (repo_path, file) in files {
                    let path = git.working_directory().join(repo_path.as_std_path());
                    let content = file.after.map(|after| after.content);
                    // Something may have written to the file while the shelf was written.
                    ensure!(
                        read_if_exists(fs.as_ref(), &path).await? == content,
                        "{} was changed at the same time",
                        repo_path.as_unix_str()
                    );
                    let new_content = rest.get(&path).filter(|_| file.chosen_lines.is_some());
                    if new_content.is_none() && file.before.is_some() {
                        checked_out.push(repo_path);
                        continue;
                    }
                    if file.chosen_lines.is_some() && new_content.is_none() {
                        bail!("{} has no rest", repo_path.as_unix_str());
                    }
                    changes.push((path.clone(), new_content.cloned()));
                    originals.insert(path, content);
                    reset.push(repo_path);
                }
                write_all(fs.as_ref(), &changes, &originals).await?;
                git.reset_index(&reset, &environment).await?;
                git.check_out_from_head(&checked_out, &environment).await
            },
        )
    });
    done.await?
}

fn fingerprint(content: &Option<Vec<u8>>) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

async fn read_lists(fs: &dyn Fs, root: &Path, macros: &PathMacros) -> Result<Option<ChangeLists>> {
    let Some(document) = workspace_file::read(fs, root).await? else {
        return Ok(None);
    };
    if !ChangeLists::are_in(&document)? {
        return Ok(None);
    }
    ChangeLists::read(&document, macros).map(Some)
}

/// The folder whose `.idea` belongs to the window: the first one that has it, or else the first.
fn project_root(project: &Project, cx: &App) -> Option<PathBuf> {
    let roots: Vec<PathBuf> = project
        .visible_worktrees(cx)
        .filter(|worktree| {
            let worktree = worktree.read(cx);
            worktree.is_local() && !worktree.is_single_file()
        })
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect();
    roots
        .iter()
        .find(|root| project.fs().path_exists(&root.join(".idea")))
        .or(roots.first())
        .cloned()
}

pub fn key_of(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// What a commit of the whole file would do. `None` when it would do nothing.
fn kind_of(status: FileStatus) -> Option<ChangeKind> {
    match status {
        FileStatus::Untracked => Some(ChangeKind::Added),
        FileStatus::Ignored => None,
        FileStatus::Unmerged(_) => Some(ChangeKind::Modified),
        FileStatus::Tracked(status) => match (status.index_status, status.worktree_status) {
            (StatusCode::Unmodified, StatusCode::Unmodified) => None,
            // Staged as new, and deleted since.
            (StatusCode::Added, StatusCode::Deleted) => None,
            (_, StatusCode::Deleted) => Some(ChangeKind::Deleted),
            // Deleted in the index, but the file is there.
            (StatusCode::Deleted, StatusCode::Added) => Some(ChangeKind::Modified),
            (StatusCode::Deleted, _) => Some(ChangeKind::Deleted),
            (StatusCode::Added, _) | (_, StatusCode::Added) => Some(ChangeKind::Added),
            _ => Some(ChangeKind::Modified),
        },
    }
}

fn state_of(ticked: usize, all: usize) -> ToggleState {
    if ticked == 0 {
        ToggleState::Unselected
    } else if ticked == all {
        ToggleState::Selected
    } else {
        ToggleState::Indeterminate
    }
}

pub fn joined_state(states: impl IntoIterator<Item = ToggleState>) -> ToggleState {
    let mut all = 0;
    let mut selected = 0;
    for state in states {
        all += 1;
        match state {
            ToggleState::Selected => selected += 1,
            ToggleState::Indeterminate => return ToggleState::Indeterminate,
            ToggleState::Unselected => {}
        }
    }
    state_of(selected, all)
}

fn keys_of(hunks: &FileHunks) -> Vec<HunkKey> {
    hunks
        .hunks
        .iter()
        .map(|hunk| {
            let mut hasher = DefaultHasher::new();
            hunks.old_text(hunk).hash(&mut hasher);
            hunk.new_text.hash(&mut hasher);
            HunkKey {
                text: hasher.finish(),
                old_start: hunk.old.start,
            }
        })
        .collect()
}

/// A hunk that was edited is another one, and nobody has ticked it. The others keep their ticks.
fn ticks_after_reload(
    ticked: &TickedHunks,
    previous: Option<&Lines>,
    lines: Option<&Lines>,
) -> TickedHunks {
    let Some(lines) = lines else {
        return HashMap::default();
    };
    let is_same_commit = previous.is_none_or(|previous| previous.hunks.old == lines.hunks.old);
    ticked
        .iter()
        .filter_map(|(key, part)| {
            let key = if is_same_commit {
                lines.keys.iter().find(|other| *other == key)?
            } else {
                // Another commit moves the hunks. The text tells which one it is only when it is
                // there once.
                let mut same_text = lines.keys.iter().filter(|other| other.text == key.text);
                let found = same_text.next()?;
                same_text.next().is_none().then_some(found)?
            };
            Some((*key, part.clone()))
        })
        .collect()
}
