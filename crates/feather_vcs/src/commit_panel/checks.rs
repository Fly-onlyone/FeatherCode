//! What runs before a commit: reformatting, organizing imports and looking for new TODO comments.
//! Something the user should decide about stops the commit, and the message stays.

use super::{CommitPanel, Notice, names_of};
use crate::{
    changelists::ChangeKind,
    changes::{ChangedFile, Changes, ChosenChanges},
    messages::CommitChecks,
};
use anyhow::Result;
use collections::HashSet;
use gpui::{AsyncApp, Context, Entity, Window};
use language::Buffer;
use lsp::CodeActionKind;
use project::{
    Project,
    lsp_store::{FormatTrigger, LspFormatTarget},
};
use util::ResultExt as _;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct CheckReport {
    /// Comments in lines that the commit adds.
    pub todos: Vec<String>,
    pub problems: Vec<String>,
    /// What the user should know, but need not decide about.
    pub notes: Vec<String>,
}

impl CheckReport {
    fn stops_the_commit(&self) -> bool {
        !self.todos.is_empty() || !self.problems.is_empty()
    }

    fn into_notice(self, is_pushed: bool) -> Notice {
        let mut text = Vec::new();
        match self.todos.len() {
            0 => {}
            1 => text.push("1 new TODO was found.".to_string()),
            count => text.push(format!("{count} new TODOs were found.")),
        }
        match self.problems.len() {
            0 => {}
            1 => text.push("1 check failed.".to_string()),
            count => text.push(format!("{count} checks failed.")),
        }
        text.push("Nothing is committed yet.".to_string());
        Notice {
            is_error: true,
            text: text.join(" ").into(),
            details: Some(
                self.problems
                    .into_iter()
                    .chain(self.todos)
                    .chain(self.notes)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            commit_anyway: Some(is_pushed),
        }
    }
}

impl CommitPanel {
    /// Runs the checks and then goes on with the commit, or shows why it does not.
    pub(super) fn check_before_commit(
        &mut self,
        chosen: Vec<ChosenChanges>,
        is_pushed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let changes = self.changes.clone();
        let checks = self.messages.checks();
        self.busy = Some("Running commit checks…");
        self.notice = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let report = run_checks(chosen, checks, project, changes, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match report {
                    Ok(report) if report.stops_the_commit() => {
                        this.notice = Some(report.into_notice(is_pushed));
                        cx.notify();
                    }
                    Ok(report) => {
                        this.check_notes = report.notes;
                        this.commit_ticked(is_pushed, window, cx);
                    }
                    Err(error) => {
                        this.notice = Some(
                            CheckReport {
                                problems: vec![format!("{error:#}")],
                                ..CheckReport::default()
                            }
                            .into_notice(is_pushed),
                        );
                        cx.notify();
                    }
                }
            })
            .log_err();
        })
        .detach();
    }
}

async fn run_checks(
    chosen: Vec<ChosenChanges>,
    checks: CommitChecks,
    project: Entity<Project>,
    changes: Entity<Changes>,
    cx: &mut AsyncApp,
) -> Result<CheckReport> {
    let mut report = CheckReport::default();
    if checks.reformats || checks.organizes_imports {
        // Both can touch every line, and then nobody knows any more which ones were ticked.
        let partial: HashSet<String> = chosen
            .iter()
            .flat_map(ChosenChanges::partial_files)
            .map(|file| file.path.clone())
            .collect();
        let mut changed = Vec::new();
        for file in chosen.iter().flat_map(ChosenChanges::files) {
            if file.kind == ChangeKind::Deleted || file.status.is_conflicted() {
                continue;
            }
            if partial.contains(&file.path) {
                report.notes.push(format!(
                    "{} is committed in part, so it was not reformatted.",
                    file.repo_path.as_unix_str()
                ));
                continue;
            }
            // What cannot be opened as text has nothing to reformat.
            let Some(buffer) = open(file, &project, cx).await else {
                continue;
            };
            match rewrite(&buffer, checks, &project, cx).await {
                Ok(true) => changed.push(file.repo_path.as_unix_str().to_string()),
                Ok(false) => {}
                Err(error) => report.problems.push(format!(
                    "{} was not reformatted: {error:#}",
                    file.repo_path.as_unix_str()
                )),
            }
        }
        if !changed.is_empty() {
            report.notes.push(format!(
                "The checks changed these files:\n{}",
                names_of(changed.iter().map(String::as_str))
            ));
        }
    }
    if checks.looks_for_todos {
        for changes_of_repository in chosen {
            let files = changes
                .update(cx, |changes, cx| {
                    changes.added_lines(changes_of_repository, cx)
                })
                .await?;
            for (file, lines) in files {
                let Some(buffer) = open(&file, &project, cx).await else {
                    continue;
                };
                let items = feather_todo::todo_items(buffer, &project, cx).await;
                report.todos.extend(
                    items
                        .into_iter()
                        .filter(|(row, _)| {
                            lines
                                .as_ref()
                                .is_none_or(|lines| lines.contains(&(*row as usize)))
                        })
                        .map(|(row, text)| {
                            format!("{}, line {}: {text}", file.repo_path.as_unix_str(), row + 1)
                        }),
                );
            }
        }
    }
    Ok(report)
}

async fn open(
    file: &ChangedFile,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> Option<Entity<Buffer>> {
    let project_path = file.repository.read_with(cx, |repository, cx| {
        repository.repo_path_to_project_path(&file.repo_path, cx)
    })?;
    project
        .update(cx, |project, cx| project.open_buffer(project_path, cx))
        .await
        .log_err()
}

/// Gives whether the file is another one afterwards.
async fn rewrite(
    buffer: &Entity<Buffer>,
    checks: CommitChecks,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let before = buffer.read_with(cx, |buffer, _| buffer.text_snapshot());
    let buffers = || HashSet::from_iter([buffer.clone()]);
    if checks.organizes_imports {
        project
            .update(cx, |project, cx| {
                project.apply_code_action_kind(
                    buffers(),
                    CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                    true,
                    cx,
                )
            })
            .await?;
    }
    if checks.reformats {
        project
            .update(cx, |project, cx| {
                project.format(
                    buffers(),
                    LspFormatTarget::Buffers,
                    true,
                    FormatTrigger::Manual,
                    cx,
                )
            })
            .await?;
    }
    let (is_dirty, is_changed) = buffer.read_with(cx, |buffer, _| {
        (buffer.is_dirty(), buffer.text() != before.text())
    });
    if is_dirty {
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await?;
    }
    Ok(is_changed)
}
