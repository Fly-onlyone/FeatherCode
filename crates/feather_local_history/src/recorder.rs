//! Decides what is kept, and writes it. The main thread only takes snapshots; the worker reads the
//! files and writes to the database, one job after another.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    pin::pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use collections::{HashMap, HashSet};
use encoding_rs::Encoding;
use fs::{Fs, MTime};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::{self, BoxFuture, Either},
};
use gpui::{App, AppContext as _, Context, Entity, EntityId, Subscription, Task, WeakEntity};
use language::{Buffer, BufferEvent, BufferId, LineEnding, Rope};
use parking_lot::Mutex;
use project::{
    Event as ProjectEvent, File, PathChange, Project, ProjectEntryId, ProjectPath,
    UpdatedEntriesSet, Worktree, WorktreeId, WorktreeSettings,
    buffer_store::{BufferStore, BufferStoreEvent},
    feather_local_history::RiskyAction,
    git_store::{GitStore, GitStoreEvent, RepositoryEvent, RepositoryId},
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
    worktree_store::WorktreeStore,
};
use util::{ResultExt as _, rel_path::RelPath};
use worktree::Snapshot;

use crate::{
    LocalHistorySettings,
    store::{
        Cause, Condition, HistoryStore, Limits, NewChange, NewLabel, NewVersion, Recorded, path_key,
    },
};

/// Changes on disk that come within this time are handled together. The report of a save by the
/// editor arrives first this way.
pub(crate) const BATCH_DELAY: Duration = Duration::from_millis(500);
/// An action of the user does not wait longer than this for its files to be kept.
const KEEP_TIMEOUT: Duration = Duration::from_secs(10);
const CLEAN_UP_INTERVAL_MILLISECONDS: i64 = 60 * 60 * 1000;
const READ_ATTEMPTS: usize = 3;

/// One transaction writes at most this much, so that saves come in between.
const CHUNK_FILES: usize = 100;
const CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// A switch of branches touches files that Git has anyway. It must not push everything else out.
const BATCH_FILES: usize = 10_000;
const BATCH_SHARE_OF_MAXIMUM_SIZE: u64 = 4;

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or_default()
}

/// A folder of the project whose files may be kept.
#[derive(Clone)]
pub(crate) struct WorktreeScope {
    snapshot: Snapshot,
    settings: WorktreeSettings,
}

impl WorktreeScope {
    /// `None` for a folder of another computer, one that is not trusted, and one that is only there
    /// because a file from outside the project is open.
    pub fn new(
        worktree_store: &Entity<WorktreeStore>,
        worktree: &Entity<Worktree>,
        cx: &mut App,
    ) -> Option<Self> {
        let (id, snapshot, settings) = {
            let worktree = worktree.read(cx);
            if !worktree.is_visible() {
                return None;
            }
            let settings = worktree.as_local()?.settings();
            (worktree.id(), worktree.snapshot(), settings)
        };
        let is_inside_git_folder = snapshot
            .abs_path()
            .components()
            .any(|component| component.as_os_str().eq_ignore_ascii_case(".git"));
        if is_inside_git_folder {
            return None;
        }
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            let is_trusted = trusted_worktrees.update(cx, |trusted_worktrees, cx| {
                trusted_worktrees.can_trust(worktree_store, id, cx)
            });
            if !is_trusted {
                return None;
            }
        }
        Some(Self { snapshot, settings })
    }

    pub fn key(&self) -> Option<String> {
        path_key(self.snapshot.abs_path())
    }

    fn relative_path(&self, path: &Path) -> Option<Arc<RelPath>> {
        let relative = path.strip_prefix(self.snapshot.abs_path()).ok()?;
        let relative = RelPath::new(relative, self.snapshot.path_style()).ok()?;
        Some(relative.into_arc())
    }

    /// Whether a version of the file may be kept at all.
    fn is_recordable(&self, path: &RelPath, maximum_file_size: u64) -> bool {
        let Some(entry) = self.snapshot.entry_for_path(path) else {
            return false;
        };
        if !entry.is_file()
            || entry.is_ignored
            || entry.is_private
            || entry.is_external
            || entry.is_fifo
            || entry.size > maximum_file_size
        {
            return false;
        }
        // A link inside the project can lead to a file that is ignored or private.
        let is_behind_link = path
            .ancestors()
            .filter(|ancestor| !ancestor.is_empty())
            .filter_map(|ancestor| self.snapshot.entry_for_path(ancestor))
            .any(|entry| entry.canonical_path.is_some());
        if is_behind_link {
            return false;
        }
        self.allows_name(path)
    }

    fn allows_name(&self, path: &RelPath) -> bool {
        // The folder of a single file is not part of its path.
        let name = if path.is_empty() {
            self.snapshot.root_name()
        } else {
            path
        };
        !self.settings.is_path_private(name)
            && !self.settings.is_path_excluded(name)
            && !name
                .components()
                .any(|component| component.eq_ignore_ascii_case(".git"))
    }
}

