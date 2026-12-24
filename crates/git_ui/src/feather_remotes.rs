//! The dialog "Git Remotes": the remotes of every repository of the project with their addresses.

use crate::{
    feather_branches_dialogs::actions_and_repository,
    feather_fields_modal::{FieldsModal, ModalField, open_after_menu},
    feather_git_actions::{Finished, GitActions, ask, is_restricted},
    feather_update::project_repositories,
};
use anyhow::{Context as _, Result, bail};
use git::repository::{ConfiguredRemote, FeatherGit};
use gpui::{
    App, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ScrollHandle, SharedString, WeakEntity, Window, actions,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::git_store::Repository;
use std::{future::Future, sync::Arc};
use ui::{ListItem, ListItemSpacing, Metrics, Tooltip, WithScrollbar as _, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

actions!(
    git,
    [
        /// Lists the remotes of the project, and adds, changes and removes them.
        ManageRemotes
    ]
);

actions!(
    git_remotes,
    [
        /// Adds a remote to the selected repository.
        AddRemote,
        /// Removes the selected remote.
        RemoveRemote,
    ]
);

const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather does not change its remotes. Trust it first.";

type Remotes = Vec<(Entity<Repository>, Vec<ConfiguredRemote>)>;

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ManageRemotes, window, cx| {
            open(workspace, window, cx);
        });
    })
    .detach();
}

fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if is_restricted(workspace.project(), cx) {
        workspace.show_error(NOT_TRUSTED, cx);
        return;
    }
    if !workspace.project().read(cx).is_local() {
        workspace.show_error("This works only for a project on this computer.", cx);
        return;
    }
    let Some((actions, _)) = actions_and_repository(workspace, cx) else {
        return;
    };
    let repositories = project_repositories(workspace, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let mut remotes = Remotes::new();
        for repository in repositories {
            let question = repository.update(cx, |repository, cx| {
                repository.feather_question(
                    |git, environment| async move { git.configured_remotes(&environment).await },
                    cx,
                )
            });
            remotes.push((repository, question.await?));
        }
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |_, cx| RemotesDialog::new(remotes, actions, cx));
        })
    })
    .detach_and_log_err(cx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Repository(usize),
    Remote { repository: usize, remote: usize },
}

