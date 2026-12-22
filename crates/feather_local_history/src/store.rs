//! The database of Local History. Everything here blocks, so it runs in the background only.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use futures::channel::mpsc::UnboundedSender;
use parking_lot::Mutex;
use sha2::{Digest as _, Sha256};
use sqlez::{
    connection::Connection,
    domain::{Domain, Migrator as _},
    migrations::UnknownMigrationsError,
};
use util::{ResultExt as _, paths::SanitizedPath};

pub(crate) const FILE_NAME: &str = "history.sqlite";
const DAMAGED_FILE_NAME: &str = "damaged-history.sqlite";
/// SQLite keeps the last writes in the first one, and an index of them in the second one.
const COMPANION_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

const COMPRESSION_LEVEL: i32 = 3;
const MILLISECONDS_IN_A_DAY: i64 = 24 * 60 * 60 * 1000;
/// Two reports of one change, by the editor and by the file watcher, are this close.
const SAME_CHANGE_MILLISECONDS: i64 = 10_000;

enum LocalHistoryDomain {}

impl Domain for LocalHistoryDomain {
    const NAME: &str = "LocalHistory";

    // A row of `changes` is a moment: something happened to files, or a label was put. `scope` is
    // set for labels only, and is the key of the folder that the label is for. A version without
    // content says that the file was gone at that moment.
    const MIGRATIONS: &[&str] = &["
        CREATE TABLE contents (
            id INTEGER PRIMARY KEY,
            hash BLOB NOT NULL UNIQUE,
            size INTEGER NOT NULL,
            data BLOB NOT NULL
        );
        CREATE TABLE files (
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL,
            path_key TEXT NOT NULL UNIQUE
        );
        CREATE TABLE changes (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            time INTEGER NOT NULL,
            cause TEXT NOT NULL,
            label TEXT,
            scope TEXT
        );
        CREATE TABLE versions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            change_id INTEGER NOT NULL,
            file_id INTEGER NOT NULL,
            content_id INTEGER,
            is_new INTEGER NOT NULL,
            last_seen INTEGER NOT NULL
        );
        CREATE INDEX versions_by_file ON versions (file_id, id);
        CREATE INDEX versions_by_content ON versions (content_id);
        CREATE INDEX versions_by_change ON versions (change_id);
        CREATE INDEX versions_by_age ON versions (last_seen, id);
        CREATE INDEX changes_by_scope ON changes (scope);
    "];
}

/// Why a version was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    /// A file was opened in a project without Git.
    Opened,
    /// The file was different from Git when the project was opened.
    DifferentFromGit,
    /// The content before the first edit, or before a change from outside.
    BeforeChange,
    Saved,
    External,
    BeforeDelete,
    Deleted,
    Renamed,
    /// Edits that were not saved when something else replaced them.
    Unsaved,
    Reverted,
    /// A label of Feather before an action that can lose work.
    Action,
    /// A label of the user.
    Label,
}

impl Cause {
    const ALL: [Self; 12] = [
        Self::Opened,
        Self::DifferentFromGit,
        Self::BeforeChange,
        Self::Saved,
        Self::External,
        Self::BeforeDelete,
        Self::Deleted,
        Self::Renamed,
        Self::Unsaved,
        Self::Reverted,
        Self::Action,
        Self::Label,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::DifferentFromGit => "different_from_git",
            Self::BeforeChange => "before_change",
            Self::Saved => "saved",
            Self::External => "external",
            Self::BeforeDelete => "before_delete",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Unsaved => "unsaved",
            Self::Reverted => "reverted",
            Self::Action => "action",
            Self::Label => "label",
        }
    }

    fn from_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|cause| cause.name() == name)
            .unwrap_or(Self::External)
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Opened => "Opened",
            Self::DifferentFromGit => "Different from Git when the project was opened",
            Self::BeforeChange => "Before the change",
            Self::Saved => "Saved",
            Self::External => "Changed outside Feather",
            Self::BeforeDelete => "Before the deletion",
            Self::Deleted => "Deleted",
            Self::Renamed => "Renamed",
            Self::Unsaved => "Unsaved edits",
            Self::Reverted => "Reverted",
            Self::Action | Self::Label => "Label",
        }
    }

    /// The content was there before the moment at which it was kept.
    fn is_older_content(self) -> bool {
        matches!(
            self,
            Self::Opened
                | Self::DifferentFromGit
                | Self::BeforeChange
                | Self::BeforeDelete
                | Self::Action
        )
    }

    /// Says more about a change than `other`, which was reported for the same change.
    fn is_more_exact_than(self, other: Self) -> bool {
        match other {
            Self::External => matches!(self, Self::Saved | Self::Reverted),
            Self::Saved => self == Self::Reverted,
            _ => false,
        }
    }
}

