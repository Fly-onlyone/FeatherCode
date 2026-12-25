//! Feather: Version Control > Confirmation, as in the JetBrains IDEs: whether a file that the user
//! makes in Feather is added to Git, and whether one that the user deletes is removed from it.

use std::sync::Arc;

use anyhow::Result;
use fs::Fs;
use git::repository::RepoPath;
use git_ui::feather_git_settings::FeatherGitSettings;
use git_ui_core::notifications::show_error_toast;
use gpui::{
    AnyWindowHandle, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, ScrollHandle, Task, TaskExt as _, WeakEntity, Window,
};
use project::{Project, ProjectPath, git_store::Repository};
use settings::{CreatedFiles, DeletedFiles, Settings as _, update_settings_file};
use ui::{Checkbox, Metrics, Modal, ModalFooter, ModalHeader, Section, prelude::*};
use util::ResultExt as _;
use workspace::{
    ModalView, MultiWorkspace, Workspace,
    feather_user_files::{UserFileChange, UserFileListener},
};

/// The files of one question that are named. The others are counted.
const NAMED_FILES: usize = 12;

/// How many paths one command of Git gets.
const PATHS_PER_COMMAND: usize = 50;

type Files = Vec<(Entity<Repository>, Vec<RepoPath>)>;

pub(crate) fn init(cx: &mut App) {
    cx.set_global(UserFileListener(files_changed));
}

fn is_wanted(change: UserFileChange, cx: &App) -> bool {
    let settings = FeatherGitSettings::get_global(cx);
    match change {
        UserFileChange::Created => settings.when_files_are_created != CreatedFiles::DoNotAdd,
        UserFileChange::Deleted => settings.when_files_are_deleted != DeletedFiles::DoNotRemove,
    }
}

fn is_silent(change: UserFileChange, cx: &App) -> bool {
    let settings = FeatherGitSettings::get_global(cx);
    match change {
        UserFileChange::Created => settings.when_files_are_created == CreatedFiles::AddSilently,
        UserFileChange::Deleted => settings.when_files_are_deleted == DeletedFiles::RemoveSilently,
    }
}

fn files_changed(
    project: &Entity<Project>,
    change: UserFileChange,
    paths: Vec<ProjectPath>,
    window: AnyWindowHandle,
    cx: &mut App,
) {
    if !is_wanted(change, cx) || !project.read(cx).is_local() {
        return;
    }
    let git_store = project.read(cx).git_store().clone();
    let mut in_repositories: Files = Vec::new();
    for path in paths {
        let Some((repository, repository_path)) = git_store
            .read(cx)
            .repository_and_path_for_project_path(&path, cx)
        else {
            continue;
        };
        match in_repositories
            .iter_mut()
            .find(|(known, _)| *known == repository)
        {
            Some((_, paths)) => paths.push(repository_path),
            None => in_repositories.push((repository, vec![repository_path])),
        }
    }

    // Git says which of them it can add or remove: ignored files are left out.
    let questions = in_repositories
        .into_iter()
        .map(|(repository, paths)| {
            let files = repository.update(cx, |repository, cx| {
                repository.feather_question(
                    move |git, environment| async move {
                        match change {
                            UserFileChange::Created => {
                                git.files_not_added(&paths, &environment).await
                            }
                            UserFileChange::Deleted => {
                                git.files_deleted(&paths, &environment).await
                            }
                        }
                    },
                    cx,
                )
            });
            (repository, files)
        })
        .collect::<Vec<(Entity<Repository>, Task<Result<Vec<RepoPath>>>)>>();
    if questions.is_empty() {
        return;
    }

    let project = project.clone();
    cx.spawn(async move |cx| {
        let mut found: Files = Vec::new();
        for (repository, files) in questions {
            if let Some(files) = files.await.log_err()
                && !files.is_empty()
            {
                found.push((repository, files));
            }
        }
        if found.is_empty() {
            return Ok(());
        }
        window.update(cx, |_, window, cx| {
            decide(&project, change, found, window, cx)
        })
    })
    .detach_and_log_err(cx);
}

