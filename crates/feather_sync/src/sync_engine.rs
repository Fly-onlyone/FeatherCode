//! One pass of Backup and Sync: read the archive, take over what is newer in it, and write
//! what is newer here.
//!
//! No file says when a setting was changed, so a state file on each computer keeps the hash
//! and the time of every category. A changed hash is a change now. The archive keeps the
//! time too, and the newest time wins for each category. When the times are equal, the
//! larger hash wins, so that all computers decide alike.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use fs::{FileLock, FileLockKind, Fs};
use futures::{
    future::{BoxFuture, Either, select},
    pin_mut,
};
use gpui::BackgroundExecutor;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use util::ResultExt as _;

use crate::{
    archive::{
        Archive, ArchiveCategory, ArchiveError, ArchiveLocation, ArchiveStorage, CategoryContent,
        MAX_ARCHIVE_BYTES,
    },
    local_files::{
        FileChange, KeptBackReason, LocalContent, LocalFilesError, LocalPaths, LocalSnapshot,
        SettingsWrite, WriteOutcome, files_are_unchanged, settings_are_readable, write_files,
    },
    setting_categories::{Category, classify, decode_pointer, known_patterns, never_leaves},
};

/// Reading a file that a cloud service has only online can take this long.
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(60);
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an archive must be gone before it is written again: a cloud service can take it
/// away for a moment while it replaces it.
pub(crate) const MISSING_ARCHIVE_GRACE: Duration = Duration::from_secs(50);
const MAX_ATTEMPTS: usize = 5;

/// Stands in the place of a hash for an item that was kept back.
const KEPT_BACK: &str = "kept back";

/// Milliseconds since 1970.
pub(crate) type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;
pub(crate) type SettingsWriter =
    Arc<dyn Fn(SettingsWrite) -> BoxFuture<'static, Result<WriteOutcome>> + Send + Sync>;

/// The answer to the question that is asked when an archive exists at a newly chosen path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Winner {
    Archive,
    ThisComputer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncRequest {
    pub archive_path: PathBuf,
    pub categories: BTreeSet<Category>,
    pub winner: Option<Winner>,
    /// The user asked for it, so a missing archive is written at once.
    pub is_manual: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SyncReport {
    pub synced_at: u64,
    pub applied: BTreeSet<Category>,
    pub uploaded: BTreeSet<Category>,
    pub kept_back: Vec<KeptBackItem>,
}

/// Something that would be synced, but stays on this computer because of its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptBackItem {
    pub name: String,
    pub reason: KeptBackReason,
}

/// Why the settings are not in sync. The text of each is shown to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SyncProblem {
    NeedsChoice {
        devices: BTreeSet<String>,
        changed_at: u64,
    },
    PathNotUsable,
    FolderMissing(PathBuf),
    ArchiveMissing(PathBuf),
    ArchiveUnreadable {
        path: PathBuf,
        error: String,
    },
    ArchiveNotResponding(PathBuf),
    ArchiveDamaged {
        path: PathBuf,
        error: String,
    },
    ArchiveNewer(PathBuf),
    ArchiveNotWritable {
        path: PathBuf,
        error: String,
    },
    ContentTooLarge(String),
    SettingsSyntax,
    LocalFiles(String),
    Busy,
}

