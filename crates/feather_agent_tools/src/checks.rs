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
        OpenFile, POLL_INTERVAL, is_language_loading, is_request_of_the_editor, is_unsaved,
        open_text, pending_work, position,
    },
    routing,
};
use anyhow::Result;
use collections::{HashMap, HashSet};
use futures::{FutureExt as _, future::join_all, pin_mut, select_biased};
use gpui::{App, AsyncApp, Entity, Subscription, Task};
use language::{DiagnosticSeverity, LanguageServerId, LocalFile as _, Point, ServerHealth};
use project::{
    File, LspStore, LspStoreEvent, ProgressToken,
    lsp_store::{FileServerState, Publish},
    project_settings::ProjectSettings,
};
use serde::Serialize;
use settings::Settings as _;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

/// How long a server has to be idle before it is asked. rust-analyzer begins to load a project
/// only after it says that it runs, and until then it knows no problems.
const QUIET_BEFORE_QUESTION: Duration = Duration::from_secs(1);
/// How long after a confirmation nothing more may come. TypeScript's server sends the problems of
/// a file in several steps, and `cargo check` ends at once when a newer one replaces it.
const QUIET_AFTER_ANSWER: Duration = Duration::from_secs(1);
/// The same for a server that does not say which text it means.
const QUIET_AFTER_VAGUE_ANSWER: Duration = Duration::from_secs(2);
/// A server that forgets a file, because the last call has ended, may send an empty list of
/// problems for it. This is how long that can take.
const QUIET_AFTER_CLOSE: Duration = Duration::from_millis(500);
const PAUSE_BEFORE_NEXT_QUESTION: Duration = Duration::from_millis(500);
/// How often a server is asked again because it began to work after the question. Some work
/// because of the question.
const MAX_QUESTIONS: usize = 3;

pub(crate) struct CheckOptions {
    pub errors_only: bool,
    pub wait: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckStatus {
    /// Every language server of the file has confirmed this text.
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
            check.finish(file, progress, now >= deadline, options, cx)
        });
        if let Some(checked) = finished {
            return Ok(checked);
        }
        let time_left = deadline.saturating_duration_since(now);
        cx.background_executor()
            .timer(POLL_INTERVAL.min(time_left))
            .await;
    }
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
    pull: Option<Pull>,
    publishes_before: usize,
    /// The last publish that was seen, and since when.
    last_publish: Option<(usize, Instant)>,
}

struct Pull {
    answer: Rc<RefCell<PullAnswer>>,
    _task: Task<()>,
}

enum PullAnswer {
    Pending,
    Confirmed,
    Nothing { at: Instant, reason: String },
}

/// What a server says about the text by itself, without a check of the saved file.
enum OwnProblems {
    Confirmed,
    Missing(String),
    /// It answered, but began to load something after the question.
    Outdated,
    PullAgain(String),
}

enum Confirmation {
    /// With what the server says is wrong with itself.
    Confirmed(Option<String>),
    Missing {
        reason: String,
        is_final: bool,
    },
    NotReady(String),
    Ask,
    PullAgain(String),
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
    confirmed: Vec<String>,
    missing: Vec<Missing>,
    warnings: Vec<String>,
}

