//! The dialog that removes the worktree of a session. It names everything that would be lost.

use std::path::PathBuf;

use agent_ui::{
    AgentPanel, terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::ThreadMetadataStore,
};
use anyhow::{Context as _, Result};
use git_ui_core::feather_session_records::{SessionRecord, SessionRepository, forget_worktree};
use gpui::{
    AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ScrollHandle, Task, TaskExt as _, WeakEntity, Window,
};
use project::git_store::Repository;
use ui::{
    KeyBinding, Metrics, Modal, ModalFooter, ModalHeader, SwitchField, ToggleState, prelude::*,
};
use util::{ResultExt as _, path_list::PathList};
use workspace::{ModalView, MultiWorkspace, RemovalIntent, Workspace};
use zed_actions::feather_sessions::RemoveSession;

use crate::{
    remove::{Losses, find_losses, remove_worktree},
    review::{in_front, show_not_a_session},
    session::{folder_name, open_session, show_message, with_git},
    session_changes::shown_workspace,
    session_git::SessionGit,
};

const WIDTH_REMS: f32 = 40.;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &RemoveSession, window, cx| {
        in_front(workspace, window, cx, |target, window, cx| {
            open_dialog(&target.owner, window, cx);
        });
    });
}

/// Asks here, whatever project the session belongs to. No workspace of the window may be updating.
pub fn open_dialog(owner: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let Some(shown) = shown_workspace(window, cx) else {
        return;
    };
    let Some(session) = open_session(owner.read(cx), cx) else {
        return show_not_a_session(window, cx);
    };
    let repositories = owner
        .read(cx)
        .project()
        .read(cx)
        .repositories(cx)
        .values()
        .filter_map(|repository| {
            let folder = repository.read(cx).work_directory_abs_path.clone();
            let part = session.record.repository_at(&folder)?.clone();
            Some((part, repository.clone()))
        })
        .collect::<Vec<_>>();
    let handle = owner.downgrade();
    shown.update(cx, |workspace, cx| {
        workspace.toggle_modal(window, cx, |_, cx| {
            RemoveModal::new(handle, session.record, repositories, cx)
        });
    });
}

/// A worktree of the session.
#[derive(Clone)]
struct Part {
    session: SessionRepository,
    git: SessionGit,
    /// A checkout that stays, for the commands that remove this one.
    remaining_checkout: PathBuf,
    losses: Losses,
}

pub(crate) struct RemoveModal {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    record: SessionRecord,
    /// `None` while the worktrees are looked at.
    parts: Option<Result<Vec<Part>, SharedString>>,
    with_branch: bool,
    is_busy: bool,
    scroll_handle: ScrollHandle,
    _loading: Task<()>,
}

