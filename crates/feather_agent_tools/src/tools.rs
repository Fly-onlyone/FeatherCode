//! The tools themselves. The comments on their inputs are what the model reads.

#[cfg(test)]
mod tests;

use crate::{
    ToolSession, changes,
    checks::{self, CheckOptions},
    lookups, routing,
};
use anyhow::{Result, anyhow, ensure};
use chrono::Local;
use context_server::{
    listener::{McpServer, McpServerTool, ToolResponse},
    types::{ToolAnnotations, ToolResponseContent},
};
use gpui::AsyncApp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

const MAX_FILES: usize = 50;
const MAX_WAIT_SECONDS: u64 = 900;
const MAX_KEEP_MINUTES: u32 = 24 * 60;
const MAX_REASON_CHARACTERS: usize = 200;

pub(crate) fn add_tools(server: &mut McpServer, session: &ToolSession) {
    server.add_tool(GetFileProblems(session.clone()));
    server.add_tool(ReformatFile(session.clone()));
    server.add_tool(RenameRefactoring(session.clone()));
    server.add_tool(SearchSymbol(session.clone()));
    server.add_tool(GetSymbolInfo(session.clone()));
    server.add_tool(GetRunConfigurations(session.clone()));
    server.add_tool(KeepSessionRunning(session.clone()));
    server.add_tool(ReleaseSession(session.clone()));
}

/// Finds the errors and warnings of files, as the language servers of the editor see them. Use it
/// on every file that you changed, before you report a task as done.
///
/// Each file has a `status`. `checked` means that every language server of the file has confirmed
/// this text, for Rust also with `cargo check`. Only then does an empty `problems` list mean that
/// the file is fine. `note` can name a server that only accompanies others and is not needed here,
/// as that of Tailwind in a project without it. It also says when that of Tailwind was silent in a
/// project that uses it, so that its problems can be missing. `incomplete`: something is missing, and `note` says
/// what: a server did not confirm in time or has ended, cargo stopped at errors in other files
/// (repair those first, then check again), or no module includes the file. `problems` holds what is
/// known. `not_ready`: the server starts, loads the project, failed or has ended; try again later.
/// `no_language_server`: nothing in the editor checks this language; use the tools of the project.
/// `failed`: see `note`, for example for a file that the user keeps private.
///
/// The next call starts a server again that has ended. When `note` says that it has ended again,
/// another call does not help; tell the user what `note` says.
///
/// Always read `note`, also of a file that is `checked`. Edits from outside the editor are seen.
/// Lines and columns start at 1.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct GetFileProblemsInput {
    /// Absolute paths of the files. Give all files of a task at once, because they share the wait.
    #[schemars(length(min = 1, max = 50))]
    pub files: Vec<String>,
    /// Leave out warnings and hints.
    #[serde(default)]
    pub errors_only: bool,
    /// How long to wait for the language servers. The first check after a start of the editor, or
    /// in a new worktree, can take minutes.
    #[serde(default = "default_wait_seconds")]
    #[schemars(range(max = 900))]
    pub wait_seconds: u64,
}

fn default_wait_seconds() -> u64 {
    120
}

/// Formats files as the editor does for its user, with the formatter and the settings of the
/// project, and saves them. Use it on files that you wrote, before you commit.
///
/// Each file has a `status`: `formatted`, `unchanged`, `no_formatter`, `unsaved_changes` (the user
/// has edits in the editor, so nothing was saved) or `failed` with the reason in `note`.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct ReformatFileInput {
    /// Absolute paths of the files.
    #[schemars(length(min = 1, max = 50))]
    pub files: Vec<String>,
}

/// Renames a symbol and all its uses in the project through the language server, and saves the
/// changed files. Use it instead of find and replace, which also hits other things with the same
/// name. It changes nothing when the rename would reach a file outside of the project.
///
/// The answer names each changed file, and says which ones are not saved because the user has edits
/// in them. Read the files again before you edit them. Comments, text and other languages can still
/// hold the old name.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RenameRefactoringInput {
    /// Absolute path of a file that holds the symbol: its definition or a use.
    pub file: String,
    /// The line of the symbol in this file. The first line is 1.
    #[schemars(range(min = 1))]
    pub line: u32,
    /// The present name, exactly as it stands in that line.
    pub symbol: String,
    pub new_name: String,
    /// Only needed when the name is more than once in the line: the column of the right one. The
    /// first column is 1.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub column: Option<u32>,
}

