//! Checks a file, and says honestly whether it was checked.
//!
//! An agent takes an empty list of problems as “all is well”. So it gets one only when every
//! language server of the file has confirmed this very text after the call began. Silence, an
//! answer to an older text and the events that the editor makes up for its own views do not count.

#[cfg(test)]
mod tests;

use crate::{
    ToolSession, hosted_projects,
    open_files::{
        OpenFile, POLL_INTERVAL, bring_up_to_date, how_it_ended, is_language_loading,
        is_request_of_the_editor, is_unsaved, open_text, pending_work, position,
    },
    routing::{self, Place},
};
use anyhow::Result;
use collections::{HashMap, HashSet};
use fs::Fs;
use futures::{FutureExt as _, StreamExt as _, future::join_all, pin_mut, select_biased};
use gpui::{App, AppContext as _, AsyncApp, Entity, Subscription, Task};
use language::{Buffer, DiagnosticSeverity, LanguageServerId, LocalFile as _, Point, ServerHealth};
use project::{
    File, LspStore, LspStoreEvent, ProgressToken,
    lsp_store::{FileServerState, Publish, TAILWIND_SERVER},
    project_settings::ProjectSettings,
};
use serde::Serialize;
use serde_json::{Value, json};
use settings::Settings as _;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use util::ResultExt as _;

/// How long a server has to be idle before it is asked. rust-analyzer begins to load a project
/// only after it says that it runs, and until then it knows no problems.
const QUIET_BEFORE_QUESTION: Duration = Duration::from_secs(1);
/// How long after a confirmation nothing more may come. `cargo check` ends at once when a newer one
/// replaces it.
const QUIET_AFTER_ANSWER: Duration = Duration::from_secs(1);
/// The same for a server that does not say which text it means. It may send the problems of a file
/// in several steps, and does not say which one is the last.
const QUIET_AFTER_VAGUE_ANSWER: Duration = Duration::from_secs(5);
/// A server that forgets a file, because the last call has ended, may send an empty list of
/// problems for it. This is how long that can take.
const QUIET_AFTER_CLOSE: Duration = Duration::from_millis(500);
const PAUSE_BEFORE_NEXT_QUESTION: Duration = Duration::from_millis(500);
/// Some servers show the answer to a question as work. That work ends with the answer.
const WORK_FOR_ANSWER: Duration = Duration::from_millis(500);

/// These pass a question on to the server of TypeScript itself.
const TYPESCRIPT_SERVERS: [&str; 2] = ["vtsls", "typescript-language-server"];
/// Feather attaches these beside the main server of a language. They say nothing at all when the
/// project has nothing for them. These two never do: one shows the versions of npm packages, and
/// one completes abbreviations.
pub(crate) const SILENT_COMPANIONS: [&str; 2] = ["package-version-server", "emmet-language-server"];
/// How long the silence of a companion has to last after its start, when it looks for its
/// configuration, and after a question. Tailwind waits half a second before it answers.
const COMPANION_START: Duration = Duration::from_secs(5);
const COMPANION_SILENCE: Duration = Duration::from_secs(2);
/// The server of Tailwind is such a companion only in a project without a sign of Tailwind. In the
/// others it says nothing about any file as long as a CSS file has an error, nor about a file that
/// belongs to none of its projects. This is how long it gets after the question, and after it has
/// loaded the project.
const TAILWIND_SILENCE: Duration = Duration::from_secs(10);
/// It does not say that it has found no project. Then this is how long it gets after its start.
const TAILWIND_START: Duration = Duration::from_secs(30);
/// It waits half a second before it answers, and then answers only the last question.
const TAILWIND_PAUSE: Duration = Duration::from_millis(700);
/// It answers before it has read the projects, and then knows only the syntax.
const CSHARP_SERVER: &str = "roslyn";
/// rust-analyzer marks a file with this that no module includes, and says nothing else about it.
const UNLINKED_FILE: &str = "unlinked-file";
const MAX_NAMED_FILES: usize = 3;

