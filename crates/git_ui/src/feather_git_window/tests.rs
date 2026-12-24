use super::*;
use crate::{feather_branches::BranchesPopup, feather_fields_modal::FieldsModal, git_graph};
use fs::FakeFs;
use git::{
    Oid,
    feather_log::{LogAuthor, LogDates},
    feather_operations::{
        ChangeKind, ChangedFile, GitOperation, GitRequest, GitResetMode, GitResponse,
        OperationOutcome, ResetPreview, StoppedOperation, StoppedOperationKind,
    },
    repository::{CommitData, InitialGraphCommitData},
};
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;
use serde_json::json;
use settings::SettingsStore;
use std::{path::Path, time::Duration};
use util::path;
use workspace::MultiWorkspace;

const DOT_GIT: &str = path!("/project/.git");

struct TestWindow {
    fs: Arc<FakeFs>,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    window: Entity<GitWindow>,
}

pub(super) fn init_test(cx: &mut TestAppContext) {
    zlog::init_test();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

fn commit(byte: u8) -> Oid {
    Oid::from_bytes(&[byte; 20]).unwrap()
}

/// Five commits in a line, the newest with number 1.
async fn open_window(cx: &mut TestAppContext) -> (TestWindow, &mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/project"),
        json!({ ".git": {}, "a.txt": "a\n", "src": { "ä b.rs": "b\n" } }),
    )
    .await;
    let dot_git = Path::new(DOT_GIT);
    fs.insert_branches(dot_git, &["main", "refs/heads/feature/one", "origin/main"]);
    let commits = (1..=5).map(commit).collect::<Vec<_>>();
    let parents = |index: usize| commits.get(index + 1).copied().into_iter().collect();
    fs.set_graph_commits(
        dot_git,
        commits
            .iter()
            .enumerate()
            .map(|(index, sha)| {
                Arc::new(InitialGraphCommitData {
                    sha: *sha,
                    parents: parents(index),
                    ref_names: Vec::new(),
                    commit_time: 0,
                })
            })
            .collect(),
    );
    fs.set_commit_data(
        dot_git,
        commits.iter().enumerate().map(|(index, sha)| {
            (
                CommitData {
                    sha: *sha,
                    parents: parents(index),
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 0,
                    subject: "Subject".into(),
                    message: "Subject".into(),
                },
                false,
            )
        }),
    );

    let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    cx.run_until_parked();
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    let window = workspace.update_in(cx, |workspace, window, cx| {
        let git_window = cx.new(|cx| GitWindow::new(workspace, window, cx));
        workspace.add_panel(git_window.clone(), window, cx);
        git_window
    });
    cx.run_until_parked();
    (
        TestWindow {
            fs,
            project,
            workspace,
            window,
        },
        cx,
    )
}