/// Stages the files or asks first, in the window in which the user made or deleted them.
fn decide(
    project: &Entity<Project>,
    change: UserFileChange,
    files: Files,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(Some(multi_workspace)) = window.root::<MultiWorkspace>() else {
        return;
    };
    let multi_workspace = multi_workspace.read(cx);
    let Some(workspace) = std::iter::once(multi_workspace.workspace())
        .chain(multi_workspace.workspaces())
        .find(|workspace| workspace.read(cx).project() == project)
        .cloned()
    else {
        return;
    };
    if is_silent(change, cx) {
        stage(change, files, &workspace, cx);
        return;
    }
    let fs = project.read(cx).fs().clone();
    workspace.update(cx, |workspace, cx| {
        match workspace.active_modal::<FileQuestion>(cx) {
            Some(question) => {
                question.update(cx, |question, cx| question.add(change, files, cx));
            }
            None => {
                let weak_workspace = cx.weak_entity();
                workspace.toggle_modal(window, cx, |_, cx| {
                    FileQuestion::new(change, files, fs, weak_workspace, cx)
                });
            }
        }
    });
}

/// Adds new files to Git's index, or the removal of deleted ones.
fn stage(change: UserFileChange, files: Files, workspace: &Entity<Workspace>, cx: &mut App) {
    let action = match change {
        UserFileChange::Created => "add",
        UserFileChange::Deleted => "rm",
    };
    for (repository, paths) in files {
        for paths in paths.chunks(PATHS_PER_COMMAND) {
            let staged = repository.update(cx, |repository, cx| {
                repository.stage_entries(paths.to_vec(), cx)
            });
            let workspace = workspace.clone();
            cx.spawn(async move |cx| {
                if let Err(error) = staged.await {
                    cx.update(|cx| show_error_toast(workspace, action, error, cx));
                }
            })
            .detach();
        }
    }
}

pub(crate) struct FileQuestion {
    change: UserFileChange,
    files: Files,
    /// The files of the other question, which is asked after this one.
    next: Files,
    fs: Arc<dyn Fs>,
    workspace: WeakEntity<Workspace>,
    remember: bool,
    focus_handle: FocusHandle,
    remember_focus_handle: FocusHandle,
    yes_focus_handle: FocusHandle,
    no_focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

impl ModalView for FileQuestion {}

impl EventEmitter<DismissEvent> for FileQuestion {}

impl Focusable for FileQuestion {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FileQuestion {
    fn new(
        change: UserFileChange,
        files: Files,
        fs: Arc<dyn Fs>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            change,
            files,
            next: Files::new(),
            fs,
            workspace,
            remember: false,
            focus_handle: cx.focus_handle(),
            remember_focus_handle: cx.focus_handle(),
            yes_focus_handle: cx.focus_handle(),
            no_focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    fn add(&mut self, change: UserFileChange, files: Files, cx: &mut Context<Self>) {
        if change == self.change {
            self.files.extend(files);
        } else {
            self.next.extend(files);
        }
        cx.notify();
    }

    /// Goes on to the other question, or closes when there is none.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        if self.next.is_empty() {
            cx.emit(DismissEvent);
            return;
        }
        self.change = match self.change {
            UserFileChange::Created => UserFileChange::Deleted,
            UserFileChange::Deleted => UserFileChange::Created,
        };
        self.files = std::mem::take(&mut self.next);
        self.remember = false;
        cx.notify();
    }

    fn names(&self) -> Vec<String> {
        self.files
            .iter()
            .flat_map(|(_, paths)| paths.iter().map(|path| path.as_unix_str().to_string()))
            .collect()
    }