pub(crate) struct RemotesDialog {
    remotes: Remotes,
    actions: Entity<GitActions>,
    rows: Vec<Row>,
    selected: usize,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

impl RemotesDialog {
    fn new(remotes: Remotes, actions: Entity<GitActions>, cx: &mut Context<Self>) -> Self {
        let mut rows = Vec::new();
        for (repository, (_, names)) in remotes.iter().enumerate() {
            if remotes.len() > 1 {
                rows.push(Row::Repository(repository));
            }
            rows.extend((0..names.len()).map(|remote| Row::Remote { repository, remote }));
        }
        Self {
            selected: rows
                .iter()
                .position(|row| matches!(row, Row::Remote { .. }))
                .unwrap_or(0),
            remotes,
            actions,
            rows,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<String> {
        self.remotes
            .iter()
            .flat_map(|(_, remotes)| remotes)
            .map(|remote| format!("{} {}", remote.name, remote.url))
            .collect()
    }

    /// The repository of the selected row, which is the only one when there are no rows.
    fn selected_repository(&self) -> Option<Entity<Repository>> {
        let index = match self.rows.get(self.selected) {
            Some(Row::Repository(repository) | Row::Remote { repository, .. }) => *repository,
            None => 0,
        };
        Some(self.remotes.get(index)?.0.clone())
    }

    fn selected_remote(&self) -> Option<(Entity<Repository>, ConfiguredRemote)> {
        let Row::Remote { repository, remote } = *self.rows.get(self.selected)? else {
            return None;
        };
        let (repository, remotes) = self.remotes.get(repository)?;
        Some((repository.clone(), remotes.get(remote)?.clone()))
    }

    fn step(&mut self, step: isize, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(step).min(last);
        self.scroll_handle.scroll_to_item(self.selected);
        cx.notify();
    }

    pub(crate) fn add(&mut self, _: &AddRemote, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.selected_repository() else {
            return;
        };
        // Most repositories call their first remote that way.
        let has_origin = self.remotes.iter().any(|(known, remotes)| {
            *known == repository && remotes.iter().any(|remote| remote.name == "origin")
        });
        let name = if has_origin { "" } else { "origin" };
        self.define(None, name.into(), String::new(), repository, window, cx);
    }

    pub(crate) fn edit(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((repository, remote)) = self.selected_remote() {
            let (name, url) = (remote.name.clone(), remote.url.clone());
            self.define(Some(remote), name, url, repository, window, cx);
        }
    }

    fn define(
        &mut self,
        remote: Option<ConfiguredRemote>,
        name: String,
        url: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = self.actions.downgrade();
        let workspace = self.actions.read(cx).workspace.clone();
        cx.emit(DismissEvent);
        open_after_menu(
            workspace,
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        if remote.is_some() {
                            "Edit Remote"
                        } else {
                            "Define Remote"
                        },
                        vec![
                            ModalField {
                                label: "Name",
                                placeholder: "origin",
                                initial_text: name,
                            },
                            ModalField {
                                label: "URL",
                                placeholder: "https://… or git@…",
                                initial_text: url,
                            },
                        ],
                        vec!["OK"],
                        move |texts, _, window, cx| {
                            let [name, url] = texts else {
                                return Ok(());
                            };
                            if name.is_empty() {
                                bail!("Remote name cannot be empty");
                            }
                            if url.is_empty() {
                                bail!("Remote URL cannot be empty");
                            }
                            let is_same = remote
                                .as_ref()
                                .is_some_and(|remote| remote.name == *name && remote.url == *url);
                            if is_same {
                                return Ok(());
                            }
                            actions.update(cx, |actions, cx| {
                                actions.define_remote(
                                    remote.clone(),
                                    name.clone(),
                                    url.clone(),
                                    repository.clone(),
                                    window,
                                    cx,
                                );
                            })
                        },
                        window,
                        cx,
                    )
                });
            },
            window,
            cx,
        );
    }

    pub(crate) fn remove(&mut self, _: &RemoveRemote, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((repository, remote)) = self.selected_remote() {
            cx.emit(DismissEvent);
            self.actions.update(cx, |actions, cx| {
                actions.remove_remote(remote, repository, window, cx);
            });
        }
    }

    fn render_row(&self, index: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let item = ListItem::new(("git-remote", index))
            .spacing(ListItemSpacing::Dense)
            .toggle_state(self.selected == index)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.selected = index;
                if event.click_count() > 1 {
                    this.edit(&Confirm, window, cx);
                }
                cx.notify();
            }));
        match row {
            Row::Repository(repository) => {
                let name = self
                    .remotes
                    .get(repository)
                    .map(|(repository, _)| repository.read(cx).display_name())
                    .unwrap_or_default();
                item.aria_label(name.clone())
                    .child(Label::new(name).color(Color::Muted))
                    .into_any_element()
            }
            Row::Remote { repository, remote } => {
                let remote = self
                    .remotes
                    .get(repository)
                    .and_then(|(_, remotes)| remotes.get(remote));
                let Some(remote) = remote else {
                    return item.into_any_element();
                };
                item.aria_label(remote.name.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div()
                                    .w(rems(9.))
                                    .flex_none()
                                    .child(Label::new(remote.name.clone()).truncate()),
                            )
                            .child(
                                Label::new(shown_url(&remote.url))
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                    )
                    .into_any_element()
            }
        }
    }
}

/// An address without the password that it can hold.
fn shown_url(url: &str) -> SharedString {
    let hidden = url.split_once("://").and_then(|(scheme, rest)| {
        let end = rest.find('/').unwrap_or(rest.len());
        let (user, host) = rest.get(..end)?.rsplit_once('@')?;
        let (name, _) = user.split_once(':')?;
        Some(format!(
            "{scheme}://{name}:•••@{host}{}",
            rest.get(end..).unwrap_or_default()
        ))
    });
    hidden.unwrap_or_else(|| url.to_string()).into()
}

impl EventEmitter<DismissEvent> for RemotesDialog {}
impl ModalView for RemotesDialog {}