impl TestWindow {
    fn focus(&self, cx: &mut VisualTestContext) {
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<GitWindow>(window, cx);
        });
        settle(cx);
    }

    fn graph(&self, cx: &VisualTestContext) -> Entity<GitGraph> {
        self.window
            .read_with(cx, |window, _| window.log.as_ref().unwrap().graph.clone())
    }

    fn filters(&self, cx: &VisualTestContext) -> Entity<LogFilterBar> {
        self.window
            .read_with(cx, |window, _| window.log.as_ref().unwrap().filters.clone())
    }

    fn repository(&self, cx: &VisualTestContext) -> Entity<Repository> {
        self.project
            .read_with(cx, |project, cx| project.active_repository(cx).unwrap())
    }

    fn select(&self, commit: Oid, cx: &mut VisualTestContext) {
        self.graph(cx)
            .update(cx, |graph, cx| graph.select_commit_by_sha(commit, cx));
        settle(cx);
    }

    fn filter(&self, change: impl FnOnce(&mut LogFilter), cx: &mut VisualTestContext) {
        self.filters(cx)
            .update(cx, |filters, cx| filters.update_filter(change, cx));
        settle(cx);
    }

    fn last_log_source(&self) -> LogSource {
        self.fs
            .with_git_state(Path::new(DOT_GIT), false, |state| {
                state.loaded_log_sources.last().cloned().unwrap()
            })
            .unwrap()
    }

    /// The operations that Git was asked to run.
    fn operations(&self) -> Vec<GitOperation> {
        self.fs
            .with_git_state(Path::new(DOT_GIT), false, |state| {
                state
                    .feather_requests
                    .iter()
                    .filter_map(|request| match request {
                        GitRequest::Run(operation) => Some(operation.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap()
    }

    fn answer(&self, request: GitRequest, answer: GitResponse) {
        self.fs
            .with_git_state(Path::new(DOT_GIT), false, |state| {
                state.feather_answers.retain(|(old, _)| *old != request);
                state.feather_answers.push((request, answer));
            })
            .unwrap();
    }
}

/// Lets the short delays of the views pass.
fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
}

fn prompt(cx: &VisualTestContext) -> (String, String) {
    cx.pending_prompt().expect("there is no question")
}

#[gpui::test]
async fn test_log_opens_as_a_tool_window_at_the_bottom(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    // Nobody has looked at the log yet, so it is not read.
    test.window
        .read_with(cx, |window, _| assert!(window.log.is_none()));

    cx.dispatch_action(ToggleFocus);
    settle(cx);
    test.workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.bottom_dock().read(cx).is_open());
    });
    assert_eq!(test.last_log_source(), LogSource::All);
    test.graph(cx).read_with(cx, |graph, _| {
        assert_eq!(graph.initial_commit_data_for_test().len(), 5);
    });
    test.graph(cx).update_in(cx, |graph, window, cx| {
        assert!(graph.focus_handle(cx).is_focused(window));
    });

    // The old action leads to the same place, and not to a tab of the editor area.
    cx.dispatch_action(git_graph::Open);
    settle(cx);
    test.workspace.read_with(cx, |workspace, cx| {
        assert_eq!(workspace.items_of_type::<GitGraph>(cx).count(), 0);
    });

    cx.dispatch_action(OpenLogInEditor);
    settle(cx);
    test.workspace.read_with(cx, |workspace, cx| {
        assert_eq!(workspace.items_of_type::<GitGraph>(cx).count(), 1);
    });
}

#[gpui::test]
async fn test_a_narrow_log_fits_the_graph_to_its_lanes(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);

    for (width, is_fitted) in [(600., true), (1600., false)] {
        cx.simulate_resize(gpui::size(px(width), px(900.)));
        test.select(commit(2), cx);
        let graph = cx.debug_bounds("git-graph-fitted-graph");
        assert_eq!(graph.is_some(), is_fitted);
        if let Some(graph) = graph {
            assert!(graph.size.width < px(100.), "{graph:?}");
        }
    }
}

#[gpui::test]
async fn test_details_go_below_the_commits_of_a_narrow_log(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);

    for (width, is_below) in [(700., true), (1600., false)] {
        cx.simulate_resize(gpui::size(px(width), px(900.)));
        test.select(commit(2), cx);
        let commits = cx
            .debug_bounds("git-graph-commits")
            .expect("the commits are drawn");
        assert!(commits.size.width > px(300.), "{commits:?}");
        let details = cx.debug_bounds("commit-details-below");
        assert_eq!(details.is_some(), is_below);
        if let Some(details) = details {
            assert_eq!(details.size.width, commits.size.width);
            assert!(details.top() >= commits.bottom());
            assert!(commits.size.height > px(0.));
        }
    }
}