impl Check {
    async fn start(session: &ToolSession, file: &str, cx: &mut AsyncApp) -> Result<Started> {
        let begin = cx.background_executor().now();
        let place = routing::place_of(session, file, cx).await?;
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
        }))
    }

    /// Looks at each server, asks those that are ready, and says who has confirmed the text.
    fn look(&mut self, now: Instant, cx: &mut App) -> Progress {
        let version = self.file.buffer.read(cx).version();
        if version != self.text {
            // All answers so far were about another text.
            self.text = version;
            self.questions.clear();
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
            confirmed: Vec::new(),
            missing: Vec::new(),
            warnings: Vec::new(),
        };
        let mut to_ask = Vec::new();
        let mut to_pull_again = Vec::new();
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
            let missing = match server.state {
                FileServerState::Stopped => Some(not_ready("was stopped".to_string(), true)),
                FileServerState::Failed(error) => Some(not_ready(format!("failed: {error}"), true)),
                FileServerState::Starting(activity) => Some(not_ready(activity.to_string(), false)),
                FileServerState::Running(id) => match self.confirm(id, now, cx) {
                    Confirmation::Confirmed(warning) => {
                        progress
                            .warnings
                            .extend(warning.map(|warning| format!("{name} warns: {warning}")));
                        None
                    }
                    Confirmation::Missing { reason, is_final } => {
                        Some(not_confirmed(reason, is_final))
                    }
                    Confirmation::NotReady(reason) => Some(not_ready(reason, false)),
                    Confirmation::Ask => {
                        to_ask.push(id);
                        Some(not_confirmed("has not answered yet".to_string(), false))
                    }
                    Confirmation::PullAgain(reason) => {
                        to_pull_again.push(id);
                        Some(not_confirmed(reason, false))
                    }
                },
            };
            match missing {
                Some(missing) => progress.missing.push(missing),
                None => progress.confirmed.push(name),
            }
        }
        if !to_ask.is_empty() {
            self.ask(to_ask, cx);
        }
        for id in to_pull_again {
            self.pull(id, cx);
        }
        progress
    }

    fn confirm(&mut self, id: LanguageServerId, now: Instant, cx: &App) -> Confirmation {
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
        let quiet_since = *question.quiet_since.get_or_insert(now);
        let events = self.log.events_of(id);
        let may_ask_again = question.count < MAX_QUESTIONS;
        let Some(asked) = &mut question.asked else {
            return if now - quiet_since >= QUIET_BEFORE_QUESTION {
                Confirmation::Ask
            } else if question.count == 0 {
                Confirmation::NotReady("is starting".to_string())
            } else {
                Confirmation::missing("has begun to work again")
            };
        };

        let asked_at = asked.moment;
        let own_problems = match &asked.pull {
            Some(pull) => match &*pull.answer.borrow() {
                PullAnswer::Pending => OwnProblems::Missing("has not answered yet".to_string()),
                // What it says before it has loaded the project is nothing.
                PullAnswer::Confirmed if may_ask_again && events.work_started > asked_at => {
                    OwnProblems::Outdated
                }
                PullAnswer::Confirmed => OwnProblems::Confirmed,
                PullAnswer::Nothing { at, reason } => {
                    if now - *at >= PAUSE_BEFORE_NEXT_QUESTION {
                        OwnProblems::PullAgain(reason.clone())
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
                let quiet_time = if publish.version.is_some() {
                    QUIET_AFTER_ANSWER
                } else {
                    QUIET_AFTER_VAGUE_ANSWER
                };
                if publish.count > asked.publishes_before && is_for_this_text {
                    let since = match asked.last_publish {
                        Some((count, since)) if count == publish.count => since,
                        _ => now,
                    };
                    asked.last_publish = Some((publish.count, since));
                    if may_ask_again
                        && events.work_started > asked_at
                        && events
                            .work_started_at
                            .is_some_and(|started| started > since)
                    {
                        OwnProblems::Outdated
                    } else if now - since < quiet_time {
                        OwnProblems::Missing("may still send more problems".to_string())
                    } else {
                        OwnProblems::Confirmed
                    }
                } else {
                    OwnProblems::Missing("has said nothing about this text".to_string())
                }
            }
        };
        match own_problems {
            OwnProblems::Confirmed => {}
            OwnProblems::Missing(reason) => return Confirmation::missing(reason),
            OwnProblems::PullAgain(reason) => return Confirmation::PullAgain(reason),
            OwnProblems::Outdated => {
                question.asked = None;
                question.quiet_since = None;
                return Confirmation::missing("has begun to work again");
            }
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
            complaint => Confirmation::Confirmed(complaint.map(|(_, message)| message.to_string())),
        }
    }

    fn ask(&mut self, servers: Vec<LanguageServerId>, cx: &mut App) {
        let moment = self.log.next_moment();
        let is_unsaved = is_unsaved(self.file.buffer.read(cx));
        let mut pulls = Vec::new();
        for id in servers {
            let buffer = self.file.buffer.clone();
            let answers = self.lsp_store.update(cx, |lsp_store, cx| {
                lsp_store.answers_for_diagnostics(&buffer, id, cx)
            });
            let published = self.lsp_store.read(cx).last_publish(id, &self.abs_path);
            let question = self.questions.entry(id).or_default();
            question.count += 1;
            let mut publishes_before = published.count;
            if answers {
                pulls.push(id);
            } else {
                let before_this_text = self.publishes_before.get(&id).copied().unwrap_or_default();
                let has_spoken_on_its_own = question.count == 1
                    && !self.had_file_open.contains(&id)
                    && published.count > before_this_text.count;
                if has_spoken_on_its_own {
                    publishes_before = before_this_text.count;
                } else {
                    self.lsp_store.update(cx, |lsp_store, cx| {
                        lsp_store.send_text_again(&buffer, id, cx);
                    });
                }
            }
            question.asked = Some(Asked {
                moment,
                pull: None,
                publishes_before,
                last_publish: None,
            });
        }
        // Without this, `cargo check` does not run after an edit from outside. A text that is not
        // saved must not look as if it were.
        if !is_unsaved {
            self.lsp_store.update(cx, |lsp_store, cx| {
                lsp_store.on_buffer_saved(self.file.buffer.clone(), cx);
            });
        }
        for id in pulls {
            self.pull(id, cx);
        }
    }

    fn pull(&mut self, id: LanguageServerId, cx: &mut App) {
        let answer = Rc::new(RefCell::new(PullAnswer::Pending));
        let pull = self.lsp_store.update(cx, |lsp_store, cx| {
            lsp_store.pull_diagnostics_for_buffer_from(self.file.buffer.clone(), Some(id), cx)
        });
        let task = cx.spawn({
            let answer = answer.clone();
            async move |cx| {
                let result = pull.await;
                let now = cx.background_executor().now();
                *answer.borrow_mut() = match result {
                    Ok(servers) if servers.contains(&id) => PullAnswer::Confirmed,
                    Ok(_) => PullAnswer::Nothing {
                        at: now,
                        reason: "has not answered yet".to_string(),
                    },
                    Err(error) => PullAnswer::Nothing {
                        at: now,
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
            asked.pull = Some(Pull {
                answer,
                _task: task,
            });
        }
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
                code: diagnostic.code.as_ref().map(|code| match code {
                    lsp::NumberOrString::Number(number) => number.to_string(),
                    lsp::NumberOrString::String(text) => text.clone(),
                }),
            };
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        problems
    }
}

fn is_about_a_failed_check(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("check failed") || message.contains("flycheck")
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
    work_started: usize,
    work_started_at: Option<Instant>,
    check_started: usize,
    check_ended: usize,
    check_ended_at: Option<Instant>,
}

impl ServerEvents {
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
                    let mut state = state.borrow_mut();
                    let started = work
                        .difference(&state.work)
                        .map(|(id, _)| *id)
                        .collect::<HashSet<_>>();
                    state.work = work;
                    for id in started {
                        let moment = state.next_moment();
                        let events = state.servers.entry(id).or_default();
                        events.work_started = moment;
                        events.work_started_at = Some(cx.background_executor().now());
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