impl Focusable for RemotesDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RemotesDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let has_remote = self.selected_remote().is_some();
        let rows: Vec<AnyElement> = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| self.render_row(index, *row, cx))
            .collect();
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .tab_index(0isize)
                .aria_label(label)
                .tooltip(Tooltip::text(label))
        };
        v_flex()
            .key_context("GitRemotesDialog")
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(Self::add))
            .on_action(cx.listener(Self::remove))
            .elevation_2(cx)
            .w(rems(40.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_2()
            .child(Headline::new("Git Remotes").size(HeadlineSize::XSmall))
            .child(
                h_flex()
                    .gap_0p5()
                    .child(button("remote-add", IconName::Plus, "Add…").on_click(
                        cx.listener(|this, _, window, cx| this.add(&AddRemote, window, cx)),
                    ))
                    .child(
                        button("remote-remove", IconName::Dash, "Remove…")
                            .disabled(!has_remote)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.remove(&RemoveRemote, window, cx);
                            })),
                    )
                    .child(
                        button("remote-edit", IconName::Pencil, "Edit…")
                            .disabled(!has_remote)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.edit(&Confirm, window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .key_context("GitRemotesList")
                    .track_focus(&self.focus_handle.clone().tab_index(0).tab_stop(true))
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(-1, cx)))
                    .on_action(cx.listener(Self::edit))
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        v_flex()
                            .id("git-remotes")
                            .h(rems(12.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .when(rows.is_empty(), |this| {
                                this.child(
                                    div()
                                        .p_2()
                                        .child(Label::new("No remotes").color(Color::Muted)),
                                )
                            })
                            .children(rows),
                    )
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("close", "Close")
                        .for_dialog()
                        .tab_index(0isize)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                ),
            )
    }
}

impl GitActions {
    /// Adds a remote, or changes the one that the user saw.
    fn define_remote(
        &mut self,
        remote: Option<ConfiguredRemote>,
        name: String,
        url: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = match &remote {
            Some(_) => format!("Changed the remote {name}"),
            None => format!("Added the remote {name}"),
        };
        self.change_remotes(
            done,
            None,
            repository,
            window,
            cx,
            move |git, environment| async move {
                match remote {
                    Some(remote) => git.change_remote(&remote, &name, &url, &environment).await,
                    None => git.add_remote(&name, &url, &environment).await,
                }
            },
        );
    }

    fn remove_remote(
        &mut self,
        remote: ConfiguredRemote,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut detail = format!(
            "Nothing changes on the server. Its {} here go away until you add it again.",
            match remote.branch_count {
                1 => "remote branch".to_string(),
                count => format!("{count} remote branches"),
            }
        );
        if !remote.followers.is_empty() {
            detail.push_str(&format!(
                " These branches follow none any more: {}.",
                remote.followers.join(", ")
            ));
        }
        let question = (format!("Remove remote {}?", remote.name), detail);
        self.change_remotes(
            format!("Removed the remote {}", remote.name),
            Some(question),
            repository,
            window,
            cx,
            move |git, environment| async move {
                git.remove_remote_settings(&remote, &environment).await
            },
        );
    }

    /// Runs a change and shows the dialog again, also after an error.
    fn change_remotes<Change, Fut>(
        &mut self,
        done: String,
        question: Option<(String, String)>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: Change,
    ) where
        Change: FnOnce(FeatherGit, Arc<collections::HashMap<String, String>>) -> Fut + 'static,
        Fut: Future<Output = Result<()>> + 'static,
    {
        if self.is_running() {
            self.explain(
                gpui::PromptLevel::Warning,
                "Another Git operation is running",
                "Wait until it has ended. The remotes were not changed.",
                window,
                cx,
            );
            return;
        }
        let workspace: WeakEntity<Workspace> = self.workspace.clone();
        self.perform(
            "remote",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let is_confirmed = match question {
                    Some((title, detail)) => ask(&title, &detail, "Remove", cx).await?,
                    None => true,
                };
                let changed = if is_confirmed {
                    let job = repository.update(cx, |repository, _| {
                        repository.feather_job("change remotes", None, change)
                    });
                    job.await.context("The Git job was dropped")?
                } else {
                    Ok(())
                };
                repository.update(cx, |repository, cx| repository.rescan(cx));
                workspace
                    .update_in(cx, |workspace, window, cx| open(workspace, window, cx))
                    .log_err();
                changed?;
                if is_confirmed {
                    Finished::message(done)
                } else {
                    Ok(Finished::Nothing)
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_password_is_not_shown() {
        for (url, shown) in [
            (
                "https://me:secret@example.com/a.git",
                "https://me:•••@example.com/a.git",
            ),
            (
                "https://me@example.com/a.git",
                "https://me@example.com/a.git",
            ),
            ("git@example.com:me/a.git", "git@example.com:me/a.git"),
            ("https://example.com/a:b@c", "https://example.com/a:b@c"),
        ] {
            assert_eq!(shown_url(url), shown);
        }
    }
}