/// The text of a buffer, with what is needed to write it as the file has it.
#[derive(Clone)]
pub(crate) struct BufferText {
    text: Rope,
    line_ending: LineEnding,
    encoding: &'static Encoding,
    has_bom: bool,
}

impl BufferText {
    pub fn new(buffer: &Buffer) -> Self {
        Self {
            text: buffer.as_rope().clone(),
            line_ending: buffer.line_ending(),
            encoding: buffer.encoding(),
            has_bom: buffer.has_bom(),
        }
    }

    fn to_bytes(&self) -> Vec<u8> {
        encode(
            &self.text.to_string(),
            self.line_ending,
            self.encoding,
            self.has_bom,
        )
    }
}

/// `text` has only line feeds, as every buffer does.
pub(crate) fn encode(
    text: &str,
    line_ending: LineEnding,
    encoding: &'static Encoding,
    has_bom: bool,
) -> Vec<u8> {
    let text = match line_ending {
        LineEnding::Unix => text.to_string(),
        LineEnding::Windows => text.replace('\n', "\r\n"),
    };
    // A version holds what was typed, also what the encoding of the file cannot.
    let encoding = match file_content::find_unencodable_character(&text, encoding) {
        Some(_) => file_content::UTF_8,
        None => encoding,
    };
    file_content::encode_text(text, encoding, has_bom)
}

/// A buffer forgets when a file mixes line endings. The file on disk still has them.
fn is_same_but_for_line_endings(left: &[u8], right: &[u8]) -> bool {
    let without_carriage_returns = |bytes: &[u8]| {
        bytes
            .iter()
            .copied()
            .filter(|byte| *byte != b'\r')
            .collect::<Vec<_>>()
    };
    left == right || without_carriage_returns(left) == without_carriage_returns(right)
}

pub(crate) enum Job {
    /// The files on disk are new versions.
    Files {
        files: Vec<PathBuf>,
        cause: Cause,
        label: Option<String>,
        is_new: bool,
    },
    /// The file was like `text` before what is about to come, or has just come.
    Before {
        path: PathBuf,
        text: BufferText,
        condition: Condition,
    },
    Unsaved {
        path: PathBuf,
        text: BufferText,
    },
    /// Something waits until the files are kept.
    Keep {
        scopes: Vec<WorktreeScope>,
        files: Vec<PathBuf>,
        label: Option<NewLabel>,
        done: oneshot::Sender<()>,
    },
    Rename {
        old_path: PathBuf,
        new_path: PathBuf,
    },
    /// A label that is written only if a file changes after it.
    WaitingLabel {
        owner: EntityId,
        label: NewLabel,
    },
    DropWaitingLabel {
        owner: EntityId,
    },
    Label(NewLabel),
    Batch(Batch),
    CleanUp,
    Delete {
        folders: Option<Vec<String>>,
        done: oneshot::Sender<Result<()>>,
    },
    /// Everything that was sent before is written.
    Barrier(oneshot::Sender<()>),
}

/// Many files at once.
pub(crate) struct Batch {
    pub scopes: HashMap<WorktreeId, WorktreeScope>,
    pub changes: Vec<(WorktreeId, UpdatedEntriesSet)>,
    pub files: Vec<PathBuf>,
    pub cause: Cause,
}

struct BatchFile {
    path: PathBuf,
    is_new: bool,
    renamed_from: Option<String>,
}

enum SlowJob {
    Batch(Batch),
    Files {
        files: VecDeque<BatchFile>,
        change: NewChange,
        remaining_bytes: u64,
    },
    Barrier(oneshot::Sender<()>),
}

pub(crate) enum WorkerEvent {
    Notice(String),
    /// There are new versions to show.
    Changed,
}

pub(crate) struct Worker {
    pub store: Arc<HistoryStore>,
    pub fs: Arc<dyn Fs>,
    pub settings: Arc<Mutex<LocalHistorySettings>>,
    pub events: mpsc::UnboundedSender<WorkerEvent>,
    urgent: VecDeque<Job>,
    slow: VecDeque<SlowJob>,
    waiting_labels: Vec<(EntityId, NewLabel)>,
    /// The keys of files that Feather itself is about to delete, and since when.
    expected_deletions: HashMap<String, i64>,
    last_clean_up: Option<i64>,
    has_reported_failure: bool,
}