pub(crate) struct CheckOptions {
    pub errors_only: bool,
    pub wait: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckStatus {
    /// Every language server of the file has confirmed this text, but for companions that are
    /// silent or cannot start.
    Checked,
    Incomplete,
    NotReady,
    NoLanguageServer,
    Failed,
}

#[derive(Debug, Serialize)]
pub(crate) struct CheckedFile {
    pub file: String,
    pub status: CheckStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checked_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<Vec<Problem>>,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Problem {
    pub severity: &'static str,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl CheckedFile {
    fn without_problems(file: &str, status: CheckStatus, note: String) -> Self {
        Self {
            file: file.to_string(),
            status,
            checked_by: Vec::new(),
            note: Some(note),
            problems: None,
        }
    }
}

/// Checks all files at the same time, so that they share the wait.
pub(crate) async fn check_files(
    session: &ToolSession,
    files: &[String],
    options: &CheckOptions,
    cx: &mut AsyncApp,
) -> Vec<CheckedFile> {
    let deadline = cx.background_executor().now() + options.wait;
    join_all(files.iter().map(|file| {
        let mut cx = cx.clone();
        async move {
            match check_file(session, file, options, deadline, &mut cx).await {
                Ok(checked) => checked,
                Err(error) => {
                    CheckedFile::without_problems(file, CheckStatus::Failed, format!("{error:#}"))
                }
            }
        }
    }))
    .await
}

async fn check_file(
    session: &ToolSession,
    file: &str,
    options: &CheckOptions,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Result<CheckedFile> {
    // A worktree that Feather has to load can take longer than the call may wait.
    let time_left = deadline.saturating_duration_since(cx.background_executor().now());
    let mut time_is_up = cx.background_executor().timer(time_left).fuse();
    let started = {
        let start = Check::start(session, file, cx).fuse();
        pin_mut!(start);
        select_biased! {
            started = start => Some(started?),
            _ = time_is_up => None,
        }
    };
    let Some(started) = started else {
        return Ok(CheckedFile::without_problems(
            file,
            CheckStatus::NotReady,
            "Feather still loads the project of this file.".to_string(),
        ));
    };
    let mut check = match started {
        Started::Check(check) => check,
        Started::NotReady(note) => {
            return Ok(CheckedFile::without_problems(
                file,
                CheckStatus::NotReady,
                note,
            ));
        }
    };
    loop {
        let now = cx.background_executor().now();
        let finished = cx.update(|cx| {
            let progress = check.look(now, cx);
            if check.has_to_look_for_tailwind {
                return None;
            }
            check.finish(file, progress, now >= deadline, options, cx)
        });
        if check.has_to_look_for_tailwind {
            check.look_for_tailwind(cx).await;
            continue;
        }
        if let Some(checked) = finished {
            if checked.status != CheckStatus::Checked || check.is_about_the_present_text(cx).await?
            {
                return Ok(checked);
            }
            continue;
        }
        let time_left = deadline.saturating_duration_since(now);
        cx.background_executor()
            .timer(POLL_INTERVAL.min(time_left))
            .await;
    }
}

/// Whether the project has a sign of Tailwind: in the file, or in a folder above it up to the root
/// of the working copy.
async fn uses_tailwind(fs: &dyn Fs, place: &Place, text: &str) -> bool {
    if ["@tailwind", "\"tailwindcss", "'tailwindcss"]
        .iter()
        .any(|sign| text.contains(sign))
    {
        return true;
    }
    let root = match routing::root_of_working_copy(fs, &place.abs_path).await {
        Some(root) => root,
        None => {
            let depth = place.path.path.components().count();
            match place.abs_path.ancestors().nth(depth) {
                Some(root) => root.to_path_buf(),
                None => return false,
            }
        }
    };
    let folders = place
        .abs_path
        .ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(&root));
    for folder in folders {
        // A folder without this file has no sign in it.
        if let Ok(package) = fs.load(&folder.join("package.json")).await
            && package.contains("tailwindcss")
        {
            return true;
        }
        let Some(mut entries) = fs.read_dir(folder).await.log_err() else {
            continue;
        };
        while let Some(entry) = entries.next().await {
            let is_configuration = entry.log_err().is_some_and(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("tailwind.config."))
            });
            if is_configuration {
                return true;
            }
        }
    }
    false
}

enum Started {
    Check(Check),
    NotReady(String),
}

struct Check {
    file: OpenFile,
    lsp_store: Entity<LspStore>,
    abs_path: PathBuf,
    begin: Instant,
    log: ServerLog,
    /// What each server had sent about the file before it got this text.
    publishes_before: HashMap<LanguageServerId, Publish>,
    /// The servers that had the file open before the call. They say nothing about it on their own.
    had_file_open: HashSet<LanguageServerId>,
    text: clock::Global,
    questions: HashMap<LanguageServerId, Question>,
    /// `None` until someone has looked, which only a file with a server for Tailwind needs.
    uses_tailwind: Option<bool>,
    has_to_look_for_tailwind: bool,
}

/// What a server was asked about the current text.
#[derive(Default)]
struct Question {
    quiet_since: Option<Instant>,
    /// The number of questions so far.
    count: usize,
    asked: Option<Asked>,
}

struct Asked {
    /// The moment in the log.
    moment: usize,
    at: Instant,
    /// `None` for a server that only speaks on its own.
    answer: Option<PendingAnswer>,
    publishes_before: usize,
}

struct PendingAnswer {
    answer: Rc<RefCell<Answer>>,
    _task: Task<()>,
}

enum Answer {
    Pending,
    Confirmed {
        at: Instant,
        /// What the editor must have got, when the problems come another way than the answer.
        expected: Option<HashSet<ProblemKey>>,
    },
    Nothing {
        at: Instant,
        reason: String,
    },
}

/// The line, which starts at 1, and the code.
type ProblemKey = (u32, String);

/// What a server says about the text by itself, without a check of the saved file.
enum OwnProblems {
    /// Whether the server says which text it means.
    Confirmed {
        is_vague: bool,
    },
    Missing(String),
    /// It says nothing, and more time does not help.
    Silent,
    /// It answered, but worked on something else at the same time or afterwards.
    Outdated,
    AskAgain(String),
}

enum Confirmation {
    /// With what the agent should know nevertheless.
    Confirmed(Vec<String>),
    Missing {
        reason: String,
        is_final: bool,
    },
    Silent,
    NotReady(String),
    Ask,
    AskAgain(String),
}

impl Confirmation {
    fn missing(reason: impl Into<String>) -> Self {
        Self::Missing {
            reason: reason.into(),
            is_final: false,
        }
    }
}