/// Finds functions, types and other symbols of the project by name, also by a part of it. Use it
/// to find where something is defined. Unlike a text search it does not return uses or comments.
///
/// `status` is `not_ready` while the language server starts or loads the project; try again later.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SearchSymbolInput {
    /// The name or a part of it. For Rust, end it with `#` to find functions as well as types.
    pub query: String,
    /// Absolute path of any source file of the project in the language to search. It chooses the
    /// project and the language server.
    pub file: String,
    /// The most symbols to return.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 500))]
    pub limit: usize,
}

fn default_limit() -> usize {
    50
}

/// Tells what a symbol is: where it is defined, with that line of code, and its signature, type
/// and documentation. Use it instead of a guess about a function or type that you want to use,
/// also for one of a library.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct GetSymbolInfoInput {
    /// Absolute path of a file that holds the symbol: its definition or a use.
    pub file: String,
    /// The line of the symbol in this file. The first line is 1.
    #[schemars(range(min = 1))]
    pub line: u32,
    /// The name, exactly as it stands in that line.
    pub symbol: String,
    /// Only needed when the name is more than once in the line: the column of the right one. The
    /// first column is 1.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub column: Option<u32>,
}

/// Lists the run configurations of the project: how its user starts, builds and tests it. Use it
/// before you invent a command or add a configuration.
///
/// It does not start anything. Of environment variables only the names are returned, because the
/// values can be secrets.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct GetRunConfigurationsInput {
    /// Absolute path of the project folder, or of any folder or file in it.
    pub folder: String,
}

/// Keeps this session running when its window is closed. It changes no file and nothing in the
/// project, so you may use it in plan mode as well.
///
/// The editor ends an idle session soon after its window closes. Call this before you end a turn
/// to wait for something that the editor cannot see, such as a message from another session or
/// from a person. Do not call it for your own running commands and scheduled jobs: the editor sees
/// those and waits for them by itself.
///
/// The session is kept until the time in the answer, or until `release_session`. The user can
/// still end it with Stop or Exit, and so does a shutdown of the computer. A new call replaces the
/// one before.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct KeepSessionRunningInput {
    /// What you wait for, in one line for the user, such as “waits for the review of session 12”.
    #[schemars(length(min = 1, max = 200))]
    pub reason: String,
    /// How long to keep the session. Choose only as long as the wait can take.
    #[schemars(range(min = 1, max = 1440))]
    pub minutes: u32,
}

/// Ends what `keep_session_running` began. Call it when the wait is over and you have nothing left
/// to wait for. It changes no file, so you may use it in plan mode as well.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct ReleaseSessionInput {}

#[derive(Clone)]
struct GetFileProblems(ToolSession);
#[derive(Clone)]
struct ReformatFile(ToolSession);
#[derive(Clone)]
struct RenameRefactoring(ToolSession);
#[derive(Clone)]
struct SearchSymbol(ToolSession);
#[derive(Clone)]
struct GetSymbolInfo(ToolSession);
#[derive(Clone)]
struct GetRunConfigurations(ToolSession);
#[derive(Clone)]
struct KeepSessionRunning(ToolSession);
#[derive(Clone)]
struct ReleaseSession(ToolSession);

fn annotations(title: &str, is_read_only: bool, is_destructive: bool) -> ToolAnnotations {
    ToolAnnotations {
        title: Some(title.to_string()),
        read_only_hint: Some(is_read_only),
        destructive_hint: Some(is_destructive),
        idempotent_hint: None,
        open_world_hint: Some(false),
    }
}

/// The server passes on only the outermost sentence of an error.
fn answer<T: Serialize>(result: Result<T>) -> Result<ToolResponse<()>> {
    let text = result
        .and_then(|answer| Ok(serde_json::to_string(&answer)?))
        .map_err(|error| anyhow!("{error:#}"))?;
    Ok(ToolResponse {
        content: vec![ToolResponseContent::Text { text }],
        structured_content: (),
    })
}

fn ensure_number_of_files(files: &[String]) -> Result<()> {
    ensure!(
        (1..=MAX_FILES).contains(&files.len()),
        "Give 1 to {MAX_FILES} files in one call."
    );
    Ok(())
}

impl McpServerTool for GetFileProblems {
    type Input = GetFileProblemsInput;
    type Output = ();
    const NAME: &'static str = "get_file_problems";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Check files", true, false)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(get_file_problems(&self.0, input, cx).await)
    }
}

async fn get_file_problems(
    session: &ToolSession,
    input: GetFileProblemsInput,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value> {
    ensure_number_of_files(&input.files)?;
    cx.update(|cx| routing::project_of_session(session, cx))?;
    let options = CheckOptions {
        errors_only: input.errors_only,
        wait: Duration::from_secs(input.wait_seconds.min(MAX_WAIT_SECONDS)),
    };
    let files = checks::check_files(session, &input.files, &options, cx).await;
    Ok(json!({ "files": files }))
}

impl McpServerTool for ReformatFile {
    type Input = ReformatFileInput;
    type Output = ();
    const NAME: &'static str = "reformat_file";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Format files", false, true)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(reformat_file(&self.0, input, cx).await)
    }
}