#[gpui::test]
async fn test_a_right_click_selects_the_commit_and_shows_its_details(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    // Narrow enough for the details to go below the commits.
    cx.simulate_resize(gpui::size(px(800.), px(720.)));
    settle(cx);
    let graph = test.graph(cx);
    assert!(!graph.read_with(cx, |graph, _| graph.has_selection()));

    // A row below the headings.
    let commits = cx
        .debug_bounds("git-graph-commits")
        .expect("the commits are drawn");
    let row = gpui::point(commits.center().x, commits.top() + px(50.));
    cx.simulate_mouse_down(row, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.simulate_mouse_up(row, gpui::MouseButton::Right, gpui::Modifiers::none());
    settle(cx);

    assert!(graph.read_with(cx, |graph, _| graph.has_selection()));
    let details = cx
        .debug_bounds("commit-details-below")
        .expect("the details of a narrow log are below the commits");
    // They are in the window as a whole, high enough to read who made the commit.
    assert!(
        details.bottom() <= px(720.) && details.size.height >= px(100.),
        "{details:?}"
    );
}

#[gpui::test]
async fn test_each_history_has_one_tab(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    let repository_id = test
        .repository(cx)
        .read_with(cx, |repository, _| repository.id);
    let show = |path: &str, cx: &mut VisualTestContext| {
        let log_source = LogSource::Path(RepoPath::new(path).unwrap());
        test.workspace.update_in(cx, |workspace, window, cx| {
            assert!(show_log(
                workspace,
                repository_id,
                &log_source,
                None,
                window,
                cx
            ));
        });
        settle(cx);
        assert_eq!(test.last_log_source(), log_source);
    };

    show("src/ä b.rs", cx);
    show("src", cx);
    let state = |cx: &VisualTestContext| {
        test.window.read_with(cx, |window, _| {
            (window.histories.len(), window.active_history)
        })
    };
    assert_eq!(state(cx), (2, Some(1)));

    // The same file again goes back to its tab.
    test.workspace.update_in(cx, |workspace, window, cx| {
        show_log(
            workspace,
            repository_id,
            &LogSource::Path(RepoPath::new("src/ä b.rs").unwrap()),
            None,
            window,
            cx,
        );
    });
    settle(cx);
    assert_eq!(state(cx), (2, Some(0)));

    cx.dispatch_action(ActivatePreviousTab);
    assert_eq!(state(cx), (2, None));
    cx.dispatch_action(ActivatePreviousTab);
    assert_eq!(state(cx), (2, Some(1)));
    cx.dispatch_action(CloseHistory);
    assert_eq!(state(cx), (1, Some(0)));
    cx.dispatch_action(CloseHistory);
    assert_eq!(state(cx), (0, None));
}

#[gpui::test]
async fn test_filters_are_passed_to_git_and_remembered(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    assert!(cx.debug_bounds("simplified-log-note").is_none());

    // Typing is applied after a pause, and all conditions together.
    test.filter(
        |filter| {
            filter.author = Some(LogAuthor::Me);
            filter.dates = Some(LogDates::LastDays(7));
            filter.path = Some("src/ä b.rs".into());
        },
        cx,
    );
    test.filters(cx).update_in(cx, |filters, window, cx| {
        window.focus(&filters.focus_handle(cx), cx);
    });
    cx.simulate_input("fix");
    settle(cx);
    let expected = LogFilter {
        text: "fix".into(),
        author: Some(LogAuthor::Me),
        dates: Some(LogDates::LastDays(7)),
        path: Some("src/ä b.rs".into()),
        ..LogFilter::default()
    };
    assert_eq!(
        test.last_log_source(),
        LogSource::Filtered(Arc::new(expected.clone()))
    );
    assert!(cx.debug_bounds("simplified-log-note").is_some());

    // Another window of the same project starts with them.
    let second = test.workspace.update_in(cx, |workspace, window, cx| {
        cx.new(|cx| {
            let mut second = GitWindow::new(workspace, window, cx);
            second.is_active = true;
            second.open_log(window, cx);
            second
        })
    });
    settle(cx);
    second.read_with(cx, |second, cx| {
        let log = second.log.as_ref().unwrap();
        assert_eq!(*log.filters.read(cx).filter(), expected);
    });

    test.filters(cx)
        .update_in(cx, |filters, window, cx| filters.clear(window, cx));
    settle(cx);
    // The whole log is still there from the start, so Git is not asked for it again.
    test.graph(cx).read_with(cx, |graph, _| {
        assert_eq!(*graph.log_source(), LogSource::All);
    });
    assert!(cx.debug_bounds("simplified-log-note").is_none());
}

#[gpui::test]
async fn test_a_replaced_filter_stops_loading(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.filter(|filter| filter.text = "one".into(), cx);
    let old_source = test.last_log_source();
    let repository = test.repository(cx);
    let is_kept = |source: &LogSource, cx: &VisualTestContext| {
        repository.read_with(cx, |repository, _| {
            repository
                .get_graph_data(source.clone(), Default::default())
                .is_some()
        })
    };
    assert!(is_kept(&old_source, cx));

    test.filter(|filter| filter.text = "two".into(), cx);
    assert!(!is_kept(&old_source, cx));
    assert!(is_kept(&test.last_log_source(), cx));
    test.graph(cx).read_with(cx, |graph, _| {
        assert_eq!(graph.initial_commit_data_for_test().len(), 5);
    });
}

#[gpui::test]
async fn test_a_branch_of_the_tree_filters_the_log(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    let tree = test
        .window
        .read_with(cx, |window, _| window.log.as_ref().unwrap().tree.clone());

    tree.update(cx, |tree, cx| {
        tree.activate_for_test(Some("refs/heads/feature/one"), cx);
    });
    settle(cx);
    assert_eq!(
        test.last_log_source(),
        LogSource::Filtered(Arc::new(LogFilter {
            references: vec!["refs/heads/feature/one".into()],
            ..LogFilter::default()
        }))
    );
    // A whole branch has all of its commits, so its graph is complete.
    assert!(cx.debug_bounds("simplified-log-note").is_none());

    // A branch that is deleted elsewhere leaves the filter.
    test.fs
        .with_git_state(Path::new(DOT_GIT), true, |state| {
            state.branches.remove("refs/heads/feature/one");
        })
        .unwrap();
    test.project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    settle(cx);
    assert_eq!(test.last_log_source(), LogSource::All);
}

#[gpui::test]
async fn test_hard_reset_names_what_is_lost_and_asks(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(3), cx);
    test.answer(
        GitRequest::ResetPreview {
            commit: commit(3).to_string(),
        },
        GitResponse::ResetPreview(ResetPreview {
            lost_files: vec!["src/ä b.rs".into()],
            removed_commits: 2,
        }),
    );

    cx.dispatch_action(git_graph::ResetHard);
    settle(cx);
    let (title, detail) = prompt(cx);
    assert!(title.starts_with("Reset main to 0303030"), "{title}");
    assert!(detail.contains("• src/ä b.rs"), "{detail}");
    assert!(
        detail.contains("2 commits are removed from main"),
        "{detail}"
    );
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert!(test.operations().is_empty());

    cx.dispatch_action(git_graph::ResetHard);
    settle(cx);
    cx.simulate_prompt_answer("Reset");
    settle(cx);
    assert_eq!(
        test.operations(),
        [GitOperation::Reset {
            commit: commit(3).to_string(),
            mode: GitResetMode::Hard,
        }]
    );
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn test_hard_reset_asks_again_when_files_changed_meanwhile(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(2), cx);
    let preview = GitRequest::ResetPreview {
        commit: commit(2).to_string(),
    };

    cx.dispatch_action(git_graph::ResetHard);
    settle(cx);
    assert!(prompt(cx).1.contains("no uncommitted changes"));
    test.answer(
        preview,
        GitResponse::ResetPreview(ResetPreview {
            lost_files: vec!["a.txt".into()],
            removed_commits: 1,
        }),
    );
    cx.simulate_prompt_answer("Reset");
    settle(cx);
    assert!(prompt(cx).1.contains("• a.txt"));
    assert!(test.operations().is_empty());
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert!(test.operations().is_empty());
}