/// What stands between a server and its confirmation.
struct Missing {
    name: String,
    reason: String,
    /// The server was never able to say something about the text.
    is_not_ready: bool,
    /// More time does not help.
    is_final: bool,
}

struct Progress {
    has_servers: bool,
    is_language_loading: bool,
    /// What the agent should know about companions that are not needed.
    companions: Vec<String>,
    confirmed: Vec<String>,
    missing: Vec<Missing>,
    warnings: Vec<String>,
}

impl Check {
    async fn start(session: &ToolSession, file: &str, cx: &mut AsyncApp) -> Result<Started> {
        let begin = cx.background_executor().now();
        let place = routing::place_of(session, file, cx).await?;
        cx.update(|cx| place.ensure_not_private(cx))?;
        let servers =
            match cx.update(|cx| hosted_projects::use_language_servers(&place.project, cx)) {
                Ok(servers) => servers,
                Err(error) => return Ok(Started::NotReady(format!("{error:#}"))),
            };
        let lsp_store = place
            .project
            .read_with(cx, |project, _| project.lsp_store());
        // Before anything that makes a server work.
        let log = ServerLog::new(&lsp_store, cx);
        let buffer = open_text(&place, cx).await?;
        let abs_path = buffer.read_with(cx, |buffer, cx| {
            File::from_dyn(buffer.file())
                .map_or_else(|| place.abs_path.clone(), |file| file.abs_path(cx))
        });
        let may_have_been_closed = lsp_store.read_with(cx, |lsp_store, _| {
            lsp_store.language_server_statuses().any(|(id, _)| {
                lsp_store.last_publish(id, &abs_path).count > 0
                    && lsp_store
                        .lsp_server_capabilities
                        .get(&id)
                        .is_some_and(|capabilities| capabilities.diagnostic_provider.is_none())
            })
        });
        if may_have_been_closed {
            cx.background_executor().timer(QUIET_AFTER_CLOSE).await;
        }
        let (publishes_before, had_file_open) = cx.update(|cx| {
            let lsp_store = lsp_store.read(cx);
            let publishes_before = lsp_store
                .language_server_statuses()
                .map(|(id, _)| (id, lsp_store.last_publish(id, &abs_path)))
                .collect();
            let had_file_open = lsp_store
                .language_server_ids_for_opened_buffer(buffer.read(cx).remote_id())
                .cloned()
                .unwrap_or_default();
            (publishes_before, had_file_open)
        });
        let text = buffer.read_with(cx, |buffer, _| buffer.version());
        Ok(Started::Check(Self {
            file: OpenFile::register(place, buffer, servers, cx),
            lsp_store,
            abs_path,
            begin,
            log,
            publishes_before,
            had_file_open,
            text,
            questions: HashMap::default(),
            uses_tailwind: None,
            has_to_look_for_tailwind: false,
        }))
    }

    /// Looks at each server, asks those that are ready, and says who has confirmed the text.
    fn look(&mut self, now: Instant, cx: &mut App) -> Progress {
        let version = self.file.buffer.read(cx).version();
        if version != self.text {
            // All answers so far were about another text.
            self.text = version;
            self.questions.clear();
            self.uses_tailwind = None;
            self.had_file_open = self
                .lsp_store
                .read(cx)
                .language_server_ids_for_opened_buffer(self.file.buffer.read(cx).remote_id())
                .cloned()
                .unwrap_or_default();
        }

        let servers = self.lsp_store.update(cx, |lsp_store, cx| {
            lsp_store.servers_of_file(&self.file.buffer, cx)
        });
        let mut progress = Progress {
            has_servers: !servers.is_empty(),
            is_language_loading: is_language_loading(
                self.lsp_store.read(cx),
                self.file.buffer.read(cx),
                now - self.begin,
                cx,
            ),
            companions: Vec::new(),
            confirmed: Vec::new(),
            missing: Vec::new(),
            warnings: Vec::new(),
        };
        let mut to_ask = Vec::new();
        let mut to_ask_again = Vec::new();
        for server in servers {
            let name = server.name.to_string();
            let not_ready = |reason: String, is_final: bool| Missing {
                name: name.clone(),
                reason,
                is_not_ready: true,
                is_final,
            };
            let not_confirmed = |reason: String, is_final: bool| Missing {
                name: name.clone(),
                reason,
                is_not_ready: false,
                is_final,
            };
            let is_companion = self.is_companion(&name);
            let missing = match server.state {
                FileServerState::Stopped => Some(not_ready("was stopped".to_string(), true)),
                FileServerState::Failed(error) if is_companion => {
                    progress.companions.push(format!(
                        "{name} could not start: {}. It only accompanies other servers, which do not \
                         need it.",
                        error.trim_end_matches('.')
                    ));
                    continue;
                }
                FileServerState::Failed(error) => Some(not_ready(format!("failed: {error}"), true)),
                FileServerState::Ended { was_started_again } => {
                    let how = how_it_ended(was_started_again, &self.file.place);
                    if is_companion {
                        progress.companions.push(format!(
                            "{name} {how}. It only accompanies other servers, which do not need it."
                        ));
                        continue;
                    }
                    Some(not_ready(how.to_string(), true))
                }
                FileServerState::Starting(activity) => Some(not_ready(activity.to_string(), false)),
                FileServerState::Running(id) => {
                    match self.confirm(id, &name, is_companion, now, cx) {
                        Confirmation::Confirmed(warnings) => {
                            self.lsp_store
                                .update(cx, |lsp_store, _| lsp_store.remember_confirmation(id));
                            progress.warnings.extend(warnings);
                            None
                        }
                        Confirmation::Silent => {
                            progress.companions.push(if is_companion {
                                format!(
                                    "{name} had nothing to say, as in a project that does not use \
                                     it."
                                )
                            } else {
                                format!(
                                    "{name} said nothing about this text, so problems that only it \
                                     finds can be missing. It is silent about all files as long as \
                                     a CSS file that it loads has an error, such as `@apply` with \
                                     an unknown class."
                                )
                            });
                            continue;
                        }
                        Confirmation::Missing { reason, is_final } => {
                            Some(not_confirmed(reason, is_final))
                        }
                        Confirmation::NotReady(reason) => Some(not_ready(reason, false)),
                        Confirmation::Ask
                            if name == TAILWIND_SERVER
                                && !self.lsp_store.update(cx, |lsp_store, cx| {
                                    lsp_store.take_turn(id, TAILWIND_PAUSE, cx)
                                }) =>
                        {
                            Some(not_confirmed("has not answered yet".to_string(), false))
                        }
                        Confirmation::Ask => {
                            to_ask.push((id, name.clone()));
                            Some(not_confirmed("has not answered yet".to_string(), false))
                        }
                        Confirmation::AskAgain(reason) => {
                            to_ask_again.push((id, name.clone()));
                            Some(not_confirmed(reason, false))
                        }
                    }
                }
            };
            match missing {
                Some(missing) => progress.missing.push(missing),
                None => progress.confirmed.push(name),
            }
        }
        if !to_ask.is_empty() {
            self.ask(to_ask, cx);
        }
        for (id, name) in to_ask_again {
            self.ask_for_answer(id, &name, cx);
        }
        progress
    }

