//! The files that a tool works with: their text as it is on the disk, the places in it, and the
//! language servers behind them.

use crate::{
    checks::SILENT_COMPANIONS,
    hosted_projects::{self, InUse},
    kept_files::{self, UsedFile},
    routing::Place,
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashSet;
use gpui::{App, AsyncApp, Entity};
use language::{Buffer, BufferSnapshot, LanguageServerId, LocalFile as _, Point};
use project::{
    File, LanguageServerProgress, LspStore, ProgressToken, Project,
    lsp_store::{FileServerState, OpenLspBufferHandle},
};
use std::time::{Duration, Instant};

/// How often a waiting tool looks at the servers.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// A server that has just started, or has just heard of a change, begins to work a moment later.
const QUIET_TIME: Duration = Duration::from_millis(500);
/// How long a tool other than the check waits for a server that starts or indexes.
pub(crate) const SERVER_WAIT: Duration = Duration::from_secs(120);
/// The language of a file is known at once, but its grammar has to be loaded.
const LANGUAGE_WAIT: Duration = Duration::from_secs(10);
/// How often the text is read again when the file changes at the same time.
const READ_ATTEMPTS: usize = 5;

/// A file whose servers have it open as long as this lives, and for a while after it.
pub(crate) struct OpenFile {
    pub place: Place,
    pub buffer: Entity<Buffer>,
    _servers: Option<InUse>,
    handle: OpenLspBufferHandle,
    cx: AsyncApp,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        let file = UsedFile {
            project: self.place.project.downgrade(),
            session_project: self.place.session_project,
            worktree_id: self.place.path.worktree_id,
            buffer: self.buffer.clone(),
            _handle: self.handle.clone(),
        };
        // The app can be borrowed where this is dropped.
        self.cx
            .spawn(async move |cx| cx.update(|cx| kept_files::keep(file, cx)))
            .detach();
    }
}

impl OpenFile {
    pub async fn open(place: Place, cx: &mut AsyncApp) -> Result<Self> {
        let servers = cx.update(|cx| hosted_projects::use_language_servers(&place.project, cx))?;
        let buffer = open_text(&place, cx).await?;
        Ok(Self::register(place, buffer, servers, cx))
    }

    pub fn register(
        place: Place,
        buffer: Entity<Buffer>,
        servers: Option<InUse>,
        cx: &mut AsyncApp,
    ) -> Self {
        let handle = place.project.update(cx, |project, cx| {
            let handle = project.register_buffer_with_language_servers(&buffer, cx);
            project.lsp_store().update(cx, |lsp_store, cx| {
                lsp_store.start_ended_servers_again(&buffer, cx)
            });
            handle
        });
        Self {
            place,
            buffer,
            _servers: servers,
            handle,
            cx: cx.clone(),
        }
    }

    pub fn lsp_store(&self, cx: &AsyncApp) -> Entity<LspStore> {
        self.place
            .project
            .read_with(cx, |project, _| project.lsp_store())
    }

    pub fn snapshot(&self, cx: &AsyncApp) -> BufferSnapshot {
        self.buffer.read_with(cx, |buffer, _| buffer.snapshot())
    }

    pub fn is_unsaved(&self, cx: &AsyncApp) -> bool {
        self.buffer.read_with(cx, |buffer, _| is_unsaved(buffer))
    }
}

/// The text of the file as it is on the disk, or as the user has it in the editor when there are
/// unsaved edits.
pub(crate) async fn open_text(place: &Place, cx: &mut AsyncApp) -> Result<Entity<Buffer>> {
    let fs = place
        .project
        .read_with(cx, |project, _| project.fs().clone());
    ensure!(
        !fs.is_dir(&place.abs_path).await,
        "{} is a folder, not a file.",
        place.abs_path.display()
    );
    let buffer = place
        .project
        .update(cx, |project, cx| {
            project.open_buffer(place.path.clone(), cx)
        })
        .await?;
    bring_up_to_date(&place.project, &buffer, cx).await?;
    Ok(buffer)
}

/// The user has edits that are not on the disk. The tools must neither save nor drop them.
pub(crate) fn is_unsaved(buffer: &Buffer) -> bool {
    buffer.is_dirty() || buffer.has_conflict()
}