#[gpui::test]
async fn test_an_action_does_not_run_twice(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(2), cx);

    // Both arrive before Git had the time to answer.
    let graph = test.graph(cx);
    graph.update_in(cx, |_, window, cx| {
        window.dispatch_action(git_graph::CherryPickCommits.boxed_clone(), cx);
        window.dispatch_action(git_graph::CherryPickCommits.boxed_clone(), cx);
    });
    settle(cx);
    assert_eq!(
        test.operations(),
        [GitOperation::CherryPick {
            commits: vec![commit(2).to_string()],
        }]
    );
    // Afterwards it can run again.
    cx.dispatch_action(git_graph::CherryPickCommits);
    settle(cx);
    assert_eq!(test.operations().len(), 2);
}

#[gpui::test]
async fn test_checking_out_a_commit_warns_about_the_missing_branch(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(4), cx);

    cx.dispatch_action(git_graph::CheckOutCommit);
    settle(cx);
    assert!(prompt(cx).1.contains("You are then on no branch"));
    assert!(test.operations().is_empty());
    cx.simulate_prompt_answer("Check Out");
    settle(cx);
    assert_eq!(
        test.operations(),
        [GitOperation::CheckOutCommit {
            commit: commit(4).to_string(),
        }]
    );
}

#[gpui::test]
async fn test_a_form_from_the_menu_has_the_focus_and_gives_it_back(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(4), cx);
    let graph = test.graph(cx);
    graph.update_in(cx, |graph, window, cx| {
        graph.focus_handle(cx).focus(window, cx);
    });

    cx.dispatch_action(git_graph::OpenContextMenu);
    settle(cx);
    let entry = cx
        .debug_bounds("MENU_ITEM-New Branch from Here…")
        .expect("the menu is open");
    cx.simulate_click(entry.center(), gpui::Modifiers::none());
    settle(cx);
    let form = test
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<FieldsModal>(cx)
        })
        .expect("the form is not open");
    let editor = form.read_with(cx, |form, _| form.field(0).clone());
    assert!(cx.update(|window, cx| editor.focus_handle(cx).is_focused(window)));

    cx.dispatch_action(menu::Cancel);
    settle(cx);
    assert!(cx.update(|window, cx| graph.focus_handle(cx).contains_focused(window, cx)));
    assert!(test.operations().is_empty());
}