    /// Whether the server only accompanies others here, so that they do not need it.
    fn is_companion(&mut self, name: &str) -> bool {
        if name != TAILWIND_SERVER {
            return SILENT_COMPANIONS.contains(&name);
        }
        self.has_to_look_for_tailwind |= self.uses_tailwind.is_none();
        self.uses_tailwind == Some(false)
    }

    async fn look_for_tailwind(&mut self, cx: &mut AsyncApp) {
        let place = &self.file.place;
        let fs = place
            .project
            .read_with(cx, |project, _| project.fs().clone());
        let text = self.file.buffer.read_with(cx, |buffer, _| buffer.text());
        self.uses_tailwind = Some(uses_tailwind(fs.as_ref(), place, &text).await);
        self.has_to_look_for_tailwind = false;
    }

    /// Takes in what was changed on the disk during the check. `false` when that is another text.
    async fn is_about_the_present_text(&self, cx: &mut AsyncApp) -> Result<bool> {
        bring_up_to_date(&self.file.place.project, &self.file.buffer, cx).await?;
        Ok(self
            .file
            .buffer
            .read_with(cx, |buffer, _| buffer.version() == self.text))
    }

    fn confirm(
        &mut self,
        id: LanguageServerId,
        name: &str,
        is_companion: bool,
        now: Instant,
        cx: &mut App,
    ) -> Confirmation {
        let known_since = self
            .lsp_store
            .update(cx, |lsp_store, cx| lsp_store.known_since(id, cx));
        let cx = &*cx;
        let lsp_store = self.lsp_store.read(cx);
        let buffer = self.file.buffer.read(cx);
        let buffer_id = buffer.remote_id();
        let is_unsaved = is_unsaved(buffer);
        if let Some((length, limit)) = lsp_store.exceeds_line_length_limit(buffer, cx) {
            return Confirmation::Missing {
                reason: format!(
                    "does not get the file, because a line has {length} characters and the limit is \
                     {limit}"
                ),
                is_final: true,
            };
        }
        let question = self.questions.entry(id).or_default();
        let has_file_open = lsp_store
            .language_server_ids_for_opened_buffer(buffer_id)
            .is_some_and(|servers| servers.contains(&id));
        let work = pending_work(lsp_store, id);
        if !has_file_open || work.is_some() {
            question.quiet_since = None;
            let reason = match work {
                Some(work) => format!("is busy: {work}"),
                None => "has not opened the file yet".to_string(),
            };
            return if question.asked.is_none() && question.count == 0 {
                Confirmation::NotReady(reason)
            } else {
                Confirmation::missing(reason)
            };
        }
        if name == CSHARP_SERVER && lsp_store.loaded_project_at(id).is_none() {
            return Confirmation::NotReady("has not loaded the projects yet".to_string());
        }
        let quiet_since = *question.quiet_since.get_or_insert(now);
        let events = self.log.events_of(id);
        let Some(asked) = &question.asked else {
            return if now - quiet_since >= QUIET_BEFORE_QUESTION {
                Confirmation::Ask
            } else if question.count == 0 {
                Confirmation::NotReady("is starting".to_string())
            } else {
                Confirmation::missing(KEEPS_WORKING)
            };
        };

        let asked_at = asked.moment;
        let own_problems = match &asked.answer {
            Some(answer) => match &*answer.answer.borrow() {
                Answer::Pending => OwnProblems::Missing("has not answered yet".to_string()),
                // What it says before it has loaded the project is nothing.
                Answer::Confirmed { at, .. } if events.worked_since(*at, question.count) => {
                    OwnProblems::Outdated
                }
                Answer::Confirmed { expected, .. } => match expected {
                    Some(expected) if *expected != sent_problems(buffer, id) => {
                        OwnProblems::Missing("has not sent all problems that it found".to_string())
                    }
                    _ => OwnProblems::Confirmed { is_vague: false },
                },
                Answer::Nothing { at, reason } => {
                    if now - *at >= PAUSE_BEFORE_NEXT_QUESTION {
                        OwnProblems::AskAgain(reason.clone())
                    } else {
                        OwnProblems::Missing(reason.clone())
                    }
                }
            },
            None => {
                let publish = lsp_store.last_publish(id, &self.abs_path);
                // Only what is about the text that the server got last.
                let is_for_this_text = publish.version.is_none_or(|version| {
                    lsp_store.text_version_at_server(buffer_id, id) == Some(version)
                });
                match publish.at {
                    Some(at) if publish.count > asked.publishes_before && is_for_this_text => {
                        let is_vague = publish.version.is_none();
                        let quiet_time = if is_vague {
                            QUIET_AFTER_VAGUE_ANSWER
                        } else {
                            QUIET_AFTER_ANSWER
                        };
                        if events.worked_since(at, question.count) {
                            OwnProblems::Outdated
                        } else if now - at < quiet_time {
                            OwnProblems::Missing("may still send more problems".to_string())
                        } else {
                            OwnProblems::Confirmed { is_vague }
                        }
                    }
                    _ if is_companion
                        && !lsp_store.has_published(id)
                        && now - asked.at >= COMPANION_SILENCE
                        && now - known_since >= COMPANION_START =>
                    {
                        OwnProblems::Silent
                    }
                    _ if name == TAILWIND_SERVER
                        && now - asked.at >= TAILWIND_SILENCE
                        && lsp_store
                            .loaded_project_at(id)
                            .map_or(now - known_since >= TAILWIND_START, |loaded_at| {
                                now - loaded_at >= TAILWIND_SILENCE
                            }) =>
                    {
                        OwnProblems::Silent
                    }
                    _ => OwnProblems::Missing("has said nothing about this text".to_string()),
                }
            }
        };
        let is_vague = match own_problems {
            OwnProblems::Confirmed { is_vague } => is_vague,
            OwnProblems::Missing(reason) => return Confirmation::missing(reason),
            OwnProblems::Silent => return Confirmation::Silent,
            OwnProblems::AskAgain(reason) => return Confirmation::AskAgain(reason),
            OwnProblems::Outdated => {
                question.asked = None;
                question.quiet_since = None;
                return Confirmation::missing(KEEPS_WORKING);
            }
        };
        let is_unlinked = buffer.buffer_diagnostics(Some(id)).iter().any(|entry| {
            matches!(
                &entry.diagnostic.code,
                Some(lsp::NumberOrString::String(code)) if code == UNLINKED_FILE
            )
        });
        if is_unlinked {
            return Confirmation::Missing {
                reason: "does not analyse this file, because no module or crate includes it"
                    .to_string(),
                is_final: true,
            };
        }

        if lsp_store.has_disk_based_check(id) {
            if is_unsaved {
                return Confirmation::Missing {
                    reason: "runs its check only on saved files".to_string(),
                    is_final: true,
                };
            }
            let is_checking = lsp_store
                .language_server_statuses
                .get(&id)
                .is_some_and(|status| {
                    status
                        .pending_work
                        .values()
                        .any(|work| work.is_disk_based_diagnostics_progress)
                });
            if is_checking {
                return Confirmation::missing("still checks the saved file");
            }
            if let Err(reason) = events.saved_file_was_checked(asked_at, now) {
                return Confirmation::missing(reason);
            }
            // The compiler does not get to a crate that needs a broken one, and may not get to the
            // end of a broken crate.
            let failed = lsp_store.failed_checks_elsewhere(id, &self.abs_path);
            if !failed.is_empty() {
                return Confirmation::Missing {
                    reason: format!(
                        "stopped its check of the project at errors in {}, so this file can have \
                         more problems",
                        name_some(&failed)
                    ),
                    is_final: true,
                };
            }
        }
        match lsp_store.server_complaint(id) {
            Some((health, message))
                if health == ServerHealth::Error || is_about_a_failed_check(message) =>
            {
                Confirmation::Missing {
                    reason: format!("reports that it does not work: {message}"),
                    is_final: true,
                }
            }
            complaint => {
                let mut notes = Vec::new();
                if is_vague {
                    notes.push(format!(
                        "{name} does not say when it is done, so more problems can follow."
                    ));
                }
                if let Some((_, message)) = complaint {
                    notes.push(format!("{name} warns: {message}"));
                }
                Confirmation::Confirmed(notes)
            }
        }
    }