impl Worker {
    pub fn new(
        store: Arc<HistoryStore>,
        fs: Arc<dyn Fs>,
        settings: Arc<Mutex<LocalHistorySettings>>,
        events: mpsc::UnboundedSender<WorkerEvent>,
    ) -> Self {
        Self {
            store,
            fs,
            settings,
            events,
            urgent: VecDeque::new(),
            slow: VecDeque::new(),
            waiting_labels: Vec::new(),
            expected_deletions: HashMap::default(),
            last_clean_up: None,
            has_reported_failure: false,
        }
    }

    pub async fn run(mut self, mut jobs: mpsc::UnboundedReceiver<Job>) {
        loop {
            while let Some(job) = jobs.next().now_or_never() {
                match job {
                    Some(job) => self.accept(job),
                    None => return,
                }
            }
            if let Some(job) = self.urgent.pop_front() {
                let result = self.process(job).await;
                self.check(result);
            } else if let Some(job) = self.slow.pop_front() {
                let result = self.process_slow(job).await;
                self.check(result);
            } else {
                self.clean_up_if_due();
                match jobs.next().await {
                    Some(job) => self.accept(job),
                    None => return,
                }
            }
        }
    }

    fn accept(&mut self, job: Job) {
        match job {
            Job::Batch(batch) => self.slow.push_back(SlowJob::Batch(batch)),
            Job::Barrier(done) => self.slow.push_back(SlowJob::Barrier(done)),
            job => self.urgent.push_back(job),
        }
    }

    fn check(&mut self, result: Result<()>) {
        if let Err(error) = result {
            log::error!("local history: {error:#}");
            // A full disk fails for each file, and one sentence is enough.
            if !self.has_reported_failure {
                self.has_reported_failure = true;
                self.send(WorkerEvent::Notice(format!(
                    "The local history cannot be written: {error:#}"
                )));
            }
        }
    }

    fn send(&self, event: WorkerEvent) {
        // Nobody listens any more while Feather closes.
        self.events.unbounded_send(event).ok();
    }

    async fn process(&mut self, job: Job) -> Result<()> {
        match job {
            Job::Files {
                files,
                cause,
                label,
                is_new,
            } => {
                let mut change = NewChange {
                    label,
                    ..NewChange::new(now(), cause)
                };
                for path in files {
                    let Some(content) = self.read(&path).await? else {
                        continue;
                    };
                    let version = NewVersion {
                        path,
                        content: Some(content),
                        condition: Condition::Changed,
                        is_new,
                    };
                    self.record(&mut change, vec![version])?;
                }
                Ok(())
            }
            Job::Before {
                path,
                text,
                condition,
            } => {
                let text = text.to_bytes();
                if text.len() as u64 > self.settings.lock().maximum_file_size {
                    return Ok(());
                }
                let content = match self.read(&path).await {
                    Ok(Some(content)) if is_same_but_for_line_endings(&content, &text) => content,
                    _ => text,
                };
                let version = NewVersion {
                    path,
                    content: Some(content),
                    condition,
                    is_new: false,
                };
                self.record(
                    &mut NewChange::new(now(), Cause::BeforeChange),
                    vec![version],
                )
            }
            Job::Unsaved { path, text } => {
                let content = text.to_bytes();
                if content.len() as u64 > self.settings.lock().maximum_file_size {
                    return Ok(());
                }
                let version = NewVersion {
                    path,
                    content: Some(content),
                    condition: Condition::Changed,
                    is_new: false,
                };
                self.record(&mut NewChange::new(now(), Cause::Unsaved), vec![version])
            }
            Job::Keep {
                scopes,
                files,
                label,
                done,
            } => {
                let result = self.keep(&scopes, files, label, &done).await;
                // The action may have stopped waiting.
                done.send(()).ok();
                result
            }
            Job::Rename { old_path, new_path } => {
                if self.store.rename(&old_path, &new_path, now())? {
                    self.send(WorkerEvent::Changed);
                }
                Ok(())
            }
            Job::WaitingLabel { owner, label } => {
                self.waiting_labels.retain(|(other, _)| *other != owner);
                self.waiting_labels.push((owner, label));
                Ok(())
            }
            Job::DropWaitingLabel { owner } => {
                self.waiting_labels.retain(|(other, _)| *other != owner);
                Ok(())
            }
            Job::Label(label) => {
                self.store.put_label(&label)?;
                self.send(WorkerEvent::Changed);
                Ok(())
            }
            Job::CleanUp => {
                self.last_clean_up = None;
                self.clean_up_if_due();
                Ok(())
            }
            Job::Delete { folders, done } => {
                let result = self.store.delete(folders.as_deref());
                self.send(WorkerEvent::Changed);
                done.send(result).ok();
                Ok(())
            }
            Job::Batch(_) | Job::Barrier(_) => Ok(()),
        }
    }

