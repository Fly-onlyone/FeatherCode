//! What the log and the stashes need from the Commit window: the tab "Stash", the message of a
//! fixup, and the changes of a commit that was undone.

use super::{CommitPanel, FixupTarget, Notice, PanelTab};
use crate::{
    ToggleAmend,
    changes::{ChosenChanges, key_of},
};
use anyhow::{Result, anyhow, bail};
use collections::BTreeMap;
use git_ui::{
    feather_stash::{StashChanges, open_stash_dialog},
    git_panel::feather_commit_window::uses_commit_window,
};
use gpui::{App, Context, Div, FocusHandle, Focusable as _, Stateful, Task, Window};
use project::git_store::RepositoryId;
use std::time::Duration;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::Workspace;
use zed_actions::{
    feather_history::{KeepUndoneCommit, WriteCommitMessage},
    git::ViewStash,
};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const POLL_COUNT: usize = 50;

pub(super) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ViewStash, window, cx| {
        if !uses_commit_window(workspace.project().read(cx), cx) {
            cx.propagate();
            return;
        }
        if let Some(panel) = workspace.focus_panel::<CommitPanel>(window, cx) {
            panel.update(cx, |panel, cx| panel.show_tab(PanelTab::Stash, window, cx));
        }
    });
    workspace.register_action(|workspace, _: &git::StashAll, window, cx| {
        if uses_commit_window(workspace.project().read(cx), cx) {
            open_stash_dialog(workspace, window, cx);
        } else {
            cx.propagate();
        }
    });
    workspace.register_action(|workspace, _: &StashChanges, window, cx| {
        open_stash_dialog(workspace, window, cx);
    });
    workspace.register_action(|workspace, action: &WriteCommitMessage, window, cx| {
        if let Some(panel) = workspace.focus_panel::<CommitPanel>(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.write_message(action, window, cx);
            });
        }
    });
    workspace.register_action(|workspace, action: &KeepUndoneCommit, window, cx| {
        if let Some(panel) = workspace.panel::<CommitPanel>(cx) {
            panel.update(cx, |panel, cx| {
                panel.keep_undone_commit(action.clone(), window, cx);
            });
        }
    });
}

impl CommitPanel {
    pub(super) fn focus_handle_of_tab(&self, cx: &App) -> FocusHandle {
        match self.tab {
            PanelTab::Stash => self.stash.focus_handle(cx),
            _ => self.list_focus_handle.clone(),
        }
    }

    pub(super) fn show_tab(&mut self, tab: PanelTab, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(tab, cx);
        self.focus_handle_of_tab(cx).focus(window, cx);
    }