    fn ask(&mut self, servers: Vec<(LanguageServerId, String)>, cx: &mut App) {
        let moment = self.log.next_moment();
        let now = cx.background_executor().now();
        let is_unsaved = is_unsaved(self.file.buffer.read(cx));
        let buffer_id = self.file.buffer.read(cx).remote_id();
        // Tailwind has its turn at another time, when the others have had the news of the save.
        let has_to_tell_of_save = servers.iter().any(|(_, name)| name != TAILWIND_SERVER);
        let mut to_answer = Vec::new();
        for (id, name) in servers {
            let buffer = self.file.buffer.clone();
            let is_typescript = TYPESCRIPT_SERVERS.contains(&name.as_str());
            let answers = is_typescript
                || self.lsp_store.update(cx, |lsp_store, cx| {
                    lsp_store.answers_for_diagnostics(&buffer, id, cx)
                });
            let lsp_store = self.lsp_store.read(cx);
            let published = lsp_store.last_publish(id, &self.abs_path);
            let text_version = lsp_store.text_version_at_server(buffer_id, id);
            let question = self.questions.entry(id).or_default();
            question.count += 1;
            let mut publishes_before = published.count;
            let before_this_text = self.publishes_before.get(&id).copied().unwrap_or_default();
            // It has spoken about this version since it opened the file, with the project loaded.
            let has_spoken_on_its_own = question.count == 1
                && !self.had_file_open.contains(&id)
                && published.count > before_this_text.count
                && published.version.is_some()
                && published.version == text_version
                && published
                    .at
                    .is_some_and(|at| !self.log.events_of(id).worked_since(at, question.count));
            if !answers && has_spoken_on_its_own {
                publishes_before = before_this_text.count;
            } else if !answers || is_typescript {
                self.lsp_store.update(cx, |lsp_store, cx| {
                    lsp_store.send_text_again(&buffer, id, cx);
                });
            }
            question.asked = Some(Asked {
                moment,
                at: now,
                answer: None,
                publishes_before,
            });
            if answers {
                to_answer.push((id, name));
            }
        }
        // Without this, `cargo check` does not run after an edit from outside. A text that is not
        // saved must not look as if it were.
        if !is_unsaved && has_to_tell_of_save {
            self.lsp_store.update(cx, |lsp_store, cx| {
                lsp_store.on_buffer_saved(self.file.buffer.clone(), cx);
            });
        }
        for (id, name) in to_answer {
            self.ask_for_answer(id, &name, cx);
        }
    }