    async fn keep(
        &mut self,
        scopes: &[WorktreeScope],
        files: Vec<PathBuf>,
        label: Option<NewLabel>,
        done: &oneshot::Sender<()>,
    ) -> Result<()> {
        let mut change = match &label {
            Some(label) => {
                let change = self.store.put_label(label)?;
                self.send(WorkerEvent::Changed);
                change
            }
            None => {
                let time = now();
                self.expected_deletions.extend(
                    files
                        .iter()
                        .filter_map(|path| Some((path_key(path)?, time))),
                );
                NewChange::new(time, Cause::BeforeDelete)
            }
        };
        let maximum_file_size = self.settings.lock().maximum_file_size;
        let mut files = files
            .into_iter()
            .filter(|path| {
                scopes.iter().any(|scope| {
                    scope
                        .relative_path(path)
                        .is_some_and(|path| scope.is_recordable(&path, maximum_file_size))
                })
            })
            .collect::<VecDeque<_>>();
        while !files.is_empty() && !done.is_canceled() {
            let mut versions = Vec::new();
            let mut bytes = 0;
            while versions.len() < CHUNK_FILES
                && bytes < CHUNK_BYTES
                && let Some(path) = files.pop_front()
            {
                let Some(content) = self.read(&path).await.log_err().flatten() else {
                    continue;
                };
                bytes += content.len();
                versions.push(NewVersion {
                    path,
                    content: Some(content),
                    condition: Condition::Changed,
                    is_new: false,
                });
            }
            // The files may have been changed by the action already when it stopped waiting.
            if done.is_canceled() {
                break;
            }
            self.record(&mut change, versions)?;
        }
        Ok(())
    }

    async fn process_slow(&mut self, job: SlowJob) -> Result<()> {
        match job {
            SlowJob::Barrier(done) => {
                done.send(()).ok();
                Ok(())
            }
            SlowJob::Batch(batch) => {
                let mut change = NewChange::new(now(), batch.cause);
                let files = self.prepare(batch, &mut change)?;
                let maximum_size = self.settings.lock().maximum_size;
                self.slow.push_front(SlowJob::Files {
                    files,
                    change,
                    remaining_bytes: maximum_size / BATCH_SHARE_OF_MAXIMUM_SIZE,
                });
                Ok(())
            }
            SlowJob::Files {
                mut files,
                mut change,
                mut remaining_bytes,
            } => {
                let mut versions = Vec::new();
                let mut bytes = 0;
                while versions.len() < CHUNK_FILES
                    && bytes < CHUNK_BYTES
                    && let Some(file) = files.pop_front()
                {
                    // A file that vanished again is reported again.
                    let Some(content) = self.read(&file.path).await.log_err().flatten() else {
                        continue;
                    };
                    let size = content.len() as u64;
                    if size > remaining_bytes {
                        log::info!(
                            "local history: {} files of a large change are not kept",
                            files.len() + 1
                        );
                        files.clear();
                        break;
                    }
                    remaining_bytes -= size;
                    bytes += content.len();
                    let version = NewVersion {
                        path: file.path,
                        content: Some(content),
                        condition: Condition::Changed,
                        is_new: file.is_new,
                    };
                    match file.renamed_from {
                        Some(old_name) => {
                            let mut change = NewChange {
                                label: Some(format!("Renamed from {old_name}")),
                                ..NewChange::new(now(), Cause::Renamed)
                            };
                            self.record(&mut change, vec![version])?;
                        }
                        None => versions.push(version),
                    }
                }
                self.record(&mut change, versions)?;
                if !files.is_empty() {
                    self.slow.push_front(SlowJob::Files {
                        files,
                        change,
                        remaining_bytes,
                    });
                }
                Ok(())
            }
        }
    }

