//! The buttons of the log: refresh, fetch, cherry-pick, go to a commit, and what the log shows.

use super::{GitWindow, Log};
use crate::{
    feather_fields_modal::{FieldsModal, ModalField, open_after_menu},
    feather_log_repositories::LogRepository,
    git_graph::{CherryPickCommits, DIFFERENT_REPOSITORIES, LogCommit},
    picker_prompt,
};
use db::kvp::KeyValueStore;
use git::{Oid, feather_log::LogFilter};
use gpui::{Action, Anchor, App, Context, Entity, Focusable as _, PromptLevel, Window, actions};
use serde::{Deserialize, Serialize};
use std::str::FromStr as _;
use ui::{ContextMenu, PopoverMenu, ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;

actions!(
    git_graph,
    [
        /// Reads the log again.
        RefreshLog,
        /// Asks for a hash, a branch or a tag and selects its commit in the log.
        GoToReference,
    ]
);

const VIEW_NAMESPACE: &str = "feather_git_log_view";
const VIEW_KEY: &str = "options";

/// How the log looks, for all repositories. The default is the log with everything in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LogViewOptions {
    /// Children come right above their parents, whatever their dates are.
    pub is_topological: bool,
    /// Only the most important branch or tag of a commit has its name in the list.
    pub compact_references: bool,
    pub hides_tag_names: bool,
    /// A line is drawn only next to one of its commits.
    pub hides_long_edges: bool,
    pub highlights_mine: bool,
    pub highlights_merges: bool,
    pub highlights_current_branch: bool,
}

impl LogViewOptions {
    pub(super) fn load(cx: &App) -> Self {
        KeyValueStore::global(cx)
            .scoped(VIEW_NAMESPACE)
            .read(VIEW_KEY)
            .log_err()
            .flatten()
            .and_then(|options| serde_json::from_str(&options).log_err())
            .unwrap_or_default()
    }

    fn save(self, cx: &App) {
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            let options = serde_json::to_string(&self)?;
            store
                .scoped(VIEW_NAMESPACE)
                .write(VIEW_KEY.to_string(), options)
                .await
        });
    }
}

impl GitWindow {
    pub(super) fn refresh_log(&mut self, _: &RefreshLog, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(log) = &self.log {
            for repository in &log.repositories {
                repository
                    .entity
                    .update(cx, |repository, cx| repository.rescan(cx));
            }
        }
    }

    fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(log) = &self.log else {
            return;
        };
        if log.repositories.len() > 1 {
            let repositories = log.repositories.clone();
            self.actions.update(cx, |actions, cx| {
                actions.fetch_everywhere(repositories, window, cx);
            });
        } else {
            window.dispatch_action(git::Fetch.boxed_clone(), cx);
        }
    }

    pub(crate) fn change_view(
        &mut self,
        change: impl FnOnce(&mut LogViewOptions),
        cx: &mut Context<Self>,
    ) {
        let Some(log) = &self.log else {
            return;
        };
        let mut options = log.graph.read(cx).view_options();
        change(&mut options);
        options.save(cx);
        log.graph
            .update(cx, |graph, cx| graph.set_view_options(options, cx));
        cx.notify();
    }

    pub(super) fn ask_for_reference(
        &mut self,
        _: &GoToReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.log.is_none() {
            return;
        }
        let this = cx.weak_entity();
        open_after_menu(
            self.workspace.clone(),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        "Go to Hash/Branch/Tag",
                        vec![ModalField {
                            label: "Enter hash or branch/tag name:",
                            placeholder: "main",
                            initial_text: String::new(),
                        }],
                        vec!["Go To"],
                        move |texts, _, window, cx| {
                            let name = texts.first().cloned().unwrap_or_default();
                            anyhow::ensure!(!name.is_empty(), "Enter a hash, a branch or a tag");
                            this.update(cx, |this, cx| this.go_to_reference(name, window, cx))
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

    pub(crate) fn go_to_reference(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(log) = &self.log else {
            return;
        };
        let graph = log.graph.clone();
        let has_several = log.repositories.len() > 1;
        let questions = log
            .repositories
            .iter()
            .map(|repository| {
                let name = name.clone();
                let commit = repository.entity.update(cx, |repository, cx| {
                    repository.feather_question(
                        |git, environment| async move {
                            git.commit_in_log(&name, &environment).await
                        },
                        cx,
                    )
                });
                (repository.clone(), commit)
            })
            .collect::<Vec<_>>();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut found: Vec<(LogRepository, Oid)> = Vec::new();
            let mut refusal = None;
            for (repository, commit) in questions {
                match commit.await.and_then(|sha| Oid::from_str(&sha)) {
                    Ok(sha) => found.push((repository, sha)),
                    Err(error) => refusal = Some(error.to_string()),
                }
            }
            if has_several && found.is_empty() {
                refusal = Some(format!("{name} is in no repository of this project."));
            }
            // A branch can be in all of them, and a hash in two copies of one.
            let choice = cx.update(|window, cx| {
                let names = found
                    .iter()
                    .map(|(repository, _)| repository.name.clone())
                    .collect();
                picker_prompt::prompt("Choose the repository", names, workspace, window, cx)
            })?;
            let commit = choice.await.and_then(|index| {
                let (repository, sha) = found.get(index)?;
                Some(LogCommit {
                    repository: repository.id,
                    sha: *sha,
                })
            });
            // The window can be closed while Git looks for the commit.
            if this.upgrade().is_none() {
                return Ok(());
            }
            this.update_in(cx, |this, window, cx| match (commit, refusal) {
                (Some(commit), _) => {
                    if graph.read(cx).lists(commit) {
                        graph.update(cx, |graph, cx| graph.select_commit(commit, cx));
                        window.focus(&graph.focus_handle(cx), cx);
                    } else {
                        this.show_log_of(commit.repository, Some(commit), window, cx);
                    }
                }
                (None, Some(refusal)) if found.is_empty() => {
                    this.actions.update(cx, |actions, cx| {
                        actions.explain(
                            PromptLevel::Warning,
                            "The commit was not found",
                            &refusal,
                            window,
                            cx,
                        );
                    });
                }
                _ => {}
            })
        })
        .detach_and_log_err(cx);
    }

    #[cfg(test)]
    pub(crate) fn graph_for_test(&self) -> Entity<crate::git_graph::GitGraph> {
        self.log.as_ref().unwrap().graph.clone()
    }

    pub(super) fn render_log_toolbar(
        &self,
        log: &Log,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let has_selection = log.graph.read(cx).has_selection();
        let is_refused = log.graph.read(cx).has_commits_of_several_repositories();
        let graph_focus_handle = log.graph.focus_handle(cx);
        let this = cx.weak_entity();
        h_flex()
            .flex_none()
            .child(
                ToolWindowHeader::button("log-refresh", IconName::RotateCw)
                    .tab_index(0isize)
                    .aria_label("Refresh the log")
                    .tooltip(Tooltip::for_action_title("Refresh", &RefreshLog))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.refresh_log(&RefreshLog, window, cx);
                    })),
            )
            .child(
                ToolWindowHeader::button("log-fetch", IconName::CloudDownload)
                    .tab_index(0isize)
                    .aria_label("Fetch")
                    .tooltip(Tooltip::for_action_title("Fetch", &git::Fetch))
                    .on_click(cx.listener(|this, _, window, cx| this.fetch(window, cx))),
            )
            .child(
                ToolWindowHeader::button("log-cherry-pick", IconName::GitCommit)
                    .tab_index(0isize)
                    .disabled(!has_selection || is_refused)
                    .aria_label("Cherry-pick the selected commits")
                    .map(|button| {
                        if is_refused {
                            button.tooltip(Tooltip::text(DIFFERENT_REPOSITORIES))
                        } else {
                            button.tooltip(Tooltip::for_action_title(
                                "Cherry-Pick",
                                &CherryPickCommits,
                            ))
                        }
                    })
                    .on_click(move |_, window, cx| {
                        // The graph handles it, for the commits that are selected there.
                        window.focus(&graph_focus_handle, cx);
                        window.dispatch_action(CherryPickCommits.boxed_clone(), cx);
                    }),
            )
            .child(
                PopoverMenu::new("log-view-options-menu")
                    .trigger_with_tooltip(
                        ToolWindowHeader::button("log-view-options", IconName::Eye)
                            .tab_index(0isize)
                            .aria_label("View options"),
                        Tooltip::text("View Options"),
                    )
                    .menu(move |window, cx| {
                        let this = this.upgrade()?;
                        view_menu(this, window, cx)
                    })
                    .anchor(Anchor::TopRight),
            )
            .child(
                ToolWindowHeader::button("log-go-to", IconName::MagnifyingGlass)
                    .tab_index(0isize)
                    .aria_label("Go to a hash, a branch or a tag")
                    .tooltip(Tooltip::for_action_title(
                        "Go to Hash/Branch/Tag",
                        &GoToReference,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.ask_for_reference(&GoToReference, window, cx);
                    })),
            )
    }
}

type MenuHandler = Box<dyn Fn(&mut Window, &mut App)>;