    fn ask_for_answer(&mut self, id: LanguageServerId, name: &str, cx: &mut App) {
        let answer = Rc::new(RefCell::new(Answer::Pending));
        let request = if TYPESCRIPT_SERVERS.contains(&name) {
            self.ask_typescript(id, cx)
        } else {
            let pull = self.lsp_store.update(cx, |lsp_store, cx| {
                lsp_store.pull_diagnostics_for_buffer_from(self.file.buffer.clone(), Some(id), cx)
            });
            cx.background_spawn(async move {
                Ok(if pull.await?.contains(&id) {
                    Answered::WithProblems
                } else {
                    Answered::Nothing
                })
            })
        };
        let task = cx.spawn({
            let answer = answer.clone();
            async move |cx| {
                let result = request.await;
                let at = cx.background_executor().now();
                *answer.borrow_mut() = match result {
                    Ok(Answered::WithProblems) => Answer::Confirmed { at, expected: None },
                    Ok(Answered::ProblemsFollow(expected)) => Answer::Confirmed {
                        at,
                        expected: Some(expected),
                    },
                    Ok(Answered::Nothing) => Answer::Nothing {
                        at,
                        reason: "has not answered yet".to_string(),
                    },
                    Err(error) => Answer::Nothing {
                        at,
                        reason: format!("answered with an error: {error:#}"),
                    },
                };
            }
        });
        if let Some(asked) = self
            .questions
            .get_mut(&id)
            .and_then(|question| question.asked.as_mut())
        {
            asked.answer = Some(PendingAnswer {
                answer,
                _task: task,
            });
        }
    }

    /// Asks the server of TypeScript itself, which answers after it has checked the types. The
    /// language server around it says nothing about a file that has no problems and had none.
    fn ask_typescript(&self, id: LanguageServerId, cx: &mut App) -> Task<Result<Answered>> {
        let Some(server) = self.lsp_store.read(cx).language_server_for_id(id) else {
            return Task::ready(Ok(Answered::Nothing));
        };
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        let file = self.abs_path.display().to_string();
        let requests = ["syntacticDiagnosticsSync", "semanticDiagnosticsSync"].map(|command| {
            server.request::<lsp::request::ExecuteCommand>(
                lsp::ExecuteCommandParams {
                    command: "typescript.tsserverRequest".to_string(),
                    arguments: vec![json!(command), json!({ "file": file })],
                    ..Default::default()
                },
                timeout,
            )
        });
        cx.spawn(async move |_| {
            let mut problems = HashSet::default();
            for response in join_all(requests).await {
                let response = response.into_response()?;
                let Some(found) = response.as_ref().and_then(problems_of_typescript) else {
                    return Ok(Answered::Nothing);
                };
                problems.extend(found);
            }
            Ok(Answered::ProblemsFollow(problems))
        })
    }