/// Reads a changed file again. An open file is watched, but the news of an edit that an agent has
/// just made come too late for its next call.
pub(crate) async fn bring_up_to_date(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let mut last_error = None;
    for _ in 0..READ_ATTEMPTS {
        let state = buffer.read_with(cx, |buffer, cx| {
            if is_unsaved(buffer) {
                return None;
            }
            let file = File::from_dyn(buffer.file())?;
            Some((
                file.abs_path(cx),
                buffer.saved_mtime(),
                file.worktree.clone(),
                file.path.clone(),
            ))
        });
        let Some((abs_path, saved_mtime, worktree, path)) = state else {
            return Ok(());
        };
        let metadata = fs
            .metadata(&abs_path)
            .await?
            .with_context(|| format!("{} does not exist any more.", abs_path.display()))?;
        if saved_mtime == Some(metadata.mtime) {
            return Ok(());
        }
        // The buffer takes the time of the file from here. With the old one it would be read again
        // when the news come.
        let refresh = worktree.update(cx, |worktree, cx| {
            Some(worktree.as_local()?.refresh_entry(path, None, cx))
        });
        if let Some(refresh) = refresh
            && let Err(error) = refresh.await
        {
            log::warn!("could not look at a changed file again: {error:#}");
        }
        if buffer.read_with(cx, |buffer, _| is_unsaved(buffer)) {
            return Ok(());
        }
        // The news of the change can stop this read with one of their own.
        last_error = project
            .update(cx, |project, cx| {
                project.reload_buffers(HashSet::from_iter([buffer.clone()]), true, cx)
            })
            .await
            .err();
    }
    match last_error {
        Some(error) => Err(error).context("The file could not be read again"),
        // The text is that of a moment ago, and nobody can do better while the file changes.
        None => Ok(()),
    }
}

/// What a server is busy with, apart from the check of saved files.
pub(crate) fn pending_work(lsp_store: &LspStore, server_id: LanguageServerId) -> Option<String> {
    let status = lsp_store.language_server_statuses.get(&server_id)?;
    status
        .pending_work
        .iter()
        .find(|(token, progress)| {
            !progress.is_disk_based_diagnostics_progress && !is_request_of_the_editor(token)
        })
        .map(|(token, progress)| describe_work(token, progress))
}

/// The editor shows some of its own requests as work of the server.
pub(crate) fn is_request_of_the_editor(token: &ProgressToken) -> bool {
    matches!(token, ProgressToken::String(token) if token.starts_with("zed-request-"))
}

fn describe_work(token: &ProgressToken, progress: &LanguageServerProgress) -> String {
    let mut description = progress
        .title
        .clone()
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| token.to_string());
    if let Some(message) = progress.message.as_ref().filter(|text| !text.is_empty()) {
        description.push_str(&format!(" {message}"));
    }
    if let Some(percentage) = progress.percentage {
        description.push_str(&format!(" ({percentage}%)"));
    }
    description
}

/// Whether the language of the file is known and its grammar still loads. There are no servers
/// for the file before that.
pub(crate) fn is_language_loading(
    lsp_store: &LspStore,
    buffer: &Buffer,
    waited: Duration,
    cx: &App,
) -> bool {
    if waited > LANGUAGE_WAIT || buffer.language().is_some() {
        return false;
    }
    let Some(file) = buffer.file() else {
        return false;
    };
    lsp_store
        .languages
        .language_for_file(file, Some(buffer.as_rope()), cx)
        .is_some()
}

pub(crate) enum Servers {
    /// They run, can do what the tool needs, and have loaded the project.
    Ready(Vec<LanguageServerId>),
    /// The time ran out before that. Holds the reason.
    NotReady(String),
}