fn change_view(git_window: &Entity<GitWindow>, change: fn(&mut LogViewOptions)) -> MenuHandler {
    let git_window = git_window.clone();
    Box::new(move |_, cx| {
        git_window.update(cx, |this, cx| this.change_view(change, cx));
    })
}

fn change_filter(git_window: &Entity<GitWindow>, change: fn(&mut LogFilter)) -> MenuHandler {
    let git_window = git_window.clone();
    Box::new(move |_, cx| {
        let filters = git_window
            .read(cx)
            .log
            .as_ref()
            .map(|log| log.filters.clone());
        if let Some(filters) = filters {
            filters.update(cx, |filters, cx| filters.update_filter(change, cx));
        }
    })
}

fn view_menu(
    git_window: Entity<GitWindow>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ContextMenu>> {
    let (options, filter, columns, is_collapsed) = {
        let log = git_window.read(cx).log.as_ref()?;
        let graph = log.graph.read(cx);
        (
            graph.view_options(),
            log.filters.read(cx).filter().clone(),
            graph.columns_to_choose(),
            graph.has_collapsed_linear_branches(),
        )
    };
    Some(ContextMenu::build(window, cx, move |menu, _, _| {
        let toggle = |menu: ContextMenu, label: &'static str, is_on: bool, handler: MenuHandler| {
            menu.toggleable_entry(label, is_on, IconPosition::Start, None, handler)
        };
        let menu = menu.header("Sort");
        let menu = toggle(
            menu,
            "By Commit Date",
            !options.is_topological,
            change_view(&git_window, |view| view.is_topological = false),
        );
        let menu = toggle(
            menu,
            "Topologically",
            options.is_topological,
            change_view(&git_window, |view| view.is_topological = true),
        );
        let menu = menu.separator().header("Options");
        let menu = toggle(
            menu,
            "First Parent",
            filter.first_parent,
            change_filter(&git_window, |filter| {
                filter.first_parent = !filter.first_parent;
            }),
        );
        let menu = toggle(
            menu,
            "No Merges",
            filter.no_merges,
            change_filter(&git_window, |filter| filter.no_merges = !filter.no_merges),
        );
        let menu = menu.separator().header("Show");
        let menu = toggle(
            menu,
            "Compact References View",
            options.compact_references,
            change_view(&git_window, |view| {
                view.compact_references = !view.compact_references;
            }),
        );
        let menu = toggle(
            menu,
            "Tag Names",
            !options.hides_tag_names,
            change_view(&git_window, |view| {
                view.hides_tag_names = !view.hides_tag_names;
            }),
        );
        let menu = toggle(
            menu,
            "Long Edges",
            !options.hides_long_edges,
            change_view(&git_window, |view| {
                view.hides_long_edges = !view.hides_long_edges;
            }),
        );
        let label = if is_collapsed {
            "Expand Linear Branches"
        } else {
            "Collapse Linear Branches"
        };
        let menu = menu.entry(label, None, {
            let git_window = git_window.clone();
            move |_, cx| {
                let graph = git_window
                    .read(cx)
                    .log
                    .as_ref()
                    .map(|log| log.graph.clone());
                if let Some(graph) = graph {
                    graph.update(cx, |graph, cx| {
                        graph.set_linear_branches_collapsed(!is_collapsed, cx);
                    });
                }
            }
        });
        let columns_window = git_window.clone();
        let menu = menu.submenu("Columns", move |mut menu, _, _| {
            for column in columns.iter().copied() {
                let git_window = columns_window.clone();
                menu = menu.toggleable_entry_disabled_when(
                    column.label,
                    column.is_shown,
                    !column.can_change,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        let graph = git_window
                            .read(cx)
                            .log
                            .as_ref()
                            .map(|log| log.graph.clone());
                        if let Some(graph) = graph {
                            graph.update(cx, |graph, cx| graph.toggle_column(column.index, cx));
                        }
                    },
                );
            }
            menu
        });
        let menu = menu.separator().header("Highlight");
        let menu = toggle(
            menu,
            "My Commits",
            options.highlights_mine,
            change_view(&git_window, |view| {
                view.highlights_mine = !view.highlights_mine;
            }),
        );
        let menu = toggle(
            menu,
            "Merge Commits",
            options.highlights_merges,
            change_view(&git_window, |view| {
                view.highlights_merges = !view.highlights_merges;
            }),
        );
        toggle(
            menu,
            "Current Branch",
            options.highlights_current_branch,
            change_view(&git_window, |view| {
                view.highlights_current_branch = !view.highlights_current_branch;
            }),
        )
    }))
}