    /// `None` as long as waiting can still help.
    fn finish(
        &self,
        file: &str,
        progress: Progress,
        time_is_up: bool,
        options: &CheckOptions,
        cx: &App,
    ) -> Option<CheckedFile> {
        if !progress.has_servers {
            if progress.is_language_loading {
                return time_is_up.then(|| {
                    CheckedFile::without_problems(
                        file,
                        CheckStatus::NotReady,
                        "Feather still loads the language of this file.".to_string(),
                    )
                });
            }
            return Some(CheckedFile::without_problems(
                file,
                CheckStatus::NoLanguageServer,
                "Nothing in Feather checks this file: it has no language server for the language, or \
                 the settings turn it off."
                    .to_string(),
            ));
        }
        let is_checked = progress.missing.is_empty();
        if !is_checked && !time_is_up && !progress.missing.iter().all(|missing| missing.is_final) {
            return None;
        }
        if is_checked && progress.confirmed.is_empty() {
            return Some(CheckedFile::without_problems(
                file,
                CheckStatus::NoLanguageServer,
                format!(
                    "Nothing in Feather checks this file. {}",
                    progress.companions.join(" ")
                ),
            ));
        }

        let mut notes = Vec::new();
        for missing in &progress.missing {
            let mut note = format!("Not confirmed: {} {}", missing.name, missing.reason);
            if !missing.is_final {
                note.push_str(&format!(" (after {} seconds)", options.wait.as_secs()));
            }
            notes.push(note + ".");
        }
        if !is_checked
            && progress.confirmed.is_empty()
            && progress.missing.iter().all(|missing| missing.is_not_ready)
        {
            return Some(CheckedFile::without_problems(
                file,
                CheckStatus::NotReady,
                notes.join(" "),
            ));
        }
        if is_unsaved(self.file.buffer.read(cx)) {
            notes.push(
                "The user has unsaved edits in this file. This is about the text in the editor, not \
                 about the file on the disk."
                    .to_string(),
            );
        }
        notes.extend(progress.companions);
        notes.extend(progress.warnings);
        let hidden = &ProjectSettings::get_global(cx).diagnostics.hidden_sources;
        if !hidden.is_empty() {
            notes.push(format!(
                "The user's settings hide the problems from: {}.",
                hidden.join(", ")
            ));
        }
        Some(CheckedFile {
            file: file.to_string(),
            status: if is_checked {
                CheckStatus::Checked
            } else {
                CheckStatus::Incomplete
            },
            checked_by: progress.confirmed,
            note: (!notes.is_empty()).then(|| notes.join(" ")),
            problems: Some(self.problems(options.errors_only, cx)),
        })
    }

    fn problems(&self, errors_only: bool, cx: &App) -> Vec<Problem> {
        let snapshot = self.file.buffer.read(cx).snapshot();
        let mut problems = Vec::new();
        for entry in snapshot.diagnostics_in_range::<_, Point>(0..snapshot.len(), false) {
            let diagnostic = entry.diagnostic;
            // The others explain a problem that is already in the list.
            if !diagnostic.is_primary
                || (errors_only && diagnostic.severity != DiagnosticSeverity::ERROR)
            {
                continue;
            }
            let (line, column) = position(&snapshot, entry.range.start);
            let (end_line, end_column) = position(&snapshot, entry.range.end);
            let problem = Problem {
                severity: match diagnostic.severity {
                    DiagnosticSeverity::ERROR => "error",
                    DiagnosticSeverity::WARNING => "warning",
                    DiagnosticSeverity::INFORMATION => "information",
                    _ => "hint",
                },
                line,
                column,
                end_line,
                end_column,
                message: diagnostic.message.as_str().to_string(),
                source: diagnostic.source.clone(),
                code: diagnostic.code.as_ref().map(code_text),
            };
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        problems
    }
}

/// Without its build scripts a project does not compile either.
fn is_about_a_failed_check(message: &str) -> bool {
    let message = message.to_lowercase();
    ["check failed", "flycheck", "build scripts"]
        .iter()
        .any(|failure| message.contains(failure))
}

const KEEPS_WORKING: &str = "keeps working, and what it said before does not count";

enum Answered {
    /// The editor has the problems of the answer.
    WithProblems,
    /// The server sends the problems on its own. These must be among them.
    ProblemsFollow(HashSet<ProblemKey>),
    Nothing,
}

/// The errors and warnings of an answer of TypeScript's server. `None` when it is no answer, as
/// after a request that was cancelled.
fn problems_of_typescript(response: &Value) -> Option<Vec<ProblemKey>> {
    if response.get("type")? != "response" {
        return None;
    }
    let mut problems = Vec::new();
    for problem in response.get("body")?.as_array()? {
        if problem
            .get("category")
            .is_some_and(|category| category == "suggestion")
        {
            continue;
        }
        let line = problem.get("start")?.get("line")?.as_u64()?;
        let code = problem.get("code")?.as_u64()?;
        problems.push((u32::try_from(line).ok()?, code.to_string()));
    }
    Some(problems)
}

/// The errors and warnings that the editor has got from a server.
fn sent_problems(buffer: &Buffer, id: LanguageServerId) -> HashSet<ProblemKey> {
    let snapshot = buffer.text_snapshot();
    buffer
        .buffer_diagnostics(Some(id))
        .into_iter()
        .filter(|entry| {
            entry.diagnostic.is_primary
                && matches!(
                    entry.diagnostic.severity,
                    DiagnosticSeverity::ERROR | DiagnosticSeverity::WARNING
                )
        })
        .filter_map(|entry| {
            let start: Point = snapshot.summary_for_anchor(&entry.range.start);
            let code = code_text(entry.diagnostic.code.as_ref()?);
            Some((start.row + 1, code))
        })
        .collect()
}

fn code_text(code: &lsp::NumberOrString) -> String {
    match code {
        lsp::NumberOrString::Number(number) => number.to_string(),
        lsp::NumberOrString::String(text) => text.clone(),
    }
}

fn name_some(paths: &[PathBuf]) -> String {
    let mut names = paths
        .iter()
        .take(MAX_NAMED_FILES)
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > MAX_NAMED_FILES {
        names.push_str(&format!(" and {} more", paths.len() - MAX_NAMED_FILES));
    }
    names
}

/// What the servers of a project do from the moment that a call begins.
struct ServerLog {
    state: Rc<RefCell<LogState>>,
    _subscriptions: [Subscription; 2],
}

#[derive(Default)]
struct LogState {
    /// Counts what happens, so that two things have an order.
    moment: usize,
    servers: HashMap<LanguageServerId, ServerEvents>,
    /// The work that was going on when the log was last written.
    work: HashSet<(LanguageServerId, ProgressToken)>,
}

#[derive(Clone, Copy, Default)]
struct ServerEvents {
    work_started_at: Option<Instant>,
    work_ended_at: Option<Instant>,
    check_started: usize,
    check_ended: usize,
    check_ended_at: Option<Instant>,
}

impl ServerEvents {
    /// Whether an answer came while the server worked on something, or before it did. Then it may
    /// not have known the project yet. Work that ends with the answer to each question is the work
    /// for that answer.
    fn worked_since(&self, answer: Instant, questions: usize) -> bool {
        let has_worked = self
            .work_started_at
            .is_some_and(|started| started >= answer)
            || self.work_ended_at.is_some_and(|ended| ended > answer);
        let was_for_the_answer = questions > 1
            && self
                .work_ended_at
                .is_some_and(|ended| ended >= answer && ended - answer <= WORK_FOR_ANSWER);
        has_worked && !was_for_the_answer
    }