    /// Writes the deletions and the renames, and returns the files that are to be read.
    fn prepare(&mut self, batch: Batch, change: &mut NewChange) -> Result<VecDeque<BatchFile>> {
        let maximum_file_size = self.settings.lock().maximum_file_size;
        let mut removed: Vec<(PathBuf, ProjectEntryId)> = Vec::new();
        let mut present: HashMap<PathBuf, BatchFile> = HashMap::default();
        let mut added_ids: HashMap<ProjectEntryId, PathBuf> = HashMap::default();

        for (worktree_id, changes) in &batch.changes {
            let Some(scope) = batch.scopes.get(worktree_id) else {
                continue;
            };
            for (path, entry_id, path_change) in changes.iter() {
                if *path_change == PathChange::Loaded {
                    continue;
                }
                let absolute_path = scope.snapshot.absolutize(path);
                let entry = scope.snapshot.entry_for_path(path);
                if entry.is_none() {
                    if *path_change == PathChange::Removed {
                        removed.push((absolute_path, *entry_id));
                    }
                    continue;
                }
                // A program that saves through a temporary file moves it over a file that was there
                // before. That is a change of the file and not a rename.
                if matches!(path_change, PathChange::Added | PathChange::AddedOrUpdated) {
                    added_ids.insert(*entry_id, absolute_path.clone());
                }
                if scope.is_recordable(path, maximum_file_size) {
                    let is_new = *path_change == PathChange::Added;
                    present
                        .entry(absolute_path.clone())
                        .or_insert(BatchFile {
                            path: absolute_path,
                            is_new: false,
                            renamed_from: None,
                        })
                        .is_new |= is_new;
                }
            }
        }
        for path in batch.files {
            let is_recordable = batch.scopes.values().any(|scope| {
                scope
                    .relative_path(&path)
                    .is_some_and(|path| scope.is_recordable(&path, maximum_file_size))
            });
            if is_recordable {
                present.entry(path.clone()).or_insert(BatchFile {
                    path,
                    is_new: false,
                    renamed_from: None,
                });
            }
        }

        // Folders come before what is in them.
        removed.sort_by(|left, right| left.0.cmp(&right.0));
        let mut renames: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut deleted_here = Vec::new();
        let mut deleted_outside = Vec::new();
        let time = now();
        for (old_path, entry_id) in removed {
            let new_path = added_ids.get(&entry_id).cloned();
            if let Some(new_path) = new_path {
                if let Some(file) = present.get_mut(&new_path) {
                    file.is_new = false;
                    file.renamed_from = old_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned());
                }
                let is_moved_with_folder = renames.iter().any(|(old_folder, new_folder)| {
                    old_path
                        .strip_prefix(old_folder)
                        .is_ok_and(|rest| new_folder.join(rest) == new_path)
                });
                if !is_moved_with_folder {
                    self.store.rename(&old_path, &new_path, time)?;
                    self.send(WorkerEvent::Changed);
                    renames.push((old_path, new_path));
                }
                continue;
            }
            let is_expected = path_key(&old_path)
                .is_some_and(|key| self.expected_deletions.remove(&key).is_some());
            let versions = if is_expected {
                &mut deleted_here
            } else {
                &mut deleted_outside
            };
            versions.push(NewVersion {
                path: old_path,
                content: None,
                condition: Condition::Changed,
                is_new: false,
            });
        }
        self.expected_deletions
            .retain(|_, since| time.saturating_sub(*since) < CLEAN_UP_INTERVAL_MILLISECONDS);
        self.record(&mut NewChange::new(time, Cause::Deleted), deleted_here)?;
        self.record(change, deleted_outside)?;

        let mut files = present.into_values().collect::<Vec<_>>();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        if files.len() > BATCH_FILES {
            log::info!(
                "local history: {} files of a large change are not kept",
                files.len() - BATCH_FILES
            );
            files.truncate(BATCH_FILES);
        }
        Ok(files.into())
    }

    fn record(&mut self, change: &mut NewChange, versions: Vec<NewVersion>) -> Result<()> {
        if versions.is_empty() {
            return Ok(());
        }
        let labels = self
            .waiting_labels
            .iter()
            .map(|(_, label)| label)
            .collect::<Vec<_>>();
        let Recorded {
            versions,
            used_labels,
        } = self.store.record(change, &versions, &labels)?;
        let mut position = 0;
        self.waiting_labels.retain(|_| {
            position += 1;
            !used_labels.contains(&(position - 1))
        });
        if versions > 0 {
            self.has_reported_failure = false;
            self.send(WorkerEvent::Changed);
            let limits = self.limits();
            if self.store.used_bytes()? > limits.maximum_size {
                self.store.clean_up(limits, now())?;
            }
        }
        Ok(())
    }

    fn limits(&self) -> Limits {
        let settings = self.settings.lock();
        Limits {
            days: settings.days,
            maximum_size: settings.maximum_size,
        }
    }

    fn clean_up_if_due(&mut self) {
        let now = now();
        let is_due = self
            .last_clean_up
            .is_none_or(|time| now.saturating_sub(time) >= CLEAN_UP_INTERVAL_MILLISECONDS);
        if is_due {
            self.last_clean_up = Some(now);
            let result = self.store.clean_up(self.limits(), now);
            self.check(result);
        }
    }

    /// `None` for a file that is gone, too large, or that something else is still writing. In the
    /// last case the watcher reports it again.
    fn read(&self, path: &Path) -> impl Future<Output = Result<Option<Vec<u8>>>> + use<> {
        let maximum_file_size = self.settings.lock().maximum_file_size;
        let fs = self.fs.clone();
        let path = path.to_path_buf();
        async move {
            let fs = &fs;
            let path = path.as_path();
            read_unchanged(
                move || {
                    async move {
                        let metadata = fs.metadata(path).await?;
                        anyhow::Ok(
                            metadata
                                .filter(|metadata| {
                                    !metadata.is_dir
                                        && !metadata.is_symlink
                                        && metadata.len <= maximum_file_size
                                })
                                .map(|metadata| (metadata.mtime, metadata.len)),
                        )
                    }
                    .boxed()
                },
                move || fs.load_bytes(path).boxed(),
            )
            .await
        }
    }
}