/// Waits for the servers of a file that can do what a tool needs. Fails when there will be none.
/// `task` completes “cannot”.
pub(crate) async fn servers_that_can(
    file: &OpenFile,
    task: &str,
    can: impl Fn(&lsp::ServerCapabilities) -> bool,
    cx: &mut AsyncApp,
) -> Result<Servers> {
    let lsp_store = file.lsp_store(cx);
    let start = cx.background_executor().now();
    let mut quiet_since: Option<(Vec<LanguageServerId>, Instant)> = None;
    loop {
        let now = cx.background_executor().now();
        let mut able = Vec::new();
        let mut unable = Vec::new();
        let mut waits_for = Vec::new();
        lsp_store.update(cx, |lsp_store, cx| {
            let servers = lsp_store.servers_of_file(&file.buffer, cx);
            if servers.is_empty()
                && is_language_loading(lsp_store, file.buffer.read(cx), now - start, cx)
            {
                waits_for.push("Feather still loads the language of the file".to_string());
            }
            for server in servers {
                let name = server.name;
                match server.state {
                    FileServerState::Stopped => unable.push(format!("{name} was stopped")),
                    FileServerState::Failed(error) => {
                        unable.push(format!("{name} failed: {error}"))
                    }
                    FileServerState::Ended { was_started_again } => unable.push(format!(
                        "{name} {}",
                        how_it_ended(was_started_again, &file.place)
                    )),
                    FileServerState::Starting(activity) => {
                        waits_for.push(format!("{name} {activity}"))
                    }
                    FileServerState::Running(id) => {
                        if !lsp_store.lsp_server_capabilities.get(&id).is_some_and(&can) {
                            unable.push(format!("{name} cannot {task}"));
                        } else if let Some(work) = pending_work(lsp_store, id) {
                            waits_for.push(format!("{name} is busy: {work}"));
                        } else {
                            able.push(id);
                        }
                    }
                }
            }
        });

        // Another server of the file that never gets ready must not hold this up.
        if able.is_empty() {
            quiet_since = None;
            if waits_for.is_empty() {
                if unable.is_empty() {
                    bail!(
                        "Feather has no language server for {}.",
                        file.place.abs_path.display()
                    );
                }
                bail!("{}.", unable.join("; "));
            }
        } else {
            match &quiet_since {
                Some((servers, since)) if *servers == able => {
                    if now - *since >= QUIET_TIME {
                        return Ok(Servers::Ready(able));
                    }
                }
                _ => quiet_since = Some((able, now)),
            }
        }
        if now - start >= SERVER_WAIT {
            if waits_for.is_empty() {
                waits_for.push("the language server is busy".to_string());
            }
            return Ok(Servers::NotReady(waits_for.join("; ")));
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
    }
}

/// Completes the name of a server whose process has ended, and says what helps.
pub(crate) fn how_it_ended(was_started_again: bool, place: &Place) -> &'static str {
    if !was_started_again {
        "has ended unexpectedly. The next call starts it again"
    } else if place.is_loaded_for_tools() {
        "has ended again after Feather had started it again. No window shows this worktree, so \
         there is no menu to start it. When no call has used the worktree for 10 minutes, the next \
         one loads it anew and starts the server"
    } else {
        "has ended again after Feather had started it again. The user can start it with “Restart \
         All Servers” in the menu of the language servers, in the status bar"
    }
}

/// The error of a request to a server that ends says only that the connection is gone. This adds
/// which server it is, and what the user can do.
pub(crate) fn name_ended_servers<T>(
    file: &OpenFile,
    result: Result<T>,
    cx: &mut AsyncApp,
) -> Result<T> {
    result.map_err(|error| match ended_servers(file, cx) {
        Some(ended) => anyhow!("{error:#}. {ended}"),
        None => error,
    })
}