impl SyncProblem {
    pub fn message(&self) -> String {
        match self {
            Self::NeedsChoice { .. } => {
                "There is already an archive at this path. Choose which settings win.".into()
            }
            Self::PathNotUsable => {
                "The path must be the full path of a file, for example D:\\Cloud\\feather-settings.zip."
                    .into()
            }
            Self::FolderMissing(folder) => format!(
                "The folder {} cannot be found. The settings are synced again when it is back.",
                folder.display()
            ),
            Self::ArchiveMissing(path) => format!(
                "The archive {} is gone. It is written again in a minute if it does not come back.",
                path.display()
            ),
            Self::ArchiveUnreadable { path, error } => format!(
                "The archive {} cannot be read at the moment. It was left as it is and is tried again later. ({error})",
                path.display()
            ),
            Self::ArchiveNotResponding(path) => format!(
                "The archive {} does not respond. It may be available online only. It is tried again later.",
                path.display()
            ),
            Self::ArchiveDamaged { path, error } => format!(
                "The file {} is incomplete or is not an archive of Backup and Sync. It was left as it is and is tried again later. If this stays, delete the file or choose another path. ({error})",
                path.display()
            ),
            Self::ArchiveNewer(path) => format!(
                "The archive {} was written by a newer version of Feather. It was left as it is. Update Feather on this computer to sync again.",
                path.display()
            ),
            Self::ArchiveNotWritable { path, error } => format!(
                "The archive {} cannot be written at the moment. It is tried again later. ({error})",
                path.display()
            ),
            Self::ContentTooLarge(error) => {
                format!("The settings do not fit into the archive. ({error})")
            }
            Self::SettingsSyntax => {
                "Your settings.json has a syntax error, so it was left as it is and nothing is synced. Fix the error to sync again.".into()
            }
            Self::LocalFiles(error) => {
                format!("The settings files of this computer cannot be read or changed. ({error})")
            }
            Self::Busy => {
                "The settings or the archive are being changed by another program. The sync is tried again later.".into()
            }
        }
    }
}

impl From<LocalFilesError> for SyncProblem {
    fn from(error: LocalFilesError) -> Self {
        match error {
            LocalFilesError::SettingsSyntax => Self::SettingsSyntax,
            LocalFilesError::Other(error) => local_files_problem(error),
        }
    }
}