    /// The stashes have their own list, toolbar and buttons.
    pub(super) fn render_stash_tab(
        &self,
        panel: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        panel
            .on_action(cx.listener(|this, _: &crate::ShowCommitTab, window, cx| {
                this.show_tab(PanelTab::Commit, window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ShowShelfTab, window, cx| {
                this.show_tab(PanelTab::Shelf, window, cx);
            }))
            .child(self.render_tabs(cx))
            .children(self.render_operations(cx))
            .child(div().flex_1().min_h_0().w_full().child(self.stash.clone()))
    }

    fn write_message(
        &mut self,
        action: &WriteCommitMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = action.message.as_str();
        self.set_tab(PanelTab::Commit, cx);
        if self.is_amending() {
            self.toggle_amend(&ToggleAmend, window, cx);
        }
        if !self.changes.read(cx).has_ticks() {
            self.changes
                .update(cx, |changes, cx| changes.tick_active_list(cx));
        }
        let draft = self.message(cx);
        if !draft.trim().is_empty() && draft.trim() != message.trim() {
            self.messages.remember(&draft);
            self.save_messages_later(cx);
            self.notice = Some(Notice {
                is_error: false,
                text: "The message that was here is in the message history.".into(),
                details: None,
                commit_anyway: None,
            });
        }
        self.set_message(message, window, cx);
        self.fixup_target = Some(FixupTarget {
            repository: RepositoryId::from_proto(action.repository_id),
            sha: action.target.clone(),
            subject: message.to_string(),
        });
        self.editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The commit that the message is about, as long as its first line still says so.
    pub(super) fn fixup_target(&self, cx: &App) -> Option<&FixupTarget> {
        let target = self.fixup_target.as_ref()?;
        let is_meant = self.message(cx).trim().lines().next() == Some(target.subject.as_str());
        (is_meant && !self.is_amending()).then_some(target)
    }

    /// Asks again before anything is committed: the target can be pushed or rewritten by now.
    pub(super) fn check_fixup_target(
        &self,
        target: &FixupTarget,
        chosen: &[ChosenChanges],
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let [chosen] = chosen else {
            return Task::ready(Err(anyhow!(
                "Tick only changes of the repository whose commit they go into."
            )));
        };
        if chosen.repository_id != target.repository {
            return Task::ready(Err(anyhow!(
                "Tick changes of the repository whose commit they go into."
            )));
        }
        let sha = target.sha.clone();
        chosen.repository.update(cx, |repository, cx| {
            repository.feather_question(
                move |git, environment| async move {
                    match git.editable_history(&environment).await?.refusal(&sha) {
                        Some(refusal) => bail!(refusal),
                        None => Ok(()),
                    }
                },
                cx,
            )
        })
    }

    fn keep_undone_commit(
        &mut self,
        undone: KeepUndoneCommit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_list = self.changes.read(cx).lists().active().name.clone();
        let target = undone.changelist.unwrap_or_else(|| active_list.clone());
        if target != active_list {
            if self.messages.draft(&target).is_none_or(str::is_empty) {
                self.messages.set_draft(&target, &undone.message);
                self.save_messages_later(cx);
            }
        } else if self.message(cx).trim().is_empty() && !self.is_amending() {
            self.set_message(&undone.message, window, cx);
        }
        if target == active_list {
            // New changes go there by themselves.
            return;
        }

        let paths: Vec<String> = undone.paths.iter().map(|path| key_of(path)).collect();
        cx.spawn(async move |this, cx| {
            let moved: Result<()> = async {
                let list = |this: &Self, cx: &App| {
                    this.changes
                        .read(cx)
                        .lists()
                        .lists()
                        .iter()
                        .find(|list| list.name == target)
                        .map(|list| list.id.clone())
                };
                if this.read_with(cx, |this, cx| list(this, cx))?.is_none() {
                    this.update(cx, |this, cx| {
                        this.changes
                            .update(cx, |changes, cx| changes.create_list(target.clone(), cx))
                    })?
                    .await?;
                }
                // The changes are known once Git has been asked again.
                for _ in 0..POLL_COUNT {
                    let are_known = this.read_with(cx, |this, cx| {
                        let changes = this.changes.read(cx);
                        paths.iter().all(|path| changes.file(path).is_some())
                    })?;
                    if are_known {
                        break;
                    }
                    cx.background_executor().timer(POLL_INTERVAL).await;
                }
                let moves = this.update(cx, |this, cx| {
                    let Some(target) = list(this, cx) else {
                        return Vec::new();
                    };
                    let mut sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    for path in &paths {
                        let changes = this.changes.read(cx);
                        let source = changes.lists().list_of(path).id.clone();
                        if source != target {
                            sources.entry(source).or_default().push(path.clone());
                        }
                    }
                    sources
                        .into_iter()
                        .map(|(source, paths)| {
                            this.changes.update(cx, |changes, cx| {
                                changes.move_files(paths, &source, target.clone(), cx)
                            })
                        })
                        .collect::<Vec<_>>()
                })?;
                for files_moved in moves {
                    files_moved.await?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = moved {
                this.update(cx, |this, cx| {
                    this.show_error(
                        format!("The changes stayed in the active changelist: {error:#}"),
                        cx,
                    );
                })
                .log_err();
            }
        })
        .detach();
    }
}