#[gpui::test]
async fn test_new_branch_form(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(4), cx);

    cx.dispatch_action(git_graph::CreateBranchHere);
    settle(cx);
    let modal = |cx: &VisualTestContext| {
        test.workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<FieldsModal>(cx)
        })
    };
    let form = modal(cx).expect("the form is not open");
    cx.dispatch_action(menu::Confirm);
    settle(cx);
    form.read_with(cx, |form, _| assert_eq!(form.error(), Some("Enter a name")));

    let editor = form.read_with(cx, |form, _| form.field(0).clone());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("my new branch", window, cx);
    });
    cx.dispatch_action(menu::Confirm);
    settle(cx);
    assert!(modal(cx).is_none());
    assert_eq!(
        test.operations(),
        [GitOperation::CreateBranch {
            name: "my-new-branch".into(),
            start: commit(4).to_string(),
            check_out: true,
        }]
    );
}

#[gpui::test]
async fn test_a_refusal_names_the_files(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(2), cx);
    test.answer(
        GitRequest::Run(GitOperation::Revert {
            commits: vec![commit(2).to_string()],
        }),
        GitResponse::Finished(OperationOutcome::WouldOverwrite {
            files: vec!["a.txt".into(), "src/ä b.rs".into()],
            message: "error: …".into(),
        }),
    );

    cx.dispatch_action(git_graph::RevertCommits);
    settle(cx);
    let (title, detail) = prompt(cx);
    assert_eq!(title, "Your uncommitted changes are in the way");
    assert!(detail.contains("• a.txt\n• src/ä b.rs"), "{detail}");
    cx.simulate_prompt_answer("OK");
    settle(cx);
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn test_a_stopped_operation_can_be_aborted(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.select(commit(2), cx);
    let stopped = StoppedOperation {
        kind: StoppedOperationKind::CherryPick,
        commit: Some("Subject".into()),
        remaining: 0,
        conflicted_files: vec!["a.txt".into()],
        can_skip: true,
    };
    test.answer(
        GitRequest::Run(GitOperation::CherryPick {
            commits: vec![commit(2).to_string()],
        }),
        GitResponse::Finished(OperationOutcome::Stopped {
            operation: stopped.clone(),
            message: "CONFLICT".into(),
        }),
    );
    test.answer(
        GitRequest::StoppedOperation,
        GitResponse::StoppedOperation(Some(stopped.clone())),
    );

    cx.dispatch_action(git_graph::CherryPickCommits);
    settle(cx);
    let actions = test
        .window
        .read_with(cx, |window, _| window.actions.clone());
    actions.read_with(cx, |actions, _| {
        assert_eq!(actions.stopped_operation(), Some(&stopped));
        assert_eq!(actions.running(), None);
    });

    let abort = |cx: &mut VisualTestContext| {
        actions.update_in(cx, |actions, window, cx| {
            actions.abort_for_test(window, cx);
        });
        settle(cx);
    };
    abort(cx);
    assert!(prompt(cx).1.contains("back to the state before it"));
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert_eq!(test.operations().len(), 1);

    abort(cx);
    test.answer(
        GitRequest::StoppedOperation,
        GitResponse::StoppedOperation(None),
    );
    cx.simulate_prompt_answer("Abort");
    settle(cx);
    assert_eq!(test.operations().last(), Some(&GitOperation::Abort));
    actions.read_with(cx, |actions, _| {
        assert_eq!(actions.stopped_operation(), None);
    });
}