impl RemoveModal {
    fn new(
        workspace: WeakEntity<Workspace>,
        record: SessionRecord,
        repositories: Vec<(SessionRepository, Entity<Repository>)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let tasks = repositories
            .into_iter()
            .map(|(session, repository)| {
                let remaining_checkout = repository
                    .read(cx)
                    .main_worktree_abs_path()
                    .map_or_else(|| session.source_path.clone(), |path| path.to_path_buf());
                with_git(
                    &repository,
                    "find_session_losses",
                    move |git| async move {
                        Ok(Part {
                            losses: find_losses(&git, &session.branch).await?,
                            session,
                            git,
                            remaining_checkout,
                        })
                    },
                    cx,
                )
            })
            .collect::<Vec<_>>();
        let loading = cx.spawn(async move |this, cx| {
            let mut found = Vec::new();
            let mut failure = None;
            for task in tasks {
                match task.await {
                    Ok(part) => found.push(part),
                    Err(error) => {
                        failure = Some(SharedString::from(format!("{error:#}")));
                        break;
                    }
                }
            }
            let parts = match failure {
                Some(failure) => Err(failure),
                None => Ok(found),
            };
            this.update(cx, |this, cx| {
                // The branch goes along when nothing is lost with it.
                this.with_branch = parts.as_ref().is_ok_and(|parts| {
                    parts
                        .iter()
                        .all(|part| part.losses.commits.is_empty() || part.session.brought_back)
                });
                this.parts = Some(parts);
                cx.notify();
            })
            .log_err();
        });
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            record,
            parts: None,
            with_branch: false,
            is_busy: false,
            scroll_handle: ScrollHandle::new(),
            _loading: loading,
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let Some(Ok(parts)) = self.parts.clone() else {
            return;
        };
        self.is_busy = true;
        let workspace = self.workspace.clone();
        let record = self.record.clone();
        let with_branch = self.with_branch;
        // Detached from the dialog, which closes together with the session.
        window
            .spawn(cx, async move |cx| {
                let result = remove_session(&workspace, record, parts, with_branch, cx).await;
                cx.update(|window, cx| match result {
                    Ok(true) => {
                        show_message("The worktree of the session is gone.", false, window, cx);
                    }
                    Ok(false) => {}
                    Err(error) => show_message(
                        format!("The worktree was not removed. {error:#}"),
                        true,
                        window,
                        cx,
                    ),
                })
            })
            .detach_and_log_err(cx);
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn sentences(&self) -> Vec<(String, Color)> {
        let parts = match &self.parts {
            None => return vec![("Looking at the worktree…".to_string(), Color::Muted)],
            Some(Err(error)) => return vec![(error.to_string(), Color::Error)],
            Some(Ok(parts)) => parts,
        };
        let mut sentences = vec![(
            "The conversation moves to the history. This cannot be undone:".to_string(),
            Color::Default,
        )];
        for part in parts {
            sentences.push((
                format!(
                    "The folder {} is deleted.",
                    part.session.worktree_path.display()
                ),
                Color::Default,
            ));
            let losses = &part.losses;
            // A folder that is ignored as a whole hides the names of the files copied into it.
            let copied = part
                .session
                .copied_files
                .iter()
                .filter(|file| {
                    !losses.ignored.contains(file) && part.git.folder().join(file).exists()
                })
                .cloned()
                .collect::<Vec<_>>();
            for (heading, files) in [
                ("Changes that are in no commit are lost:", &losses.changed),
                (
                    "New files that are in no commit are lost:",
                    &losses.untracked,
                ),
                ("Ignored files are lost:", &losses.ignored),
                ("Files copied into the session are lost:", &copied),
            ] {
                if files.is_empty() {
                    continue;
                }
                sentences.push((heading.to_string(), Color::Warning));
                sentences.extend(
                    files
                        .iter()
                        .map(|file| (format!("    {file}"), Color::Muted)),
                );
            }
            if !losses.commits.is_empty() {
                let heading = if part.session.brought_back {
                    format!(
                        "These commits are only on “{}”. Their changes were brought back:",
                        part.session.branch
                    )
                } else if self.with_branch {
                    format!(
                        "These commits are only on “{}” and are lost with it:",
                        part.session.branch
                    )
                } else {
                    format!(
                        "These commits are only in this session. Those on “{}” stay with the \
                         branch:",
                        part.session.branch
                    )
                };
                sentences.push((heading, Color::Warning));
                sentences.extend(
                    losses
                        .commits
                        .iter()
                        .map(|commit| (format!("    {commit}"), Color::Muted)),
                );
            }
            if losses.is_empty() && copied.is_empty() {
                sentences.push((
                    format!(
                        "Everything in {} is also somewhere else.",
                        folder_name(&part.session.worktree_path)
                    ),
                    Color::Muted,
                ));
            }
        }
        sentences
    }
}

/// Closes the session and removes its worktrees. Returns false when the user kept it open.
async fn remove_session(
    workspace: &WeakEntity<Workspace>,
    mut record: SessionRecord,
    parts: Vec<Part>,
    with_branch: bool,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let workspace = workspace.upgrade().context("The session is closed.")?;
    let closed = cx.update(|window, cx| {
        let multi_workspace = window.root::<MultiWorkspace>().flatten()?;
        Some(multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.remove([workspace.clone()], RemovalIntent::KeepProject, window, cx)
        }))
    })?;
    if !closed.context("The window has no projects.")?.await? {
        return Ok(false);
    }
    // The agents and terminals of the session hold its folder open until they end.
    cx.update(|window, cx| {
        end_conversations(&workspace, &parts, window, cx);
    })?;
    drop(workspace);

    for part in parts {
        let worktree_path = part.session.worktree_path.clone();
        cx.background_executor()
            .spawn(async move {
                remove_worktree(
                    &part.git.in_folder(&part.remaining_checkout),
                    &part.git,
                    &part.session.branch,
                    &part.losses,
                    with_branch,
                )
                .await
            })
            .await?;
        cx.update(|_, cx| forget_worktree(&record, &worktree_path, cx))?
            .await?;
        record
            .repositories
            .retain(|repository| repository.worktree_path != worktree_path);
    }
    Ok(true)
}