fn local_files_problem(error: anyhow::Error) -> SyncProblem {
    SyncProblem::LocalFiles(format!("{error:#}"))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct SyncState {
    /// Tells the temporary files of two computers in one folder apart.
    computer_id: String,
    /// The archive that `categories` belongs to.
    archive_path: Option<PathBuf>,
    synced_at: Option<u64>,
    missing_since: Option<u64>,
    /// Kept for the categories that are switched off too, so that the newest change still
    /// wins when one is switched on again.
    categories: BTreeMap<Category, CategoryState>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CategoryState {
    changed_at: u64,
    /// The hash of the category in the archive when both were last the same.
    sha256: String,
    /// There is a change that the archive does not have yet.
    is_pending: bool,
    /// The files may be written only in part, because Feather ended while it took over the
    /// archive's version. Differences are not changes of the user then.
    is_applying: bool,
    /// The patterns this computer knew, so that a setting that a new version of Feather
    /// begins to sync does not look like a change.
    known: BTreeSet<String>,
    items: BTreeMap<String, String>,
}

impl CategoryState {
    fn record(&mut self, category: Category, content: &LocalContent) {
        self.known = known_patterns(category).clone();
        self.items = self.current_items(content);
    }

    /// The hashes of all items. An item that was kept back and is gone keeps its mark, because
    /// its removal must not reach the other computers, which never saw it.
    fn current_items(&self, content: &LocalContent) -> BTreeMap<String, String> {
        let mut items = item_hashes(content);
        for (key, hash) in &self.items {
            if hash == KEPT_BACK && !items.contains_key(key) {
                items.insert(key.clone(), hash.clone());
            }
        }
        items
    }

    fn set_in_sync_with(&mut self, stored: &ArchiveCategory) {
        self.changed_at = stored.changed_at;
        self.sha256 = stored.sha256.clone();
        self.is_pending = false;
        self.is_applying = false;
    }

    fn differs_from(&self, content: &LocalContent) -> bool {
        self.items
            .keys()
            .chain(content.items.keys())
            .filter(|key| !content.kept_back.contains_key(*key))
            .filter(|key| classify(key).is_some_and(|(pattern, _)| self.known.contains(&pattern)))
            .any(|key| {
                let current = content.items.get(key).map(|value| value.hash());
                match (self.items.get(key), current) {
                    // It was kept back and is gone now. Other computers may still have theirs.
                    (Some(before), None) if before == KEPT_BACK => false,
                    (before, current) => before != current.as_ref(),
                }
            })
    }

    fn compare(&self, stored: &ArchiveCategory) -> Comparison {
        if self.is_applying {
            return Comparison::ArchiveIsNewer;
        }
        if self.is_pending {
            return if stored.changed_at > self.changed_at {
                Comparison::ArchiveIsNewer
            } else {
                Comparison::ThisIsNewer
            };
        }
        match (stored.changed_at, &stored.sha256).cmp(&(self.changed_at, &self.sha256)) {
            std::cmp::Ordering::Less => Comparison::ThisIsNewer,
            std::cmp::Ordering::Equal => Comparison::Same,
            std::cmp::Ordering::Greater => Comparison::ArchiveIsNewer,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Comparison {
    Same,
    ArchiveIsNewer,
    ThisIsNewer,
}

impl SyncState {
    fn category(&mut self, category: Category) -> &mut CategoryState {
        self.categories.entry(category).or_default()
    }

    /// Starts to share an archive. A category that is not in it is added to it, whoever wins.
    fn join(&mut self, local: &LocalSnapshot, archive: Option<&Archive>, winner: Winner, now: u64) {
        self.synced_at = None;
        self.missing_since = None;
        self.categories.clear();
        for category in Category::ALL {
            let mut state = CategoryState::default();
            state.record(category, local.content(category));
            let stored = archive.and_then(|archive| archive.categories.get(&category));
            match (stored, winner) {
                // The time is 0, so whatever the archive has is newer.
                (Some(_), Winner::Archive) => {}
                (Some(stored), Winner::ThisComputer) => {
                    state.changed_at = now.max(stored.changed_at.saturating_add(1));
                    state.is_pending = true;
                }
                (None, _) => {
                    state.changed_at = now;
                    state.is_pending = true;
                }
            }
            self.categories.insert(category, state);
        }
    }

    fn record_local_changes(&mut self, local: &LocalSnapshot, now: u64) -> BTreeSet<Category> {
        let mut changed = BTreeSet::new();
        for (category, state) in &mut self.categories {
            let content = local.content(*category);
            if state.is_applying || !state.differs_from(content) {
                continue;
            }
            state.changed_at = now.max(state.changed_at.saturating_add(1));
            state.is_pending = true;
            // Patterns that are new in this version are compared with the archive first.
            let mut items = state.current_items(content);
            items.retain(|key, _| {
                classify(key).is_none_or(|(pattern, _)| state.known.contains(&pattern))
            });
            state.items = items;
            changed.insert(*category);
        }
        changed
    }
}

fn item_hashes(content: &LocalContent) -> BTreeMap<String, String> {
    content
        .items
        .iter()
        .map(|(key, value)| (key.clone(), value.hash()))
        .chain(
            content
                .kept_back
                .keys()
                .map(|key| (key.clone(), KEPT_BACK.to_string())),
        )
        .collect()
}

struct FoundArchive {
    digest: [u8; 32],
    archive: Archive,
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// A category that is taken over from the archive, or only the given patterns of it.
struct TakeOver {
    category: Category,
    stored: ArchiveCategory,
    patterns: BTreeSet<String>,
    is_whole: bool,
}

enum Step {
    Done,
    /// Something changed under the pass. Nothing is lost by starting it again.
    Again,
}

pub(crate) struct SyncEngine {
    pub fs: Arc<dyn Fs>,
    pub storage: Arc<dyn ArchiveStorage>,
    pub paths: LocalPaths,
    pub executor: BackgroundExecutor,
    pub device_name: String,
    pub now: Clock,
    pub write_settings: SettingsWriter,
}

impl SyncEngine {
    pub async fn sync(&self, request: &SyncRequest) -> Result<SyncReport, SyncProblem> {
        let path = &request.archive_path;
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(SyncProblem::PathNotUsable);
        }
        let _lock = self.lock_state().await?;
        let mut state = self.load_state().await?;
        let mut report = SyncReport::default();
        for _ in 0..MAX_ATTEMPTS {
            match self.attempt(request, &mut state, &mut report).await? {
                Step::Done => {
                    report.synced_at = state.synced_at.unwrap_or_default();
                    return Ok(report);
                }
                Step::Again => {}
            }
        }
        Err(SyncProblem::Busy)
    }

    /// Forgets the archive after Backup and Sync was switched off, so that the question
    /// which side wins is asked when it is switched on again.
    pub async fn leave(&self) -> Result<(), SyncProblem> {
        if !self.fs.is_file(&self.paths.state).await {
            return Ok(());
        }
        // With a broken settings file every switch looks as if it was off.
        if !settings_are_readable(self.fs.as_ref(), &self.paths).await {
            return Ok(());
        }
        let _lock = self.lock_state().await?;
        let mut state = self.load_state().await?;
        if state.archive_path.take().is_some() {
            state.categories.clear();
            state.missing_since = None;
            self.save_state(&state).await?;
        }
        Ok(())
    }

    /// When this computer was last in sync with the archive at the path.
    pub async fn last_synced_at(&self, archive_path: &Path) -> Option<u64> {
        let state = self.load_state().await.ok()?;
        (state.archive_path.as_deref() == Some(archive_path))
            .then_some(state.synced_at)
            .flatten()
    }

    async fn attempt(
        &self,
        request: &SyncRequest,
        state: &mut SyncState,
        report: &mut SyncReport,
    ) -> Result<Step, SyncProblem> {
        let path = &request.archive_path;
        let now = (self.now)();
        let mut local = LocalSnapshot::load(self.fs.as_ref(), &self.paths).await?;
        report.kept_back = kept_back_items(&local, &request.categories);

        let mut changed_now = BTreeSet::new();
        let is_joined = state.archive_path.as_ref() == Some(path);
        if is_joined {
            // Before the archive is read, because the time counts when it cannot be reached.
            changed_now = state.record_local_changes(&local, now);
            if !changed_now.is_empty() {
                self.save_state(state).await?;
            }
        }

        let found = self.read_archive(path).await?;
        match &found {
            Some(found) if !is_joined => {
                let winner = if found.archive.categories.is_empty() {
                    Winner::ThisComputer
                } else {
                    request.winner.ok_or_else(|| needs_choice(&found.archive))?
                };
                state.join(&local, Some(&found.archive), winner, now);
                state.archive_path = Some(path.clone());
                self.save_state(state).await?;
            }
            // Saved after the archive is written: until then another computer can be first,
            // and the question must be asked.
            None if !is_joined => state.join(&local, None, Winner::ThisComputer, now),
            Some(_) => state.missing_since = None,
            None => {
                let missing_since = state.missing_since.filter(|since| *since <= now);
                let is_gone = missing_since.is_some_and(|since| {
                    u128::from(now - since) >= MISSING_ARCHIVE_GRACE.as_millis()
                });
                if !is_gone && !request.is_manual {
                    if missing_since.is_none() {
                        state.missing_since = Some(now);
                        self.save_state(state).await?;
                    }
                    return Err(SyncProblem::ArchiveMissing(path.clone()));
                }
            }
        }

        let previous_digest = found.as_ref().map(|found| found.digest);
        let mut archive = found.map(|found| found.archive).unwrap_or_default();

        let mut take_overs = Vec::new();
        for category in &request.categories {
            let Some(stored) = archive.categories.get(category) else {
                continue;
            };
            let known = known_patterns(*category);
            let state = state.category(*category);
            if changed_now.contains(category) {
                // The other computer's clock can be ahead, and this change is newer than
                // what was in the archive before it.
                state.changed_at = state.changed_at.max(stored.changed_at.saturating_add(1));
            }
            let is_whole = state.compare(stored) == Comparison::ArchiveIsNewer;
            let patterns = known
                .iter()
                .filter(|pattern| stored.content.covers.contains(*pattern))
                .filter(|pattern| is_whole || !state.known.contains(*pattern))
                .cloned()
                .collect::<BTreeSet<_>>();
            if is_whole || !patterns.is_empty() {
                take_overs.push(TakeOver {
                    category: *category,
                    stored: stored.clone(),
                    patterns,
                    is_whole,
                });
            }
        }
        if !changed_now.is_empty() {
            self.save_state(state).await?;
        }
        if !take_overs.is_empty() {
            match self.take_over(&take_overs, local, state).await? {
                Some(changed) => local = changed,
                None => return Ok(Step::Again),
            }
            report.applied.extend(
                take_overs
                    .iter()
                    .filter(|take_over| take_over.is_whole)
                    .map(|take_over| take_over.category),
            );
        }

        let mut written = Vec::new();
        for category in &request.categories {
            let content = local.content(*category);
            let state = state.category(*category);
            let stored = archive.categories.get(category);
            let changed_at = match stored {
                None => state.changed_at.max(1),
                Some(stored) => match state.compare(stored) {
                    Comparison::ThisIsNewer => state.changed_at,
                    _ if has_uncovered_items(content, stored) => {
                        now.max(stored.changed_at.saturating_add(1))
                    }
                    _ => continue,
                },
            };
            let new_content = merge_into_archive(*category, content, state, stored);
            if let Some(stored) = stored.filter(|stored| stored.content == new_content) {
                state.set_in_sync_with(stored);
                state.record(*category, content);
                continue;
            }
            let entry = ArchiveCategory::new(changed_at, self.device_name.clone(), new_content)
                .map_err(local_files_problem)?;
            archive.categories.insert(*category, entry);
            written.push(*category);
        }

        if !written.is_empty() {
            let bytes = archive
                .to_bytes()
                .await
                .map_err(|error| SyncProblem::ContentTooLarge(format!("{error:#}")))?;
            let is_written = self
                .write_archive(path, bytes, previous_digest, &state.computer_id)
                .await?;
            if !is_written {
                return Ok(Step::Again);
            }
            for category in &written {
                let Some(stored) = archive.categories.get(category) else {
                    continue;
                };
                let state = state.category(*category);
                state.set_in_sync_with(stored);
                state.record(*category, local.content(*category));
            }
            report.uploaded.extend(written);
        }

        state.archive_path = Some(path.clone());
        state.missing_since = None;
        state.synced_at = Some(now);
        self.save_state(state).await?;
        Ok(Step::Done)
    }

    /// Writes the archive's version of the categories into the files of this computer.
    /// Returns `None` when a file was changed since `local` was read.
    async fn take_over(
        &self,
        take_overs: &[TakeOver],
        mut local: LocalSnapshot,
        state: &mut SyncState,
    ) -> Result<Option<LocalSnapshot>, SyncProblem> {
        let mut changes = BTreeMap::new();
        for take_over in take_overs {
            let content = local.content(take_over.category);
            let stored = &take_over.stored.content;
            for key in content.items.keys().chain(stored.items.keys()) {
                let is_taken_over = classify(key).is_some_and(|(pattern, category)| {
                    category == take_over.category && take_over.patterns.contains(&pattern)
                });
                let value = stored.items.get(key);
                if !is_taken_over
                    || content.kept_back.contains_key(key)
                    || value == content.items.get(key)
                    || (value.is_none() && stored.kept_back.contains(key))
                {
                    continue;
                }
                changes.insert(key.clone(), value.cloned());
            }
        }

        if !changes.is_empty() {
            let applied = local
                .apply(&self.paths, &changes)
                .map_err(local_files_problem)?;

            let mut marked = Vec::new();
            for take_over in take_overs.iter().filter(|take_over| take_over.is_whole) {
                let state = state.category(take_over.category);
                if !state.is_applying {
                    state.is_applying = true;
                    marked.push(take_over.category);
                }
            }
            self.save_state(state).await?;

            let outcome = self
                .write_settings_if_unchanged(&applied.files, applied.settings)
                .await;
            if !matches!(outcome, Ok(WriteOutcome::Written)) {
                // Nothing was written, so later changes of the user are changes again.
                for category in marked {
                    state.category(category).is_applying = false;
                }
                self.save_state(state).await?;
                outcome.map_err(local_files_problem)?;
                return Ok(None);
            }
            write_files(self.fs.as_ref(), applied.files)
                .await
                .map_err(local_files_problem)?;
            local = applied.snapshot;
        }

        for take_over in take_overs {
            let content = local.content(take_over.category);
            let state = state.category(take_over.category);
            if take_over.is_whole {
                state.set_in_sync_with(&take_over.stored);
                state.record(take_over.category, content);
            } else {
                state.known.extend(take_over.patterns.iter().cloned());
                state
                    .items
                    .extend(item_hashes(content).into_iter().filter(|(key, _)| {
                        classify(key)
                            .is_some_and(|(pattern, _)| take_over.patterns.contains(&pattern))
                    }));
            }
        }
        self.save_state(state).await?;
        Ok(Some(local))
    }

    async fn write_settings_if_unchanged(
        &self,
        files: &[FileChange],
        settings: Option<SettingsWrite>,
    ) -> Result<WriteOutcome> {
        if !files_are_unchanged(self.fs.as_ref(), files).await? {
            return Ok(WriteOutcome::ChangedMeanwhile);
        }
        match settings {
            Some(write) => (self.write_settings)(write).await,
            None => Ok(WriteOutcome::Written),
        }
    }

    async fn read_archive(&self, path: &Path) -> Result<Option<FoundArchive>, SyncProblem> {
        let Some(bytes) = self.read_bytes(path).await? else {
            return Ok(None);
        };
        let digest = digest(&bytes);
        match Archive::from_bytes(bytes).await {
            Ok(archive) => Ok(Some(FoundArchive { digest, archive })),
            Err(ArchiveError::NewerFormat) => Err(SyncProblem::ArchiveNewer(path.to_path_buf())),
            Err(ArchiveError::Damaged(error)) => Err(SyncProblem::ArchiveDamaged {
                path: path.to_path_buf(),
                error: format!("{error:#}"),
            }),
        }
    }

    async fn read_bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, SyncProblem> {
        let unreadable = |error: anyhow::Error| SyncProblem::ArchiveUnreadable {
            path: path.to_path_buf(),
            error: format!("{error:#}"),
        };
        let location = self
            .with_timeout(path, self.storage.locate(path))
            .await?
            .map_err(unreadable)?;
        match location {
            ArchiveLocation::Missing => Ok(None),
            ArchiveLocation::FolderMissing => Err(SyncProblem::FolderMissing(
                path.parent().unwrap_or(path).to_path_buf(),
            )),
            ArchiveLocation::NotAFile => Err(SyncProblem::PathNotUsable),
            ArchiveLocation::Present { length } if length > MAX_ARCHIVE_BYTES => {
                Err(SyncProblem::ArchiveDamaged {
                    path: path.to_path_buf(),
                    error: "it is larger than any valid archive".into(),
                })
            }
            ArchiveLocation::Present { .. } => {
                let bytes = self
                    .with_timeout(path, self.storage.read(path))
                    .await?
                    .map_err(unreadable)?;
                Ok(Some(bytes))
            }
        }
    }

    /// Returns `false` when the archive was changed since it was read.
    async fn write_archive(
        &self,
        path: &Path,
        bytes: Vec<u8>,
        previous_digest: Option<[u8; 32]>,
        computer_id: &str,
    ) -> Result<bool, SyncProblem> {
        let temporary = temporary_path(path, computer_id);
        let result = self
            .write_and_replace(path, &temporary, &bytes, previous_digest)
            .await;
        if !matches!(result, Ok(true)) {
            // Fails when the folder is gone too. The next write uses the same name.
            self.with_timeout(path, self.storage.remove_temporary(&temporary))
                .await?
                .log_err();
        }
        result
    }

    async fn write_and_replace(
        &self,
        path: &Path,
        temporary: &Path,
        bytes: &[u8],
        previous_digest: Option<[u8; 32]>,
    ) -> Result<bool, SyncProblem> {
        let not_writable = |error: anyhow::Error| SyncProblem::ArchiveNotWritable {
            path: path.to_path_buf(),
            error: format!("{error:#}"),
        };
        self.with_timeout(path, self.storage.write_temporary(temporary, bytes))
            .await?
            .map_err(not_writable)?;
        let current_digest = self.read_bytes(path).await?.map(|bytes| digest(&bytes));
        if current_digest != previous_digest {
            return Ok(false);
        }
        self.with_timeout(path, self.storage.replace(temporary, path))
            .await?
            .map_err(not_writable)?;
        Ok(true)
    }

    async fn with_timeout<T>(
        &self,
        path: &Path,
        operation: impl Future<Output = T>,
    ) -> Result<T, SyncProblem> {
        let timer = self.executor.timer(ARCHIVE_TIMEOUT);
        pin_mut!(operation, timer);
        match select(operation, timer).await {
            Either::Left((result, _)) => Ok(result),
            Either::Right(_) => Err(SyncProblem::ArchiveNotResponding(path.to_path_buf())),
        }
    }

    /// Two running versions of Feather can share the state file.
    async fn lock_state(&self) -> Result<FileLock, SyncProblem> {
        let path = self.paths.state.with_extension("lock");
        let lock = self.fs.lock_file(&path, FileLockKind::Exclusive);
        let timer = self.executor.timer(LOCK_TIMEOUT);
        pin_mut!(lock, timer);
        match select(lock, timer).await {
            Either::Left((lock, _)) => lock.map_err(local_files_problem),
            Either::Right(_) => Err(SyncProblem::Busy),
        }
    }

    async fn load_state(&self) -> Result<SyncState, SyncProblem> {
        let mut state = if self.fs.is_file(&self.paths.state).await {
            let text = self
                .fs
                .load(&self.paths.state)
                .await
                .map_err(local_files_problem)?;
            // Without a readable state the question which side wins is asked again, which is
            // better than to guess.
            serde_json::from_str::<SyncState>(&text)
                .context("the state of Backup and Sync cannot be read and is started anew")
                .log_err()
                .unwrap_or_default()
        } else {
            SyncState::default()
        };
        if state.computer_id.is_empty() {
            state.computer_id = uuid::Uuid::new_v4().simple().to_string();
        }
        Ok(state)
    }

    async fn save_state(&self, state: &SyncState) -> Result<(), SyncProblem> {
        let text = serde_json::to_string_pretty(state)
            .context("failed to write the state of Backup and Sync")
            .map_err(local_files_problem)?;
        self.fs
            .atomic_write(self.paths.state.clone(), text)
            .await
            .map_err(local_files_problem)
    }
}

/// `~` at the start and `.tmp` at the end make cloud services ignore the file.
fn temporary_path(path: &Path, computer_id: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    path.with_file_name(format!("~{name}.{computer_id}.tmp"))
}

fn needs_choice(archive: &Archive) -> SyncProblem {
    SyncProblem::NeedsChoice {
        devices: archive
            .categories
            .values()
            .map(|stored| stored.device.clone())
            .collect(),
        changed_at: archive
            .categories
            .values()
            .map(|stored| stored.changed_at)
            .max()
            .unwrap_or_default(),
    }
}

fn has_uncovered_items(content: &LocalContent, stored: &ArchiveCategory) -> bool {
    content.items.keys().any(|key| {
        classify(key).is_some_and(|(pattern, _)| !stored.content.covers.contains(&pattern))
    })
}

/// What the archive holds after this computer's version was written. Items that this computer
/// cannot see are kept: those of a newer version, and those it keeps back.
fn merge_into_archive(
    category: Category,
    content: &LocalContent,
    state: &CategoryState,
    stored: Option<&ArchiveCategory>,
) -> CategoryContent {
    let known = known_patterns(category);
    let mut merged = CategoryContent {
        items: content.items.clone(),
        covers: known.clone(),
        kept_back: content.kept_back.keys().cloned().collect(),
    };
    let Some(stored) = stored else {
        return merged;
    };
    for (key, value) in &stored.content.items {
        if merged.items.contains_key(key) {
            continue;
        }
        let is_unknown = classify(key).is_none_or(|(pattern, _)| !known.contains(&pattern))
            && !never_leaves(key);
        let is_kept_back = content.kept_back.contains_key(key)
            || state.items.get(key).is_some_and(|hash| hash == KEPT_BACK);
        if is_unknown || is_kept_back {
            merged.items.insert(key.clone(), value.clone());
        }
    }
    merged.covers.extend(
        stored
            .content
            .covers
            .iter()
            .filter(|pattern| !never_leaves(pattern))
            .cloned(),
    );
    merged.kept_back.extend(
        stored
            .content
            .kept_back
            .iter()
            .filter(|key| !never_leaves(key))
            .cloned(),
    );
    let CategoryContent {
        items, kept_back, ..
    } = &mut merged;
    kept_back.retain(|key| !items.contains_key(key));
    merged
}

fn kept_back_items(local: &LocalSnapshot, categories: &BTreeSet<Category>) -> Vec<KeptBackItem> {
    categories
        .iter()
        .flat_map(|category| &local.content(*category).kept_back)
        .map(|(key, reason)| KeptBackItem {
            name: decode_pointer(key).map_or_else(|| key.clone(), |path| path.join(".")),
            reason: *reason,
        })
        .collect()
}