#[gpui::test]
async fn test_several_commits_are_picked_from_the_oldest_on(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    let hashes = |numbers: &[u8]| {
        numbers
            .iter()
            .map(|number| commit(*number).to_string())
            .collect::<Vec<_>>()
    };
    test.answer(
        GitRequest::ChangedFiles {
            commits: hashes(&[2, 3, 4]),
        },
        GitResponse::ChangedFiles(vec![ChangedFile {
            path: "src/ä b.rs".into(),
            kind: ChangeKind::Modified,
            commits: hashes(&[2, 4]),
        }]),
    );

    test.select(commit(2), cx);
    cx.dispatch_action(git_graph::ExtendSelectionDown);
    cx.dispatch_action(git_graph::ExtendSelectionDown);
    settle(cx);
    test.graph(cx).read_with(cx, |graph, _| {
        assert_eq!(
            graph.selected_commits_for_test(),
            [commit(2), commit(3), commit(4)]
        );
        assert_eq!(
            graph.selection_files_for_test(),
            Some(vec![("ä b.rs".into(), 2)])
        );
    });

    cx.dispatch_action(git_graph::CherryPickCommits);
    settle(cx);
    cx.dispatch_action(git_graph::RevertCommits);
    settle(cx);
    assert_eq!(
        test.operations(),
        [
            GitOperation::CherryPick {
                commits: hashes(&[4, 3, 2]),
            },
            GitOperation::Revert {
                commits: hashes(&[2, 3, 4]),
            },
        ]
    );

    // Going back leaves one commit, and its own details.
    cx.dispatch_action(git_graph::ExtendSelectionUp);
    cx.dispatch_action(git_graph::ExtendSelectionUp);
    settle(cx);
    test.graph(cx).read_with(cx, |graph, _| {
        assert_eq!(graph.selected_commits_for_test(), [commit(2)]);
    });
}

#[gpui::test]
async fn test_the_branch_popup_shrinks_to_the_rows_of_a_search(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.workspace.update_in(cx, |workspace, window, cx| {
        crate::feather_branches::open(workspace, window, cx);
    });
    settle(cx);
    let height = |cx: &mut VisualTestContext| {
        cx.debug_bounds("branches-popup-rows")
            .expect("the rows of the popup")
            .size
            .height
    };
    let with_all_rows = height(cx);

    cx.simulate_input("feature/one");
    settle(cx);
    let found = height(cx);
    assert!(found < with_all_rows, "{found:?} of {with_all_rows:?}");
    assert!(found > gpui::px(0.), "{found:?}");
}