fn end_conversations(
    workspace: &Entity<Workspace>,
    parts: &[Part],
    window: &mut Window,
    cx: &mut App,
) {
    let folders = PathList::new(
        &parts
            .iter()
            .map(|part| part.session.worktree_path.clone())
            .collect::<Vec<_>>(),
    );
    if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
        panel.update(cx, |panel, cx| {
            for terminal in panel.terminals(cx) {
                panel.close_terminal_without_activating_draft(terminal.id, window, cx);
            }
        });
    }
    if let Some(store) = TerminalThreadMetadataStore::try_global(cx) {
        store.update(cx, |store, cx| {
            let terminals = store
                .entries_for_path(&folders, None)
                .map(|metadata| metadata.terminal_id)
                .collect::<Vec<_>>();
            for terminal in terminals {
                store.delete(terminal, cx);
            }
        });
    }
    if let Some(store) = ThreadMetadataStore::try_global(cx) {
        store.update(cx, |store, cx| {
            let threads = store
                .entries_for_path(&folders, None)
                .map(|metadata| metadata.thread_id)
                .collect::<Vec<_>>();
            for thread in threads {
                store.archive(thread, None, cx);
            }
        });
    }
}

impl EventEmitter<DismissEvent> for RemoveModal {}

impl Focusable for RemoveModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for RemoveModal {}

impl Render for RemoveModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_remove = !self.is_busy && matches!(self.parts, Some(Ok(_)));
        let form =
            v_flex()
                .w_full()
                .flex_none()
                .px(Metrics::get(cx).dialog_inset_x.rems())
                .pb(Metrics::get(cx).dialog_inset_y.rems())
                .gap_3()
                .child(
                    v_flex()
                        .w_full()
                        .gap(Metrics::get(cx).dialog_row_gap.rems())
                        .children(self.sentences().into_iter().map(|(text, color)| {
                            Label::new(text).size(LabelSize::Small).color(color)
                        })),
                )
                .child(
                    SwitchField::new(
                        "remove-session-branch",
                        Some("Delete the branch as well"),
                        None,
                        ToggleState::from(self.with_branch),
                        cx.listener(|this, state: &ToggleState, _, cx| {
                            this.with_branch = *state == ToggleState::Selected;
                            cx.notify();
                        }),
                    )
                    .tab_index(0),
                );
        v_flex()
            .id("remove-session")
            .key_context("FeatherSession")
            .w(rems(WIDTH_REMS))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                Modal::new("remove-session-modal", Some(self.scroll_handle.clone()))
                    .header(
                        ModalHeader::new()
                            .headline("Remove Worktree")
                            .description(self.record.title.clone())
                            .show_dismiss_button(true),
                    )
                    .child(form)
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap(Metrics::get(cx).dialog_button_gap.rems())
                                .child(
                                    Button::new("remove-session-cancel", "Keep")
                                        .for_dialog()
                                        .tab_index(0_isize)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.cancel(&menu::Cancel, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("remove-session-start", "Remove")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .tab_index(0_isize)
                                        .loading(self.is_busy)
                                        .disabled(!can_remove)
                                        .key_binding(KeyBinding::for_action(&menu::Confirm, cx))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm(&menu::Confirm, window, cx);
                                        })),
                                ),
                        ),
                    ),
            )
    }
}