    fn choose(&mut self, is_yes: bool, cx: &mut Context<Self>) {
        let change = self.change;
        if self.remember {
            update_settings_file(self.fs.clone(), cx, move |settings, _| {
                let git = settings.git.get_or_insert_default();
                match change {
                    UserFileChange::Created => {
                        git.when_files_are_created = Some(if is_yes {
                            CreatedFiles::AddSilently
                        } else {
                            CreatedFiles::DoNotAdd
                        });
                    }
                    UserFileChange::Deleted => {
                        git.when_files_are_deleted = Some(if is_yes {
                            DeletedFiles::RemoveSilently
                        } else {
                            DeletedFiles::DoNotRemove
                        });
                    }
                }
            });
        }
        if is_yes && let Some(workspace) = self.workspace.upgrade() {
            stage(change, std::mem::take(&mut self.files), &workspace, cx);
        }
        self.go_on(cx);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // Enter does what the focused control does, and says yes from everywhere else.
        if self.remember_focus_handle.is_focused(window) {
            self.remember = !self.remember;
            cx.notify();
        } else {
            let is_yes = !self.no_focus_handle.is_focused(window);
            self.choose(is_yes, cx);
        }
    }
}

impl Render for FileQuestion {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, question, yes) = match self.change {
            UserFileChange::Created => ("Add to Git", "Add these files to Git?", "Add"),
            UserFileChange::Deleted => (
                "Remove from Git",
                "These files are deleted. Remove them from Git as well?",
                "Remove",
            ),
        };
        let names = self.names();
        let unnamed = names.len().saturating_sub(NAMED_FILES);
        v_flex()
            .key_context("FeatherFileQuestion")
            .track_focus(&self.focus_handle)
            .w(rems(30.))
            .max_w(vw(0.95, window))
            .max_h(modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| this.go_on(cx)))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                Modal::new("feather-file-question", Some(self.scroll_handle.clone()))
                    .header(ModalHeader::new().headline(title).show_dismiss_button(true))
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_3()
                                .child(Label::new(question))
                                .child(
                                    v_flex()
                                        .children(names.into_iter().take(NAMED_FILES).map(|name| {
                                            Label::new(name).color(Color::Muted).truncate_start()
                                        }))
                                        .when(unnamed > 0, |list| {
                                            list.child(
                                                Label::new(format!("and {unnamed} more"))
                                                    .color(Color::Muted),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("remember")
                                        .track_focus(&self.remember_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.remember = !this.remember;
                                            cx.notify();
                                        }))
                                        .child(
                                            Checkbox::new("remember-box", self.remember.into())
                                                .label("Remember, do not ask again"),
                                        ),
                                ),
                        ),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .debug_selector(|| "file-question-buttons".into())
                                .gap(Metrics::get(cx).dialog_button_gap.rems())
                                .child(
                                    Button::new("file-question-yes", yes)
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .track_focus(&self.yes_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.choose(true, cx)),
                                        ),
                                )
                                .child(
                                    Button::new("file-question-no", "Cancel")
                                        .for_dialog()
                                        .track_focus(&self.no_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.choose(false, cx)),
                                        ),
                                ),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use fs::RealFs;
    use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
    use settings::SettingsStore;
    use util::rel_path::rel_path;
    use workspace::feather_user_files::user_changed_files;

    use super::*;
    use crate::commit_panel::tests::{init_test, repository_with, run_git, write};

    struct Test {
        directory: tempfile::TempDir,
        project: Entity<Project>,
        workspace: Entity<Workspace>,
    }

    impl Test {
        async fn new(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
            init_test(cx);
            let directory = repository_with(&[("kept.txt", "kept\n"), (".gitignore", "*.log\n")]);
            let project =
                Project::test(RealFs::new(None, cx.executor()), [directory.path()], cx).await;
            let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
                MultiWorkspace::test_new(project.clone(), window, cx)
            });
            let workspace = multi_workspace
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
            let test = Self {
                directory,
                project,
                workspace,
            };
            test.wait_until(cx, |test, cx| {
                test.project
                    .read_with(cx, |project, cx| !project.repositories(cx).is_empty())
            });
            (test, cx)
        }

        fn say(&self, change: UserFileChange, names: &[&str], cx: &mut VisualTestContext) {
            let paths = self.project.read_with(cx, |project, cx| {
                let worktree_id = project
                    .visible_worktrees(cx)
                    .next()
                    .map(|worktree| worktree.read(cx).id())
                    .unwrap();
                names
                    .iter()
                    .map(|name| ProjectPath {
                        worktree_id,
                        path: rel_path(name).into(),
                    })
                    .collect::<Vec<_>>()
            });
            cx.update(|window, cx| {
                user_changed_files(&self.project, change, paths, window.window_handle(), cx)
            });
        }

        fn question(&self, cx: &mut VisualTestContext) -> Option<Entity<FileQuestion>> {
            self.workspace.read_with(cx, |workspace, cx| {
                workspace.active_modal::<FileQuestion>(cx)
            })
        }

        /// Git answers in real time.
        #[track_caller]
        fn wait_until(
            &self,
            cx: &mut VisualTestContext,
            done: impl Fn(&Self, &mut VisualTestContext) -> bool,
        ) {
            for _ in 0..1500 {
                cx.run_until_parked();
                if done(self, cx) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("Git did not answer in time");
        }

        fn status(&self) -> String {
            // Without this option it can hold the lock of the index while Feather stages.
            run_git(
                self.directory.path(),
                &["--no-optional-locks", "status", "--porcelain"],
            )
        }

        fn root(&self) -> &Path {
            self.directory.path()
        }
    }

    #[gpui::test]
    async fn test_new_files_are_added_when_the_user_says_so(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        write(test.root(), "new.txt", "new\n");
        write(test.root(), "folder/other.txt", "other\n");
        write(test.root(), "build.log", "ignored\n");

        test.say(
            UserFileChange::Created,
            &["new.txt", "folder", "build.log"],
            cx,
        );
        test.wait_until(cx, |test, cx| test.question(cx).is_some());
        let question = test.question(cx).unwrap();
        assert_eq!(
            question.read_with(cx, |question, _| question.names()),
            ["folder/other.txt", "new.txt"]
        );
        assert!(!test.status().contains("A "));

        question.update(cx, |question, cx| question.choose(true, cx));
        test.wait_until(cx, |test, _| {
            let status = test.status();
            status.contains("A  new.txt") && status.contains("A  folder/other.txt")
        });
        assert!(test.question(cx).is_none());
    }

    #[gpui::test]
    async fn test_the_buttons_of_a_long_question_stay_in_a_small_window(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        for number in 0..NAMED_FILES + 2 {
            write(test.root(), &format!("folder/new{number}.txt"), "new\n");
        }
        test.say(UserFileChange::Created, &["folder"], cx);
        test.wait_until(cx, |test, cx| test.question(cx).is_some());
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |settings, cx| {
                settings.update_user_settings(cx, |settings| {
                    settings.theme.ide_zoom = Some(200);
                });
            });
        });
        cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        cx.run_until_parked();

        let buttons = cx
            .debug_bounds("file-question-buttons")
            .expect("the buttons are painted");
        assert!(
            buttons.top() >= px(0.) && buttons.bottom() <= px(768.),
            "{buttons:?}"
        );
        assert!(buttons.left() >= px(0.) && buttons.right() <= px(1024.));
    }

    #[gpui::test]
    async fn test_deleted_files_are_removed_without_a_question_if_so_set(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |settings, cx| {
                settings.update_user_settings(cx, |settings| {
                    settings.git.get_or_insert_default().when_files_are_deleted =
                        Some(DeletedFiles::RemoveSilently);
                });
            });
        });
        std::fs::remove_file(test.root().join("kept.txt")).unwrap();

        test.say(UserFileChange::Deleted, &["kept.txt"], cx);
        test.wait_until(cx, |test, _| test.status().contains("D  kept.txt"));
        assert!(test.question(cx).is_none());
    }

    #[gpui::test]
    async fn test_the_other_question_is_asked_after_the_first(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        write(test.root(), "new.txt", "new\n");
        test.say(UserFileChange::Created, &["new.txt"], cx);
        test.wait_until(cx, |test, cx| test.question(cx).is_some());
        let question = test.question(cx).unwrap();

        std::fs::remove_file(test.root().join("kept.txt")).unwrap();
        test.say(UserFileChange::Deleted, &["kept.txt"], cx);
        test.wait_until(cx, |_, cx| {
            question.read_with(cx, |question, _| !question.next.is_empty())
        });
        assert_eq!(
            question.read_with(cx, |question, _| question.names()),
            ["new.txt"]
        );

        question.update(cx, |question, cx| question.choose(true, cx));
        cx.run_until_parked();
        assert!(test.question(cx).is_some());
        assert_eq!(
            question.read_with(cx, |question, _| question.names()),
            ["kept.txt"]
        );

        question.update(cx, |question, cx| question.choose(true, cx));
        test.wait_until(cx, |test, _| {
            let status = test.status();
            status.contains("A  new.txt") && status.contains("D  kept.txt")
        });
        assert!(test.question(cx).is_none());
    }

    #[gpui::test]
    async fn test_nothing_is_asked_about_ignored_files_or_when_switched_off(
        cx: &mut TestAppContext,
    ) {
        let (test, cx) = Test::new(cx).await;
        write(test.root(), "build.log", "ignored\n");
        test.say(UserFileChange::Created, &["build.log"], cx);
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |settings, cx| {
                settings.update_user_settings(cx, |settings| {
                    settings.git.get_or_insert_default().when_files_are_created =
                        Some(CreatedFiles::DoNotAdd);
                });
            });
        });
        write(test.root(), "new.txt", "new\n");
        test.say(UserFileChange::Created, &["new.txt"], cx);

        // A question that is asked afterwards shows that Git has answered.
        std::fs::remove_file(test.root().join("kept.txt")).unwrap();
        test.say(UserFileChange::Deleted, &["kept.txt"], cx);
        test.wait_until(cx, |test, cx| test.question(cx).is_some());
        let question = test.question(cx).unwrap();
        assert_eq!(
            question.read_with(cx, |question, _| question.names()),
            ["kept.txt"]
        );
    }
}