    /// Fails with what is missing.
    fn saved_file_was_checked(&self, asked: usize, now: Instant) -> Result<(), &'static str> {
        if self.check_started <= asked {
            return Err("has not begun to check the saved file");
        }
        if self.check_ended < self.check_started {
            return Err("still checks the saved file");
        }
        // A check that ran before is stopped for the new one, which looks like its end.
        if self
            .check_ended_at
            .is_none_or(|ended| now - ended < QUIET_AFTER_ANSWER)
        {
            return Err("may check the saved file again");
        }
        Ok(())
    }
}

impl LogState {
    fn next_moment(&mut self) -> usize {
        self.moment += 1;
        self.moment
    }
}

impl ServerLog {
    fn new(lsp_store: &Entity<LspStore>, cx: &mut AsyncApp) -> Self {
        let state = Rc::new(RefCell::new(LogState::default()));
        let subscriptions = cx.update(|cx| {
            state.borrow_mut().work = work_of_servers(lsp_store.read(cx));
            let checks = cx.subscribe(lsp_store, {
                let state = state.clone();
                move |lsp_store, event: &LspStoreEvent, cx| {
                    let (id, has_started) = match event {
                        LspStoreEvent::DiskBasedDiagnosticsStarted { language_server_id } => {
                            (*language_server_id, true)
                        }
                        LspStoreEvent::DiskBasedDiagnosticsFinished { language_server_id } => {
                            (*language_server_id, false)
                        }
                        _ => return,
                    };
                    // For the others the editor makes these events up, some time after a save.
                    if !lsp_store.read(cx).has_disk_based_check(id) {
                        return;
                    }
                    let mut state = state.borrow_mut();
                    let moment = state.next_moment();
                    let events = state.servers.entry(id).or_default();
                    if has_started {
                        events.check_started = moment;
                    } else {
                        events.check_ended = moment;
                        events.check_ended_at = Some(cx.background_executor().now());
                    }
                }
            });
            let work = cx.observe(lsp_store, {
                let state = state.clone();
                move |lsp_store, cx| {
                    let work = work_of_servers(lsp_store.read(cx));
                    let now = cx.background_executor().now();
                    let mut state = state.borrow_mut();
                    let before = std::mem::replace(&mut state.work, work.clone());
                    for (id, _) in work.difference(&before) {
                        state.servers.entry(*id).or_default().work_started_at = Some(now);
                    }
                    for (id, _) in before.difference(&work) {
                        state.servers.entry(*id).or_default().work_ended_at = Some(now);
                    }
                }
            });
            [checks, work]
        });
        Self {
            state,
            _subscriptions: subscriptions,
        }
    }

    fn next_moment(&self) -> usize {
        self.state.borrow_mut().next_moment()
    }

    fn events_of(&self, id: LanguageServerId) -> ServerEvents {
        self.state
            .borrow()
            .servers
            .get(&id)
            .copied()
            .unwrap_or_default()
    }
}

/// What the servers are busy with, apart from checks of saved files.
fn work_of_servers(lsp_store: &LspStore) -> HashSet<(LanguageServerId, ProgressToken)> {
    lsp_store
        .language_server_statuses()
        .flat_map(|(id, status)| {
            status
                .pending_work
                .iter()
                .filter(|(token, progress)| {
                    !progress.is_disk_based_diagnostics_progress && !is_request_of_the_editor(token)
                })
                .map(move |(token, _)| (id, token.clone()))
        })
        .collect()
}