#[gpui::test]
async fn test_the_branch_popup_lists_the_branches_and_runs_their_actions(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    test.workspace.update_in(cx, |workspace, window, cx| {
        crate::feather_branches::open(workspace, window, cx);
    });
    settle(cx);
    let popup = |cx: &VisualTestContext| {
        test.workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<BranchesPopup>(cx)
        })
    };
    let open_popup = popup(cx).expect("the popup is not open");
    let names = open_popup.read_with(cx, |popup, _| popup.row_names());
    for name in ["Update Project…", "New Branch…", "Local", "main", "one"] {
        assert!(names.iter().any(|row| row == name), "{name} in {names:?}");
    }

    // Escape closes the menu of the branch and leaves the popup.
    open_popup.update_in(cx, |popup, window, cx| {
        popup.activate_reference("refs/heads/feature/one", window, cx);
    });
    settle(cx);
    assert!(open_popup.read_with(cx, |popup, _| popup.has_submenu()));
    cx.dispatch_action(menu::Cancel);
    settle(cx);
    assert!(!open_popup.read_with(cx, |popup, _| popup.has_submenu()));
    assert!(popup(cx).is_some());
    assert!(test.operations().is_empty());

    open_popup.update_in(cx, |popup, window, cx| {
        popup.activate_reference("refs/heads/feature/one", window, cx);
    });
    settle(cx);
    let entry = cx
        .debug_bounds("MENU_ITEM-Checkout")
        .expect("the menu of the branch is open");
    cx.simulate_click(entry.center(), gpui::Modifiers::none());
    settle(cx);
    assert_eq!(
        test.operations(),
        [GitOperation::CheckOutBranch {
            reference: "refs/heads/feature/one".into(),
        }]
    );
    assert!(popup(cx).is_none());
}

#[gpui::test]
async fn test_linear_branches_are_collapsed_and_opened_again(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    let graph = test.graph(cx);
    let listed = |cx: &mut VisualTestContext| {
        graph.read_with(cx, |graph, _| {
            graph
                .initial_commit_data_for_test()
                .iter()
                .map(|commit| commit.sha)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(listed(cx).len(), 5);
    test.select(commit(3), cx);

    graph.update(cx, |graph, cx| {
        graph.set_linear_branches_collapsed(true, cx)
    });
    settle(cx);
    assert_eq!(listed(cx), [commit(1), commit(5)]);
    // The selected commit is hidden, so the one that stands for it is selected.
    let selected = |cx: &mut VisualTestContext| {
        graph.read_with(cx, |graph, _| graph.selected_commit_for_test())
    };
    assert_eq!(selected(cx), Some(commit(1)));

    // The log is read again and stays collapsed.
    let repository = test.repository(cx);
    let order = graph.read_with(cx, |graph, _| graph.log_source_for_test().clone());
    assert_eq!(order, LogSource::All);
    repository.update(cx, |_, cx| cx.emit(RepositoryEvent::TagsChanged));
    settle(cx);
    assert_eq!(listed(cx), [commit(1), commit(5)]);

    // A search or a jump to a hidden commit opens its branch.
    graph.update(cx, |graph, cx| graph.select_commit_by_sha(commit(4), cx));
    settle(cx);
    assert_eq!(listed(cx).len(), 5);
    assert_eq!(selected(cx), Some(commit(4)));

    graph.update(cx, |graph, cx| {
        graph.set_linear_branches_collapsed(false, cx);
    });
    settle(cx);
    assert_eq!(listed(cx).len(), 5);
    assert_eq!(selected(cx), Some(commit(4)));
}

#[gpui::test]
async fn test_selected_commits_stay_while_a_collapsed_log_loads(cx: &mut TestAppContext) {
    let (test, cx) = open_window(cx).await;
    test.focus(cx);
    let graph = test.graph(cx);
    let selected = |cx: &mut VisualTestContext| {
        graph.read_with(cx, |graph, _| graph.commits_to_act_on_for_test())
    };
    graph.update(cx, |graph, cx| {
        graph.set_linear_branches_collapsed(true, cx)
    });
    settle(cx);

    // The third commit is the end of the branch until more of the log is there.
    for rows in [vec![1], vec![0, 1]] {
        let expected = match rows.len() {
            1 => vec![commit(3)],
            _ => vec![commit(1), commit(3)],
        };
        graph.update(cx, |graph, cx| {
            graph.set_linear_branches_collapsed(false, cx);
            graph.set_linear_branches_collapsed(true, cx);
            graph.show_first_commits_for_test(3, rows, cx);
        });
        settle(cx);
        assert_eq!(selected(cx), expected);
        graph.update(cx, |graph, cx| graph.finish_loading_for_test(cx));
        settle(cx);
        assert_eq!(selected(cx), expected);
    }
}