/// Reads until the file is the same before and after, so that no half-written file is kept.
pub(crate) async fn read_unchanged<'a>(
    mut metadata: impl FnMut() -> BoxFuture<'a, Result<Option<(MTime, u64)>>>,
    mut load: impl FnMut() -> BoxFuture<'a, Result<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    for _ in 0..READ_ATTEMPTS {
        let Some(before) = metadata().await? else {
            return Ok(None);
        };
        let content = load().await?;
        if metadata().await? == Some(before) && content.len() as u64 == before.1 {
            return Ok(Some(content));
        }
    }
    Ok(None)
}

struct TrackedBuffer {
    buffer: WeakEntity<Buffer>,
    /// The text as it is on disk. `None` while it is not known, as during edits.
    saved_text: Option<BufferText>,
    is_new_file: bool,
    _subscription: Subscription,
}

/// Watches one project of this computer.
pub(crate) struct ProjectRecorder {
    worktree_store: Entity<WorktreeStore>,
    git_store: Entity<GitStore>,
    jobs: mpsc::UnboundedSender<Job>,
    settings: Arc<Mutex<LocalHistorySettings>>,
    buffers: HashMap<BufferId, TrackedBuffer>,
    changes: Vec<(WorktreeId, UpdatedEntriesSet)>,
    pending_batch: Option<Task<()>>,
    /// The repositories whose changed files were kept when the project was opened.
    kept_repositories: HashSet<RepositoryId>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectRecorder {
    pub fn new(
        project: &Entity<Project>,
        worktree_store: Entity<WorktreeStore>,
        buffer_store: Entity<BufferStore>,
        git_store: Entity<GitStore>,
        jobs: mpsc::UnboundedSender<Job>,
        settings: Arc<Mutex<LocalHistorySettings>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![
            cx.subscribe(project, Self::on_project_event),
            cx.subscribe(&buffer_store, Self::on_buffer_store_event),
            cx.subscribe(&git_store, Self::on_git_store_event),
        ];
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(
                &trusted_worktrees,
                |this, _, event: &TrustedWorktreesEvent, cx| {
                    if let TrustedWorktreesEvent::Trusted(worktree_store, _) = event
                        && *worktree_store == this.worktree_store.downgrade()
                    {
                        this.keep_files_different_from_git(cx);
                    }
                },
            ));
        }
        Self {
            worktree_store,
            git_store,
            jobs,
            settings,
            buffers: HashMap::default(),
            changes: Vec::new(),
            pending_batch: None,
            kept_repositories: HashSet::default(),
            _subscriptions: subscriptions,
        }
    }

    fn is_enabled(&self) -> bool {
        self.settings.lock().enabled
    }

    fn send(&self, job: Job) {
        self.jobs.unbounded_send(job).log_err();
    }

    fn scope(&self, worktree: &Entity<Worktree>, cx: &mut App) -> Option<WorktreeScope> {
        WorktreeScope::new(&self.worktree_store, worktree, cx)
    }

    pub fn scopes(&self, cx: &mut App) -> HashMap<WorktreeId, WorktreeScope> {
        let worktrees = self
            .worktree_store
            .read(cx)
            .visible_worktrees(cx)
            .collect::<Vec<_>>();
        worktrees
            .into_iter()
            .filter_map(|worktree| {
                let id = worktree.read(cx).id();
                Some((id, self.scope(&worktree, cx)?))
            })
            .collect()
    }

    fn on_project_event(
        &mut self,
        _: Entity<Project>,
        event: &ProjectEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.is_enabled() {
            return;
        }
        match event {
            ProjectEvent::WorktreeUpdatedEntries(worktree_id, changes) => {
                self.changes.push((*worktree_id, changes.clone()));
                if self.pending_batch.is_none() {
                    self.pending_batch = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(BATCH_DELAY).await;
                        this.update(cx, |this, cx| this.send_changes(cx)).ok();
                    }));
                }
            }
            ProjectEvent::EntryRenamed {
                old_abs_path,
                new_abs_path,
                ..
            } => self.send(Job::Rename {
                old_path: old_abs_path.clone(),
                new_path: new_abs_path.clone(),
            }),
            _ => {}
        }
    }

    /// Sends the changes on disk that were collected so far.
    pub fn send_changes(&mut self, cx: &mut App) {
        self.pending_batch = None;
        let changes = std::mem::take(&mut self.changes);
        if changes.is_empty() {
            return;
        }
        let scopes = self.scopes(cx);
        self.send(Job::Batch(Batch {
            scopes,
            changes,
            files: Vec::new(),
            cause: Cause::External,
        }));
    }

    fn on_git_store_event(
        &mut self,
        _: Entity<GitStore>,
        event: &GitStoreEvent,
        cx: &mut Context<Self>,
    ) {
        if let GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::StatusesChanged, _) = event {
            self.keep_files_different_from_git(cx);
        }
    }

    /// Git does not have the content of these files. A later deletion is reported only when they
    /// are gone.
    pub fn keep_files_different_from_git(&mut self, cx: &mut App) {
        if !self.is_enabled() {
            return;
        }
        let repositories = self
            .git_store
            .read(cx)
            .repositories()
            .iter()
            .filter(|(id, _)| !self.kept_repositories.contains(id))
            .map(|(id, repository)| (*id, repository.clone()))
            .collect::<Vec<_>>();
        if repositories.is_empty() {
            return;
        }
        // Later on, when the project is trusted.
        let scopes = self.scopes(cx);
        if scopes.is_empty() {
            return;
        }
        let mut files = Vec::new();
        for (id, repository) in repositories {
            let repository = repository.read(cx);
            let changed = repository
                .cached_status()
                .filter(|entry| !entry.status.is_deleted())
                .map(|entry| repository.repo_path_to_abs_path(&entry.repo_path))
                .collect::<Vec<_>>();
            if !changed.is_empty() {
                self.kept_repositories.insert(id);
                files.extend(changed);
            }
        }
        if !files.is_empty() {
            // Git reports a change after the watcher. In a repository that was clean so far, the
            // files are different because of that change.
            self.send_changes(cx);
            self.send(Job::Batch(Batch {
                scopes,
                changes: Vec::new(),
                files,
                cause: Cause::DifferentFromGit,
            }));
        }
    }

    fn on_buffer_store_event(
        &mut self,
        _: Entity<BufferStore>,
        event: &BufferStoreEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            BufferStoreEvent::BufferAdded(buffer) => self.add_buffer(buffer, cx),
            BufferStoreEvent::BufferDropped(id) => {
                self.buffers.remove(id);
            }
            _ => {}
        }
    }

    fn add_buffer(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let subscription = cx.subscribe(buffer, Self::on_buffer_event);
        let (id, exists, saved_text) = {
            let buffer = buffer.read(cx);
            let exists = buffer.file().is_some_and(|file| file.disk_state().exists());
            (
                buffer.remote_id(),
                exists,
                (exists && !buffer.is_dirty()).then(|| BufferText::new(buffer)),
            )
        };
        self.buffers.insert(
            id,
            TrackedBuffer {
                buffer: buffer.downgrade(),
                saved_text,
                is_new_file: !exists,
                _subscription: subscription,
            },
        );
        if exists && self.is_enabled() && !self.is_in_repository(buffer, cx) {
            self.send_file(buffer, Cause::Opened, false, cx);
        }
    }

    fn is_in_repository(&self, buffer: &Entity<Buffer>, cx: &App) -> bool {
        let Some(file) = File::from_dyn(buffer.read(cx).file()) else {
            return false;
        };
        let path = ProjectPath {
            worktree_id: file.worktree_id(cx),
            path: file.path.clone(),
        };
        self.git_store
            .read(cx)
            .repository_and_path_for_project_path(&path, cx)
            .is_some()
    }

    /// The path of the buffer's file, if versions of it may be kept.
    pub fn recordable_path(&self, buffer: &Entity<Buffer>, cx: &mut App) -> Option<PathBuf> {
        let file = File::from_dyn(buffer.read(cx).file())?.clone();
        let scope = self.scope(&file.worktree, cx)?;
        scope
            .is_recordable(&file.path, self.settings.lock().maximum_file_size)
            .then(|| scope.snapshot.absolutize(&file.path))
    }

    fn send_file(&self, buffer: &Entity<Buffer>, cause: Cause, is_new: bool, cx: &mut App) {
        if let Some(path) = self.recordable_path(buffer, cx) {
            self.send(Job::Files {
                files: vec![path],
                cause,
                label: None,
                is_new,
            });
        }
    }

    fn send_before(
        &self,
        buffer: &Entity<Buffer>,
        text: BufferText,
        condition: Condition,
        cx: &mut App,
    ) {
        if let Some(path) = self.recordable_path(buffer, cx) {
            self.send(Job::Before {
                path,
                text,
                condition,
            });
        }
    }

    /// Keeps edits that are not saved, before something replaces them.
    pub fn send_unsaved(&self, buffer: &Entity<Buffer>, cx: &mut App) {
        if !self.is_enabled() || !buffer.read(cx).is_dirty() {
            return;
        }
        if let Some(path) = self.recordable_path(buffer, cx) {
            let text = BufferText::new(buffer.read(cx));
            self.send(Job::Unsaved { path, text });
        }
    }

    /// Keeps files that were brought back to an older version. They had versions before, so only
    /// their names are checked: the project does not list a file yet that was just written.
    pub fn send_reverted(&self, files: Vec<PathBuf>, label: String, cx: &mut App) {
        if !self.is_enabled() {
            return;
        }
        let scopes = self.scopes(cx);
        let files = files
            .into_iter()
            .filter(|path| {
                scopes.values().any(|scope| {
                    scope
                        .relative_path(path)
                        .is_some_and(|path| scope.allows_name(&path))
                })
            })
            .collect::<Vec<_>>();
        self.send(Job::Files {
            files,
            cause: Cause::Reverted,
            label: Some(label),
            is_new: false,
        });
    }

    fn on_buffer_event(
        &mut self,
        buffer: Entity<Buffer>,
        event: &BufferEvent,
        cx: &mut Context<Self>,
    ) {
        let is_enabled = self.is_enabled();
        let id = buffer.read(cx).remote_id();
        match event {
            BufferEvent::DirtyChanged => {
                if !is_enabled || !buffer.read(cx).is_dirty() {
                    return;
                }
                let text = self
                    .buffers
                    .get(&id)
                    .and_then(|tracked| tracked.saved_text.clone());
                if let Some(text) = text {
                    self.send_before(&buffer, text, Condition::Changed, cx);
                }
            }
            BufferEvent::Saved => {
                let saved_text = {
                    let buffer = buffer.read(cx);
                    (!buffer.is_dirty()).then(|| BufferText::new(buffer))
                };
                let mut is_new = false;
                if let Some(tracked) = self.buffers.get_mut(&id) {
                    tracked.saved_text = saved_text;
                    is_new = std::mem::take(&mut tracked.is_new_file);
                }
                if is_enabled {
                    self.send_file(&buffer, Cause::Saved, is_new, cx);
                }
            }
            BufferEvent::Reloaded => {
                let new_text = {
                    let buffer = buffer.read(cx);
                    (!buffer.is_dirty()).then(|| BufferText::new(buffer))
                };
                let old_text = self
                    .buffers
                    .get_mut(&id)
                    .and_then(|tracked| std::mem::replace(&mut tracked.saved_text, new_text));
                // Another window that shows the same file may have kept both texts already.
                if is_enabled && let Some(text) = old_text {
                    self.send_before(&buffer, text, Condition::Unknown, cx);
                }
            }
            _ => {}
        }
    }

    /// Keeps the files, and puts the label. The task ends when that is done.
    pub fn before(&mut self, action: RiskyAction, cx: &mut Context<Self>) -> Task<()> {
        if !self.is_enabled() {
            return Task::ready(());
        }
        self.send_changes(cx);
        let scopes = self.scopes(cx).into_values().collect::<Vec<_>>();
        let keys = scopes.iter().filter_map(WorktreeScope::key).collect();
        if scopes.is_empty() || (action.label.is_none() && action.files.is_empty()) {
            return Task::ready(());
        }
        let label = action.label.map(|text| NewLabel {
            time: now(),
            cause: Cause::Action,
            text: text.to_string(),
            scopes: keys,
        });

        let files = action.files.iter().cloned().collect::<HashSet<_>>();
        let (done, is_done) = oneshot::channel();
        self.send(Job::Keep {
            scopes,
            files: action.files,
            label,
            done,
        });
        if !files.is_empty() {
            let buffers = self
                .buffers
                .values()
                .filter_map(|tracked| tracked.buffer.upgrade())
                .filter(|buffer| {
                    File::from_dyn(buffer.read(cx).file()).is_some_and(|file| {
                        files.contains(&file.worktree.read(cx).absolutize(&file.path))
                    })
                })
                .collect::<Vec<_>>();
            for buffer in buffers {
                self.send_unsaved(&buffer, cx);
            }
        }

        let timeout = cx.background_executor().timer(KEEP_TIMEOUT);
        cx.background_spawn(async move {
            let timeout = pin!(timeout);
            if let Either::Right(_) = future::select(is_done, timeout).await {
                log::warn!("local history: an action did not wait for all of its files");
            }
        })
    }
}