/// How a path is found again: other separators or another case on Windows are the same file.
pub(crate) fn path_key(path: &Path) -> Option<String> {
    let path = SanitizedPath::new(path).as_path().to_str()?;
    let key = if cfg!(windows) {
        path.replace('\\', "/").to_lowercase()
    } else {
        path.to_string()
    };
    Some(key.trim_end_matches('/').to_string())
}

fn is_inside(key: &str, folder_key: &str) -> bool {
    key.strip_prefix(folder_key)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The first and the last key that a path inside the folder can have, the last one not included.
fn keys_inside(folder_key: &str) -> (String, String) {
    // '0' comes right after '/'.
    (format!("{folder_key}/"), format!("{folder_key}0"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Condition {
    /// Keep it unless it is the same as the last version.
    Changed,
    /// Keep it unless any version of the file has this content.
    Unknown,
}

pub(crate) struct NewVersion {
    pub path: PathBuf,
    /// `None` when the file is gone.
    pub content: Option<Vec<u8>>,
    pub condition: Condition,
    /// The file was not there before.
    pub is_new: bool,
}

/// The moment that versions belong to. It is written with the first version of it that is kept, and
/// can be used for further ones.
pub(crate) struct NewChange {
    pub time: i64,
    pub cause: Cause,
    pub label: Option<String>,
    pub id: Option<i64>,
}

impl NewChange {
    pub fn new(time: i64, cause: Cause) -> Self {
        Self {
            time,
            cause,
            label: None,
            id: None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NewLabel {
    pub time: i64,
    pub cause: Cause,
    pub text: String,
    /// The keys of the folders that the label is for.
    pub scopes: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Recorded {
    pub versions: usize,
    /// Which of the waiting labels were written, by their position.
    pub used_labels: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub days: u64,
    pub maximum_size: u64,
}

/// What the history of a file or a folder is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    pub keys: Vec<String>,
    pub is_file: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    pub id: i64,
    pub time: i64,
    pub cause: Cause,
    pub label: Option<String>,
    /// How many files have a version of this moment.
    pub files: usize,
    /// The file is gone, in the history of a single file.
    pub is_deleted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version {
    revision: i64,
    content: Option<i64>,
    is_new: bool,
    cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileState {
    Content(i64),
    /// The file was not there.
    Missing,
    /// Nothing was kept that says what the file was.
    Unknown,
}

#[derive(Clone, Debug)]
pub(crate) struct FileHistory {
    pub path: PathBuf,
    versions: Vec<Version>,
}

impl FileHistory {
    pub fn state_at(&self, revision: i64) -> FileState {
        let state = |content: Option<i64>| content.map_or(FileState::Missing, FileState::Content);
        if let Some(version) = self
            .versions
            .iter()
            .rev()
            .find(|version| version.revision <= revision)
        {
            return state(version.content);
        }
        match self.versions.first() {
            Some(version) if version.cause.is_older_content() => state(version.content),
            Some(version) if version.is_new => FileState::Missing,
            _ => FileState::Unknown,
        }
    }

    pub fn latest(&self) -> FileState {
        self.versions.last().map_or(FileState::Unknown, |version| {
            version
                .content
                .map_or(FileState::Missing, FileState::Content)
        })
    }

    /// The moments and contents, the newest first.
    pub fn contents(&self) -> impl Iterator<Item = (i64, Option<i64>)> + '_ {
        self.versions
            .iter()
            .rev()
            .map(|version| (version.revision, version.content))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    /// The newest first.
    pub revisions: Vec<Revision>,
    pub files: Vec<FileHistory>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeletedFile {
    pub path: PathBuf,
    pub time: i64,
    pub content: i64,
    pub size: u64,
}

enum State {
    Closed,
    Open(Connection),
    /// Why nothing can be kept or read until Feather starts again.
    Unusable(String),
}

pub(crate) struct HistoryStore {
    /// `None` keeps everything in memory.
    path: Option<PathBuf>,
    state: Mutex<State>,
    /// Sentences for the user.
    notices: UnboundedSender<String>,
}

impl HistoryStore {
    pub fn new(path: Option<PathBuf>, notices: UnboundedSender<String>) -> Self {
        Self {
            path,
            state: Mutex::new(State::Closed),
            notices,
        }
    }

    fn with<T>(&self, mut operation: impl FnMut(&Connection) -> Result<T>) -> Result<T> {
        let mut state = self.state.lock();
        let mut was_replaced = false;
        loop {
            let result = match &*state {
                State::Unusable(reason) => anyhow::bail!("{reason}"),
                State::Closed => match open(self.path.as_deref()) {
                    Ok(connection) => {
                        *state = State::Open(connection);
                        continue;
                    }
                    Err(error) => Err(error),
                },
                State::Open(connection) => operation(connection),
            };
            let error = match result {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            if error.is::<UnknownMigrationsError>() {
                *state = State::Unusable(
                    "It was written by a newer version of Feather, which this version cannot read."
                        .to_string(),
                );
                continue;
            }
            if !is_damaged(&error) || was_replaced {
                return Err(error);
            }
            was_replaced = true;
            // The file cannot be moved on Windows while the connection is open.
            *state = State::Closed;
            log::error!("the local history is damaged: {error:#}");
            if let Some(path) = &self.path {
                match put_aside(path) {
                    Ok(damaged_path) => {
                        let notice = format!(
                            "The local history was damaged. It was put aside as {}, and a new one \
                            was started.",
                            damaged_path.display()
                        );
                        self.notices.unbounded_send(notice).log_err();
                    }
                    Err(error) => {
                        *state = State::Unusable(format!(
                            "The file is damaged and cannot be put aside: {error:#}. Nothing is \
                            kept until Feather starts again."
                        ));
                    }
                }
            }
        }
    }

    /// Writes the versions that are needed, and before the first of them the labels that wait for a
    /// change in their folders. All of it is written, or nothing.
    pub fn record(
        &self,
        change: &mut NewChange,
        versions: &[NewVersion],
        waiting_labels: &[&NewLabel],
    ) -> Result<Recorded> {
        let first_id = change.id;
        self.with(|connection| {
            change.id = first_id;
            let result = in_transaction(connection, || {
                let mut recorded = Recorded::default();
                for version in versions {
                    if record_version(connection, change, version, waiting_labels, &mut recorded)? {
                        recorded.versions += 1;
                    }
                }
                Ok(recorded)
            });
            if result.is_err() {
                change.id = first_id;
            }
            result
        })
    }

    /// Returns the moment of the label, for versions that belong to it.
    pub fn put_label(&self, label: &NewLabel) -> Result<NewChange> {
        let id =
            self.with(|connection| in_transaction(connection, || insert_label(connection, label)))?;
        Ok(NewChange {
            time: label.time,
            cause: label.cause,
            label: Some(label.text.clone()),
            id,
        })
    }

    /// Moves the history of a file, or of all files in a folder, to the new path.
    pub fn rename(&self, old_path: &Path, new_path: &Path, time: i64) -> Result<bool> {
        let (Some(old_key), Some(new_key)) = (path_key(old_path), path_key(new_path)) else {
            return Ok(false);
        };
        if old_key == new_key {
            return Ok(false);
        }
        let old_name = old_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.with(|connection| {
            in_transaction(connection, || {
                let mut change = NewChange {
                    label: Some(format!("Renamed from {old_name}")),
                    ..NewChange::new(time, Cause::Renamed)
                };
                let files = files_in(connection, &old_key, true)?;
                let is_moved = !files.is_empty();
                for (file, path, key) in files {
                    let rest = key.get(old_key.len()..).unwrap_or_default();
                    let new_key = format!("{new_key}{rest}");
                    let relative = Path::new(&path)
                        .components()
                        .skip(old_path.components().count())
                        .collect::<PathBuf>();
                    let new_path = if relative.as_os_str().is_empty() {
                        new_path.to_path_buf()
                    } else {
                        new_path.join(relative)
                    };
                    move_file(connection, file, &new_path, &new_key, &mut change)?;
                }
                Ok(is_moved)
            })
        })
    }

    pub fn history(&self, scope: &Scope) -> Result<History> {
        self.with(|connection| {
            let mut files: Vec<FileHistory> = Vec::new();
            let mut revisions: HashMap<i64, Revision> = HashMap::default();
            for key in &scope.keys {
                for (file, path, _) in files_in(connection, key, !scope.is_file)? {
                    let rows = connection
                        .select_bound::<i64, (i64, Option<i64>, bool, i64, String, Option<String>)>(
                            "SELECT versions.change_id, versions.content_id, versions.is_new,
                                changes.time, changes.cause, changes.label
                            FROM versions JOIN changes ON changes.id = versions.change_id
                            WHERE versions.file_id = ? ORDER BY versions.id",
                        )?(file)?;
                    let mut versions = Vec::with_capacity(rows.len());
                    for (revision, content, is_new, time, cause, label) in rows {
                        let cause = Cause::from_name(&cause);
                        let shown = revisions.entry(revision).or_insert(Revision {
                            id: revision,
                            time,
                            cause,
                            label,
                            files: 0,
                            is_deleted: false,
                        });
                        shown.files += 1;
                        shown.is_deleted = scope.is_file && content.is_none();
                        versions.push(Version {
                            revision,
                            content,
                            is_new,
                            cause,
                        });
                    }
                    if !versions.is_empty() {
                        files.push(FileHistory {
                            path: PathBuf::from(path),
                            versions,
                        });
                    }
                }
            }

            let labels = connection.select::<(i64, i64, String, Option<String>, String)>(
                "SELECT id, time, cause, label, scope FROM changes WHERE scope IS NOT NULL",
            )?()?;
            let mut shown_labels: Vec<(i64, Option<String>)> = Vec::new();
            for (id, time, cause, label, label_scope) in labels {
                let is_shown = scope
                    .keys
                    .iter()
                    .any(|key| is_inside(key, &label_scope) || is_inside(&label_scope, key));
                if !is_shown {
                    continue;
                }
                // A project with several folders has one row for each of them.
                let moment = (time, label.clone());
                if shown_labels.contains(&moment) && !revisions.contains_key(&id) {
                    continue;
                }
                shown_labels.push(moment);
                revisions.entry(id).or_insert(Revision {
                    id,
                    time,
                    cause: Cause::from_name(&cause),
                    label,
                    files: 0,
                    is_deleted: false,
                });
            }

            let mut revisions = revisions.into_values().collect::<Vec<_>>();
            revisions.sort_unstable_by_key(|revision| std::cmp::Reverse(revision.id));
            files.sort_by(|left, right| left.path.cmp(&right.path));
            Ok(History { revisions, files })
        })
    }

    pub fn content(&self, content: i64) -> Result<Vec<u8>> {
        let data = self.with(|connection| {
            connection.select_row_bound::<i64, Vec<u8>>("SELECT data FROM contents WHERE id = ?")?(
                content,
            )
        })?;
        let data = data.context("This version is no longer in the local history.")?;
        zstd::decode_all(data.as_slice()).context("This version cannot be read.")
    }

    /// The files whose last version says that they are gone, the last deleted one first.
    pub fn deleted_files(&self, scope: &Scope) -> Result<Vec<DeletedFile>> {
        let history = self.history(scope)?;
        let times = history
            .revisions
            .iter()
            .map(|revision| (revision.id, revision.time))
            .collect::<HashMap<_, _>>();
        let mut deleted = Vec::new();
        for file in history.files {
            if file.latest() != FileState::Missing {
                continue;
            }
            let time = file
                .contents()
                .next()
                .and_then(|(revision, _)| times.get(&revision).copied())
                .unwrap_or_default();
            let Some(content) = file.contents().find_map(|(_, content)| content) else {
                continue;
            };
            let size = self.with(|connection| {
                connection.select_row_bound::<i64, i64>("SELECT size FROM contents WHERE id = ?")?(
                    content,
                )
            })?;
            deleted.push(DeletedFile {
                path: file.path,
                time,
                content,
                size: size.and_then(|size| u64::try_from(size).ok()).unwrap_or(0),
            });
        }
        deleted.sort_by(|left, right| {
            right
                .time
                .cmp(&left.time)
                .then_with(|| left.path.cmp(&right.path))
        });
        Ok(deleted)
    }

    /// Deletes what is too old, and then the oldest versions until the rest is small enough.
    pub fn clean_up(&self, limits: Limits, now: i64) -> Result<()> {
        let days = i64::try_from(limits.days).unwrap_or(i64::MAX);
        let oldest = now.saturating_sub(days.saturating_mul(MILLISECONDS_IN_A_DAY));
        self.with(|connection| {
            in_transaction(connection, || {
                connection.exec_bound::<i64>("DELETE FROM versions WHERE last_seen < ?")?(oldest)?;
                connection.exec_bound::<i64>(
                    "DELETE FROM changes WHERE scope IS NOT NULL AND time < ?",
                )?(oldest)?;
                delete_unused_rows(connection)
            })?;
            if used_bytes(connection)? > limits.maximum_size {
                // Less than the limit, so that not every further version starts this again.
                let target = limits.maximum_size - limits.maximum_size / 10;
                loop {
                    let count = connection.select_row::<i64>("SELECT count(*) FROM versions")?()?
                        .unwrap_or(0);
                    if count == 0 || used_bytes(connection)? <= target {
                        break;
                    }
                    in_transaction(connection, || {
                        connection.exec_bound::<i64>(
                            "DELETE FROM versions WHERE id IN (
                                SELECT id FROM versions ORDER BY last_seen, id LIMIT ?
                            )",
                        )?((count / 20).max(1))?;
                        delete_unused_rows(connection)
                    })?;
                }
            }
            // Gives the free pages back to the disk.
            connection.exec("PRAGMA incremental_vacuum")?()
        })
    }

    pub fn used_bytes(&self) -> Result<u64> {
        self.with(used_bytes)
    }

    /// Deletes the history of the folders, or all of it.
    pub fn delete(&self, folders: Option<&[String]>) -> Result<()> {
        self.with(|connection| {
            in_transaction(connection, || {
                match folders {
                    None => {
                        for table in ["versions", "changes", "files", "contents"] {
                            connection.exec(&format!("DELETE FROM {table}"))?()?;
                        }
                    }
                    Some(folders) => {
                        for folder in folders {
                            for (file, _, _) in files_in(connection, folder, true)? {
                                connection
                                    .exec_bound::<i64>("DELETE FROM versions WHERE file_id = ?")?(
                                    file,
                                )?;
                            }
                            let (first, last) = keys_inside(folder);
                            connection.exec_bound::<(String, String, String)>(
                                "DELETE FROM changes
                                WHERE scope = ? OR (scope >= ? AND scope < ?)",
                            )?((folder.clone(), first, last))?;
                        }
                    }
                }
                delete_unused_rows(connection)
            })?;
            connection.exec("PRAGMA incremental_vacuum")?()?;
            // The deleted content would otherwise stay in the write-ahead log.
            connection.exec("PRAGMA wal_checkpoint(TRUNCATE)")?()
        })?;
        if folders.is_none()
            && let Some(path) = &self.path
        {
            remove_files(&path.with_file_name(DAMAGED_FILE_NAME))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn count(&self, table: &str) -> usize {
        self.with(|connection| {
            connection.select_row::<i64>(&format!("SELECT count(*) FROM {table}"))?()
        })
        .unwrap()
        .unwrap() as usize
    }
}

fn open(path: Option<&Path>) -> Result<Connection> {
    let connection = match path {
        None => Connection::open_memory(None),
        Some(path) => {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)
                    .with_context(|| format!("The folder {} is missing", folder.display()))?;
            }
            let name = path.to_str().context("The path is not valid Unicode")?;
            let connection = Connection::open_file(name);
            // `open_file` hands out a database in memory when the file cannot be opened.
            ensure!(
                connection.persistent(),
                "The local history {name} cannot be opened"
            );
            connection
        }
    };
    // The first one only works before the file has any page, so before the second one.
    for pragma in [
        "PRAGMA auto_vacuum = INCREMENTAL",
        "PRAGMA journal_mode = WAL",
        "PRAGMA synchronous = NORMAL",
        "PRAGMA journal_size_limit = 4194304",
    ] {
        connection.exec(pragma)?()?;
    }
    LocalHistoryDomain::migrate(&connection)?;
    Ok(connection)
}

/// SQLite's own words for the result codes SQLITE_CORRUPT and SQLITE_NOTADB.
fn is_damaged(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    message.contains("database disk image is malformed")
        || message.contains("file is not a database")
        || message.contains("malformed database schema")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn remove_files(path: &Path) -> Result<()> {
    for suffix in COMPANION_SUFFIXES {
        let path = with_suffix(path, suffix);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("{} is in use", path.display()));
            }
        }
    }
    Ok(())
}

/// Keeps one damaged file, the last one.
fn put_aside(path: &Path) -> Result<PathBuf> {
    let damaged_path = path.with_file_name(DAMAGED_FILE_NAME);
    remove_files(&damaged_path)?;
    for suffix in COMPANION_SUFFIXES {
        let source = with_suffix(path, suffix);
        match std::fs::rename(&source, with_suffix(&damaged_path, suffix)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("{} is in use", source.display()));
            }
        }
    }
    Ok(damaged_path)
}

/// Takes the write lock at once: another Feather process may write too, and SQLite cannot wait for
/// it when a transaction that has only read so far starts to write.
fn in_transaction<T>(connection: &Connection, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    connection.exec("BEGIN IMMEDIATE")?()?;
    let result = operation().and_then(|value| {
        connection.exec("COMMIT")?()?;
        Ok(value)
    });
    if result.is_err() {
        connection
            .exec("ROLLBACK")
            .and_then(|mut rollback| rollback())
            .log_err();
    }
    result
}

fn used_bytes(connection: &Connection) -> Result<u64> {
    let number = |pragma: &str| -> Result<i64> {
        connection.select_row::<i64>(pragma)?()?.context("no value")
    };
    let pages = number("PRAGMA page_count")? - number("PRAGMA freelist_count")?;
    Ok(u64::try_from(pages * number("PRAGMA page_size")?).unwrap_or(0))
}

/// Contents are shared, so they go when no version needs them any more.
fn delete_unused_rows(connection: &Connection) -> Result<()> {
    for query in [
        "DELETE FROM contents WHERE NOT EXISTS (
            SELECT 1 FROM versions WHERE versions.content_id = contents.id
        )",
        "DELETE FROM files WHERE NOT EXISTS (
            SELECT 1 FROM versions WHERE versions.file_id = files.id
        )",
        "DELETE FROM changes WHERE scope IS NULL AND NOT EXISTS (
            SELECT 1 FROM versions WHERE versions.change_id = changes.id
        )",
    ] {
        connection.exec(query)?()?;
    }
    Ok(())
}

/// The id, the path and the key of the file, or of all files in the folder.
fn files_in(
    connection: &Connection,
    key: &str,
    with_children: bool,
) -> Result<Vec<(i64, String, String)>> {
    let mut files = connection.select_bound::<&str, (i64, String, String)>(
        "SELECT id, path, path_key FROM files WHERE path_key = ?",
    )?(key)?;
    if with_children {
        files.extend(connection
            .select_bound::<(String, String), (i64, String, String)>(
                "SELECT id, path, path_key FROM files WHERE path_key >= ? AND path_key < ?",
            )?(keys_inside(key))?);
    }
    Ok(files)
}

fn insert_label(connection: &Connection, label: &NewLabel) -> Result<Option<i64>> {
    let mut first_id = None;
    for scope in &label.scopes {
        let id = connection.select_row_bound::<(i64, &str, &str, &str), i64>(
            "INSERT INTO changes (time, cause, label, scope) VALUES (?, ?, ?, ?) RETURNING id",
        )?((
            label.time,
            label.cause.name(),
            label.text.as_str(),
            scope.as_str(),
        ))?;
        first_id = first_id.or(id);
    }
    Ok(first_id)
}

fn insert_version(
    connection: &Connection,
    change: &mut NewChange,
    file: i64,
    content: Option<i64>,
    is_new: bool,
) -> Result<()> {
    let change_id = match change.id {
        Some(id) => id,
        None => connection.select_row_bound::<(i64, &str, Option<&str>), i64>(
            "INSERT INTO changes (time, cause, label) VALUES (?, ?, ?) RETURNING id",
        )?((change.time, change.cause.name(), change.label.as_deref()))?
        .context("the change was not written")?,
    };
    change.id = Some(change_id);
    connection.exec_bound::<(i64, i64, Option<i64>, bool, i64)>(
        "INSERT INTO versions (change_id, file_id, content_id, is_new, last_seen)
        VALUES (?, ?, ?, ?, ?)",
    )?((change_id, file, content, is_new, change.time))
}

/// The id of the version, its content, its cause, and when it was kept and last seen.
type LastVersion = (i64, Option<i64>, String, i64, i64);

fn last_version(connection: &Connection, file: i64) -> Result<Option<LastVersion>> {
    connection.select_row_bound::<i64, LastVersion>(
        "SELECT versions.id, versions.content_id, changes.cause, changes.time, versions.last_seen
        FROM versions JOIN changes ON changes.id = versions.change_id
        WHERE versions.file_id = ? ORDER BY versions.id DESC LIMIT 1",
    )?(file)
}

fn record_version(
    connection: &Connection,
    change: &mut NewChange,
    version: &NewVersion,
    waiting_labels: &[&NewLabel],
    recorded: &mut Recorded,
) -> Result<bool> {
    let Some((key, path)) = path_key(&version.path).zip(version.path.to_str()) else {
        return Ok(false);
    };
    let file =
        connection.select_row_bound::<&str, i64>("SELECT id FROM files WHERE path_key = ?")?(&key)?;
    let last = match file {
        Some(file) => last_version(connection, file)?,
        None => None,
    };

    let hash = version
        .content
        .as_ref()
        .map(|content| Sha256::digest(content));
    let known_content = match &hash {
        Some(hash) => connection
            .select_row_bound::<&[u8], i64>("SELECT id FROM contents WHERE hash = ?")?(
            hash.as_slice(),
        )?,
        None => None,
    };

    match (&version.content, &last) {
        // A deletion of something that has no version tells the user nothing.
        (None, None | Some((_, None, ..))) => return Ok(false),
        (None, Some(_)) => {}
        (Some(_), Some((last_id, last_content, last_cause, last_time, last_seen)))
            if known_content.is_some() && *last_content == known_content =>
        {
            let last_cause = Cause::from_name(last_cause);
            if change.cause.is_more_exact_than(last_cause)
                && change.time.saturating_sub(*last_time) < SAME_CHANGE_MILLISECONDS
            {
                let id = connection.select_row_bound::<(i64, &str, Option<&str>), i64>(
                    "INSERT INTO changes (time, cause, label) VALUES (?, ?, ?) RETURNING id",
                )?((
                    change.time,
                    change.cause.name(),
                    change.label.as_deref(),
                ))?
                .context("the change was not written")?;
                connection
                    .exec_bound::<(i64, i64)>("UPDATE versions SET change_id = ? WHERE id = ?")?(
                    (id, *last_id),
                )?;
                connection.exec(
                    "DELETE FROM changes WHERE scope IS NULL AND NOT EXISTS (
                        SELECT 1 FROM versions WHERE versions.change_id = changes.id
                    )",
                )?()?;
            }
            // The version is still what the file is, so its age counts from now. A day is exact
            // enough and saves most of the writes.
            if change.time.saturating_sub(*last_seen) >= MILLISECONDS_IN_A_DAY {
                connection
                    .exec_bound::<(i64, i64)>("UPDATE versions SET last_seen = ? WHERE id = ?")?(
                    (change.time, *last_id),
                )?;
            }
            return Ok(false);
        }
        (Some(_), _) => {
            if version.condition == Condition::Unknown
                && let Some((file, content)) = file.zip(known_content)
                && connection.select_row_bound::<(i64, i64), i64>(
                    "SELECT 1 FROM versions WHERE file_id = ? AND content_id = ? LIMIT 1",
                )?((file, content))?
                .is_some()
            {
                return Ok(false);
            }
        }
    }

    // A label has to come before the version, also in the order of the ids.
    if change.id.is_none() {
        for (position, label) in waiting_labels.iter().enumerate() {
            if !recorded.used_labels.contains(&position)
                && label.scopes.iter().any(|scope| is_inside(&key, scope))
            {
                insert_label(connection, label)?;
                recorded.used_labels.push(position);
            }
        }
    }

    let file = match file {
        Some(file) => file,
        None => connection.select_row_bound::<(&str, &str), i64>(
            "INSERT INTO files (path, path_key) VALUES (?, ?) RETURNING id",
        )?((path, key.as_str()))?
        .context("the file was not written")?,
    };
    let content = match (&version.content, &hash, known_content) {
        (Some(content), Some(hash), None) => {
            let data = zstd::encode_all(content.as_slice(), COMPRESSION_LEVEL)?;
            let size = i64::try_from(content.len())?;
            connection.select_row_bound::<(&[u8], i64, &[u8]), i64>(
                "INSERT INTO contents (hash, size, data) VALUES (?, ?, ?) RETURNING id",
            )?((hash.as_slice(), size, data.as_slice()))?
        }
        (_, _, known_content) => known_content,
    };
    insert_version(connection, change, file, content, version.is_new)?;
    Ok(true)
}

fn move_file(
    connection: &Connection,
    file: i64,
    new_path: &Path,
    new_key: &str,
    change: &mut NewChange,
) -> Result<()> {
    // The watcher may have reported the old path as deleted before the rename was known.
    if let Some((version, None, ..)) = last_version(connection, file)? {
        connection.exec_bound::<i64>("DELETE FROM versions WHERE id = ?")?(version)?;
    }
    let new_path = new_path.to_str().context("The path is not valid Unicode")?;
    let other_file = connection
        .select_row_bound::<&str, i64>("SELECT id FROM files WHERE path_key = ?")?(
        new_key
    )?;
    let file =
        match other_file {
            // The path had a file before, or the watcher has reported the new one already.
            Some(other_file) => {
                connection.exec_bound::<(i64, i64)>(
                    "UPDATE versions SET file_id = ? WHERE file_id = ?",
                )?((other_file, file))?;
                connection.exec_bound::<i64>("DELETE FROM files WHERE id = ?")?(file)?;
                other_file
            }
            None => {
                connection.exec_bound::<(&str, &str, i64)>(
                    "UPDATE files SET path = ?, path_key = ? WHERE id = ?",
                )?((new_path, new_key, file))?;
                file
            }
        };
    if let Some((_, Some(content), ..)) = last_version(connection, file)? {
        insert_version(connection, change, file, Some(content), false)?;
    }
    Ok(())
}
