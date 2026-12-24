//! Amending the last commit or an earlier one that is not pushed, and the author of a commit.

use super::{CommitPanel, shortened};
use crate::{SetAuthor, ToggleAmend};
use anyhow::{Context as _, Result, ensure};
use git::repository::{RepoPath, UnpushedCommit};
use gpui::{App, Context, Entity, WeakEntity, Window};
use ui::ContextMenu;
use util::ResultExt as _;

pub(super) struct Amend {
    pub previous_text: String,
    /// The message as it was in the commit, to tell whether the user has changed it.
    loaded_text: String,
    pub files: Vec<(char, RepoPath)>,
    /// `None` for the last commit.
    pub target: Option<UnpushedCommit>,
    /// The commits to choose from, the last one first.
    commits: Vec<UnpushedCommit>,
}

impl CommitPanel {
    pub(crate) fn toggle_amend(
        &mut self,
        _: &ToggleAmend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(amend) = self.amend.take() {
            self.set_message(&amend.previous_text, window, cx);
            self.rebuild_rows(cx);
            return;
        }
        let message = self
            .project
            .read(cx)
            .active_repository(cx)
            .and_then(|repository| repository.read(cx).head_commit.clone())
            .map(|commit| commit.message);
        let Some(message) = message else {
            self.show_error("There is no commit to amend.", cx);
            return;
        };
        self.amend = Some(Amend {
            previous_text: self.message(cx),
            loaded_text: message.trim_end().to_string(),
            files: Vec::new(),
            target: None,
            commits: Vec::new(),
        });
        self.set_message(message.trim_end(), window, cx);
        self.load_amended_files(cx);
        self.load_amendable_commits(cx);
        self.rebuild_rows(cx);
    }

    pub(crate) fn is_amending(&self) -> bool {
        self.amend.is_some()
    }

    fn load_amended_files(&mut self, cx: &mut Context<Self>) {
        let commit = self
            .amend
            .as_ref()
            .and_then(|amend| amend.target.as_ref())
            .map(|target| target.sha.clone());
        let files = self.changes.update(cx, |changes, cx| {
            changes.files_of_commit(commit.clone(), cx)
        });
        let live = self.live.clone();
        cx.spawn(async move |_, cx| {
            let files = files.await;
            live.update(cx, |this, cx| {
                // Another commit may have been chosen since.
                let Some(amend) = this.amend.as_mut().filter(|amend| {
                    amend.target.as_ref().map(|target| &target.sha) == commit.as_ref()
                }) else {
                    return;
                };
                match files {
                    Ok(files) => amend.files = files,
                    Err(error) => this.show_error(format!("{error:#}"), cx),
                }
                this.rebuild_rows(cx);
            })
            .log_err();
        })
        .detach();
    }

    fn load_amendable_commits(&mut self, cx: &mut Context<Self>) {
        let commits = self
            .changes
            .update(cx, |changes, cx| changes.unpushed_commits(cx));
        let live = self.live.clone();
        cx.spawn(async move |_, cx| {
            let commits = commits.await;
            live.update(cx, |this, cx| {
                if let (Some(amend), Some(commits)) = (&mut this.amend, commits.log_err()) {
                    amend.commits = commits;
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }

    /// Whether there is an earlier commit to choose.
    pub(super) fn can_choose_amended(&self) -> bool {
        self.amend
            .as_ref()
            .is_some_and(|amend| amend.commits.len() > 1)
    }

    pub(super) fn amended_label(&self) -> String {
        match self.amend.as_ref().and_then(|amend| amend.target.as_ref()) {
            Some(target) => shortened(target.subject()),
            None => "last commit".to_string(),
        }
    }

    /// The position counts from the last commit.
    pub(crate) fn amend_commit_at(
        &mut self,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.message(cx);
        let Some(amend) = &mut self.amend else {
            return;
        };
        let Some(commit) = amend.commits.get(position).cloned() else {
            return;
        };
        // A message that the user has changed stays.
        let is_unchanged = text == amend.loaded_text || text.trim().is_empty();
        let message = commit.message.clone();
        amend.loaded_text = message.clone();
        amend.target = (position > 0).then_some(commit);
        amend.files.clear();
        if is_unchanged {
            self.set_message(&message, window, cx);
        }
        self.load_amended_files(cx);
        self.rebuild_rows(cx);
    }

    pub(super) fn amended_commit_menu(
        this: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let commits: Vec<String> = this
            .read_with(cx, |this, _| {
                this.amend
                    .iter()
                    .flat_map(|amend| &amend.commits)
                    .map(|commit| shortened(commit.subject()))
                    .collect()
            })
            .log_err()?;
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            commits.into_iter().enumerate().fold(
                menu.header("Commits That Are Not Pushed"),
                |menu, (position, subject)| {
                    let this = this.clone();
                    menu.entry(subject, None, move |window, cx| {
                        this.update(cx, |this, cx| this.amend_commit_at(position, window, cx))
                            .log_err();
                    })
                },
            )
        }))
    }

    pub(super) fn ask_for_author(
        &mut self,
        _: &SetAuthor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self
            .author
            .as_ref()
            .map(|(name, email)| format!("{name} <{email}>"))
            .unwrap_or_default();
        self.ask_for_name(
            "Author of the Commit: Name <Email>",
            "Set",
            &text,
            |this, text, cx| match parse_author(&text) {
                Ok(author) => {
                    this.author = Some(author);
                    cx.notify();
                }
                Err(error) => this.show_error(error.to_string(), cx),
            },
            window,
            cx,
        );
    }
}

pub(super) fn parse_author(text: &str) -> Result<(String, String)> {
    let (name, email) = text
        .trim()
        .strip_suffix('>')
        .and_then(|text| text.split_once('<'))
        .context("Write the author as Name <email>.")?;
    let (name, email) = (name.trim(), email.trim());
    ensure!(
        !name.is_empty() && !email.is_empty() && !email.contains(['<', '>']),
        "Write the author as Name <email>."
    );
    Ok((name.to_string(), email.to_string()))
}