pub(crate) fn ended_servers(file: &OpenFile, cx: &mut AsyncApp) -> Option<String> {
    let ended = file
        .lsp_store(cx)
        .update(cx, |lsp_store, cx| {
            lsp_store.servers_of_file(&file.buffer, cx)
        })
        .into_iter()
        .filter_map(|server| match server.state {
            FileServerState::Ended { was_started_again } => Some(format!(
                "{} {}.",
                server.name,
                how_it_ended(was_started_again, &file.place)
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    (!ended.is_empty()).then(|| ended.join(" "))
}

/// Waits until no server of the file starts or loads something. Fails with what it waited for.
pub(crate) async fn wait_for_all_servers(
    file: &OpenFile,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let lsp_store = file.lsp_store(cx);
    let start = cx.background_executor().now();
    let mut quiet_since = None;
    loop {
        let now = cx.background_executor().now();
        let reason = lsp_store.update(cx, |lsp_store, cx| {
            if is_language_loading(lsp_store, file.buffer.read(cx), now - start, cx) {
                return Some("Feather still loads the language of the file".to_string());
            }
            lsp_store
                .servers_of_file(&file.buffer, cx)
                .into_iter()
                // These neither format nor hold anything up.
                .filter(|server| !SILENT_COMPANIONS.contains(&server.name.0.as_ref()))
                .find_map(|server| match server.state {
                    FileServerState::Starting(activity) => {
                        Some(format!("{} {activity}", server.name))
                    }
                    FileServerState::Running(id) => pending_work(lsp_store, id)
                        .map(|work| format!("{} is busy: {work}", server.name)),
                    FileServerState::Stopped
                    | FileServerState::Failed(_)
                    | FileServerState::Ended { .. } => None,
                })
        });
        match reason {
            None => {
                if now - *quiet_since.get_or_insert(now) >= QUIET_TIME {
                    return Ok(());
                }
            }
            Some(reason) => {
                quiet_since = None;
                if now >= deadline {
                    return Err(reason);
                }
            }
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
    }
}

/// Finds the symbol that an agent names by its line, which it reads more reliably than a column.
pub(crate) fn find_symbol(
    snapshot: &BufferSnapshot,
    line: u32,
    symbol: &str,
    column: Option<u32>,
) -> Result<Point> {
    ensure!(
        !symbol.is_empty() && !symbol.contains(['\n', '\r']),
        "`symbol` must be the name as it stands in the line."
    );
    let last_line = snapshot.max_point().row + 1;
    ensure!(
        (1..=last_line).contains(&line),
        "There is no line {line}. The file has {last_line} lines, and the first one is 1."
    );
    let row = line - 1;
    let text = line_text(snapshot, row);
    let matches = whole_words(&text, symbol);
    let columns = matches
        .iter()
        .map(|&offset| (offset, column_of(&text, offset)))
        .collect::<Vec<_>>();
    let found = match (columns.as_slice(), column) {
        // Without the text of the line, or an agent could read any file with wrong names.
        ([], _) => bail!("`{symbol}` is not in line {line}. Read the file again."),
        ([(offset, _)], None) => *offset,
        (_, None) => bail!(
            "`{symbol}` is {} times in line {line}. Say which one with `column`: {}.",
            columns.len(),
            join_columns(&columns)
        ),
        (_, Some(column)) => {
            let length = symbol.chars().count() as u32;
            columns
                .iter()
                .find(|(_, start)| (*start..=*start + length).contains(&column))
                .map(|(offset, _)| *offset)
                .with_context(|| {
                    format!(
                        "`{symbol}` is not at column {column} of line {line}. It is at: {}.",
                        join_columns(&columns)
                    )
                })?
        }
    };
    Ok(Point::new(row, found as u32))
}

fn join_columns(columns: &[(usize, u32)]) -> String {
    columns
        .iter()
        .map(|(_, column)| column.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The places of a word in a line, but not those inside longer names.
fn whole_words(text: &str, word: &str) -> Vec<usize> {
    let is_part_of_name = |character: char| character.is_alphanumeric() || character == '_';
    let starts_as_name = word.chars().next().is_some_and(is_part_of_name);
    let ends_as_name = word.chars().next_back().is_some_and(is_part_of_name);
    text.match_indices(word)
        .filter(|(offset, _)| {
            let before = text[..*offset].chars().next_back();
            let after = text[*offset + word.len()..].chars().next();
            !(starts_as_name && before.is_some_and(is_part_of_name))
                && !(ends_as_name && after.is_some_and(is_part_of_name))
        })
        .map(|(offset, _)| offset)
        .collect()
}

pub(crate) fn line_text(snapshot: &BufferSnapshot, row: u32) -> String {
    let end = Point::new(row, snapshot.line_len(row));
    snapshot.text_for_range(Point::new(row, 0)..end).collect()
}

/// The line and the column for an agent. Both start at 1, and a column counts characters.
pub(crate) fn position(snapshot: &BufferSnapshot, point: Point) -> (u32, u32) {
    let text = line_text(snapshot, point.row);
    (point.row + 1, column_of(&text, point.column as usize))
}

fn column_of(text: &str, offset: usize) -> u32 {
    text.char_indices()
        .take_while(|(start, _)| *start < offset)
        .count() as u32
        + 1
}

/// Enough of a line to recognize it. A generated file can have a line of a million characters.
pub(crate) fn shorten(text: &str) -> String {
    const LONGEST_LINE: usize = 300;
    let text = text.trim();
    match text.char_indices().nth(LONGEST_LINE) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symbol_is_a_whole_word() {
        assert_eq!(
            whole_words("let count = counter + count;", "count"),
            [4, 22]
        );
        assert_eq!(whole_words("recount(count_all)", "count"), [] as [usize; 0]);
        assert_eq!(whole_words("a.b(c)", "b"), [2]);
        assert_eq!(whole_words("let größe = größer;", "größe"), [4]);
    }

    #[test]
    fn a_column_counts_characters() {
        assert_eq!(column_of("abc", 0), 1);
        assert_eq!(column_of("äöx", 4), 3);
    }

    #[test]
    fn a_long_line_is_cut() {
        assert_eq!(shorten("  short  "), "short");
        assert_eq!(shorten(&"ä".repeat(1000)).chars().count(), 301);
    }
}