async fn reformat_file(
    session: &ToolSession,
    input: ReformatFileInput,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value> {
    ensure_number_of_files(&input.files)?;
    cx.update(|cx| routing::project_of_session(session, cx))?;
    let files = changes::format_files(session, &input.files, cx).await;
    Ok(json!({ "files": files }))
}

impl McpServerTool for RenameRefactoring {
    type Input = RenameRefactoringInput;
    type Output = ();
    const NAME: &'static str = "rename_refactoring";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Rename a symbol", false, true)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let rename = changes::Rename {
            file: input.file,
            line: input.line,
            symbol: input.symbol,
            new_name: input.new_name,
            column: input.column,
        };
        answer(changes::rename(&self.0, rename, cx).await)
    }
}

impl McpServerTool for SearchSymbol {
    type Input = SearchSymbolInput;
    type Output = ();
    const NAME: &'static str = "search_symbol";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Find a symbol", true, false)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(lookups::search_symbol(&self.0, &input.query, &input.file, input.limit, cx).await)
    }
}

impl McpServerTool for GetSymbolInfo {
    type Input = GetSymbolInfoInput;
    type Output = ();
    const NAME: &'static str = "get_symbol_info";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Look up a symbol", true, false)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(
            lookups::symbol_info(
                &self.0,
                &input.file,
                input.line,
                &input.symbol,
                input.column,
                cx,
            )
            .await,
        )
    }
}

impl McpServerTool for GetRunConfigurations {
    type Input = GetRunConfigurationsInput;
    type Output = ();
    const NAME: &'static str = "get_run_configurations";

    fn annotations(&self) -> ToolAnnotations {
        annotations("List run configurations", true, false)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(lookups::run_configurations(&self.0, &input.folder, cx).await)
    }
}

impl McpServerTool for KeepSessionRunning {
    type Input = KeepSessionRunningInput;
    type Output = ();
    const NAME: &'static str = "keep_session_running";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Keep this session running", false, false)
    }

    async fn run(&self, input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(keep_session_running(&self.0, input, cx))
    }
}

fn keep_session_running(
    session: &ToolSession,
    input: KeepSessionRunningInput,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value> {
    let reason = one_line(&input.reason);
    let length = reason.chars().count();
    ensure!(length > 0, "`reason` is empty. Say what you wait for.");
    ensure!(
        length <= MAX_REASON_CHARACTERS,
        "`reason` has {length} characters. It must have at most {MAX_REASON_CHARACTERS}."
    );
    ensure!(
        (1..=MAX_KEEP_MINUTES).contains(&input.minutes),
        "`minutes` must be between 1 and {MAX_KEEP_MINUTES}. You can call this again later."
    );
    let until = Local::now() + chrono::Duration::minutes(input.minutes.into());
    cx.update(|cx| {
        routing::project_of_session(session, cx)?;
        session.keeper.keep(reason, until, cx)
    })?;
    Ok(json!({
        "kept_until": until.format("%Y-%m-%d %H:%M").to_string(),
        "note": "This is local time. The user can still end the session with Stop or Exit, and so \
                 does a shutdown of the computer.",
    }))
}

/// The user reads the reason in a list, so it must not break out of its line or hide a part of
/// itself.
fn one_line(text: &str) -> String {
    let is_invisible = |character: char| {
        matches!(
            character,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
        )
    };
    text.replace(is_invisible, "")
        .split(|character: char| character.is_control() || character.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

impl McpServerTool for ReleaseSession {
    type Input = ReleaseSessionInput;
    type Output = ();
    const NAME: &'static str = "release_session";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Release this session", false, false)
    }

    async fn run(&self, _input: Self::Input, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        answer(release_session(&self.0, cx))
    }
}

fn release_session(session: &ToolSession, cx: &mut AsyncApp) -> Result<serde_json::Value> {
    let released = cx.update(|cx| {
        routing::project_of_session(session, cx)?;
        session.keeper.release(cx)
    })?;
    let note = match (released.was_kept, released.is_kept_by_user) {
        (_, true) => {
            "The user keeps this session running as well, so it goes on when the window closes."
        }
        (true, false) => {
            "The session is no longer kept. It ends soon after its window closes, when it is idle."
        }
        (false, false) => "The session was not kept.",
    };
    Ok(json!({
        "was_kept": released.was_kept,
        "is_kept_by_user": released.is_kept_by_user,
        "note": note,
    }))
}
