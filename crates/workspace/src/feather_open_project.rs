//! Where a project goes that is opened from a window with a project: the question of a JetBrains
//! IDE, "This Window" or "New Window".

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, Task,
    WeakEntity, Window,
};
use settings::{OpenProjectIn, RegisterSetting, Settings, SettingsContent, update_settings_file};
use ui::{Checkbox, Metrics, Modal, ModalFooter, ModalHeader, Section, prelude::*};
use util::ResultExt as _;

use crate::{
    ModalView, MultiWorkspace, OpenMode, OpenOptions, RemovalIntent, Workspace, WorkspaceMatching,
    feather_side_windows::main_windows, multi_workspace::in_main_window,
    notifications::DetachAndPromptErr as _, open_paths,
};

#[derive(RegisterSetting)]
struct OpenProjectSettings {
    open_project_in: OpenProjectIn,
}

impl Settings for OpenProjectSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        Self {
            open_project_in: content.workspace.open_project_in.unwrap_or_default(),
        }
    }
}

/// The setting `open_project_in`, for the places outside of this crate that open projects.
pub fn open_project_in(cx: &App) -> OpenProjectIn {
    OpenProjectSettings::get_global(cx).open_project_in
}

impl Workspace {
    /// Folders that were dropped on a window with a project open as projects do, after the same
    /// question. Returns whether that is so.
    pub(crate) fn ask_for_dropped_folders(
        &mut self,
        folders: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let project = self.project().read(cx);
        let has_project = project.visible_worktrees(cx).next().is_some();
        if folders.is_empty() || !has_project || !project.is_local() {
            return false;
        }
        let Some(multi_workspace) = self.multi_workspace().cloned() else {
            return false;
        };
        let folders = folders.to_vec();
        // Deferred, because the question reads this workspace.
        window.defer(cx, move |window, cx| {
            if let Some(open) = multi_workspace
                .update(cx, |multi_workspace, cx| {
                    multi_workspace.open_project_from_ui(folders, window, cx)
                })
                .log_err()
            {
                open.detach_and_prompt_err("Failed to open the project", window, cx, |_, _, _| {
                    None
                });
            }
        });
        true
    }
}

fn holds_a_project(workspace: &Entity<Workspace>, cx: &App) -> bool {
    workspace
        .read(cx)
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .is_some()
}

fn holds_paths(workspace: &Entity<Workspace>, paths: &[PathBuf], cx: &App) -> bool {
    workspace
        .read(cx)
        .project()
        .read(cx)
        .visibility_for_paths(paths, true, cx)
        .is_some()
}

/// The button of the folder window that opens into this window. Where the project goes may be asked
/// afterwards, and then the button must not say it.
pub(crate) fn open_here_button(cx: &App) -> &'static str {
    match OpenProjectSettings::get_global(cx).open_project_in {
        OpenProjectIn::Ask => "Open",
        _ => "Open in This Window",
    }
}

impl MultiWorkspace {
    /// Opens a project that the user chose in this window, and asks first where it goes when the
    /// window has one already.
    pub fn open_project_from_ui(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if let Some(main_window) = self.redirects_projects(cx) {
            return in_main_window(main_window, cx, |main_window, window, cx| {
                main_window.open_project_from_ui(paths, window, cx)
            });
        }
        let choice = OpenProjectSettings::get_global(cx).open_project_in;
        let is_open_here = std::iter::once(self.workspace())
            .chain(self.workspaces())
            .any(|workspace| holds_paths(workspace, &paths, cx));
        // The user closed it while its agent worked, so it takes the place of the one on the screen.
        let comes_back = choice == OpenProjectIn::ThisWindow
            && self.workspaces().any(|workspace| {
                self.is_in_background(workspace) && holds_paths(workspace, &paths, cx)
            });
        if !holds_a_project(self.workspace(), cx) || (is_open_here && !comes_back) {
            return self.open_project_as(OpenProjectIn::Attach, paths, window, cx);
        }
        // A project that another window shows is brought to the front, without a question.
        let is_open_elsewhere = main_windows(cx)
            .into_iter()
            .filter_map(|window| window.read(cx).ok())
            .any(|other| {
                other
                    .workspaces()
                    .any(|workspace| holds_paths(workspace, &paths, cx))
            });
        if is_open_elsewhere {
            let app_state = self.workspace().read(cx).app_state().clone();
            let open = open_paths(&paths, app_state, OpenOptions::default(), cx);
            return cx.spawn(async move |_, _| {
                open.await?;
                Ok(())
            });
        }
        if choice != OpenProjectIn::Ask {
            return self.open_project_as(choice, paths, window, cx);
        }
        // Deferred, so that the list that the project was chosen from has closed.
        let multi_workspace = cx.weak_entity();
        cx.defer_in(window, move |this, window, cx| {
            this.workspace().clone().update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |_, cx| {
                    OpenProjectDialog::new(paths, multi_workspace, cx)
                });
            });
        });
        Task::ready(Ok(()))
    }

    fn open_project_as(
        &mut self,
        choice: OpenProjectIn,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        match choice {
            OpenProjectIn::NewWindow => {
                let app_state = self.workspace().read(cx).app_state().clone();
                let open = open_paths(
                    &paths,
                    app_state,
                    OpenOptions {
                        open_mode: OpenMode::NewWindow,
                        workspace_matching: WorkspaceMatching::None,
                        ..OpenOptions::default()
                    },
                    cx,
                );
                cx.spawn(async move |_, _| {
                    open.await?;
                    Ok(())
                })
            }
            // Without the sidebar of projects, opening replaces the project of the window.
            OpenProjectIn::ThisWindow if self.multi_workspace_enabled(cx) => {
                let old = self.workspace().clone();
                let fs = old.read(cx).app_state().fs.clone();
                cx.spawn_in(window, async move |this, cx| {
                    // Nothing is closed for a project that is gone.
                    for path in &paths {
                        fs.metadata(path)
                            .await?
                            .with_context(|| format!("{} does not exist", path.display()))?;
                    }
                    // This asks about unsaved changes first.
                    let removed = this
                        .update_in(cx, |this, window, cx| {
                            this.remove([old], RemovalIntent::CloseProject, window, cx)
                        })?
                        .await?;
                    if removed {
                        this.update_in(cx, |this, window, cx| {
                            this.open_project(paths, OpenMode::Activate, window, cx)
                        })?
                        .await?;
                    }
                    Ok(())
                })
            }
            OpenProjectIn::Ask | OpenProjectIn::ThisWindow | OpenProjectIn::Attach => {
                let open = self.open_project(paths, OpenMode::Activate, window, cx);
                cx.spawn(async move |_, _| {
                    open.await?;
                    Ok(())
                })
            }
        }
    }
}

/// "This Window", "New Window" or "Cancel".
pub struct OpenProjectDialog {
    paths: Vec<PathBuf>,
    multi_workspace: WeakEntity<MultiWorkspace>,
    do_not_ask: bool,
    focus_handle: FocusHandle,
    do_not_ask_focus_handle: FocusHandle,
    this_window_focus_handle: FocusHandle,
    new_window_focus_handle: FocusHandle,
    cancel_focus_handle: FocusHandle,
}

impl ModalView for OpenProjectDialog {}

impl EventEmitter<DismissEvent> for OpenProjectDialog {}

impl Focusable for OpenProjectDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl OpenProjectDialog {
    fn new(
        paths: Vec<PathBuf>,
        multi_workspace: WeakEntity<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            paths,
            multi_workspace,
            do_not_ask: false,
            focus_handle: cx.focus_handle(),
            do_not_ask_focus_handle: cx.focus_handle(),
            this_window_focus_handle: cx.focus_handle(),
            new_window_focus_handle: cx.focus_handle(),
            cancel_focus_handle: cx.focus_handle(),
        }
    }

    /// Answers the question. "Don't ask again" keeps the answer for the next time.
    pub fn choose(&mut self, choice: OpenProjectIn, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        if self.do_not_ask
            && let Some(multi_workspace) = self.multi_workspace.upgrade()
        {
            let fs = multi_workspace
                .read(cx)
                .workspace()
                .read(cx)
                .app_state()
                .fs
                .clone();
            update_settings_file(fs, cx, move |settings, _| {
                settings.workspace.open_project_in = Some(choice);
            });
        }
        let multi_workspace = self.multi_workspace.clone();
        let paths = std::mem::take(&mut self.paths);
        window.defer(cx, move |window, cx| {
            // The window can be gone by now, and then there is nothing to open it in.
            let Some(open) = multi_workspace
                .update(cx, |multi_workspace, cx| {
                    multi_workspace.open_project_as(choice, paths, window, cx)
                })
                .log_err()
            else {
                return;
            };
            open.detach_and_prompt_err("Failed to open the project", window, cx, |_, _, _| None);
        });
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // Enter does what the focused control does, and takes this window from everywhere else.
        if self.do_not_ask_focus_handle.is_focused(window) {
            self.do_not_ask = !self.do_not_ask;
            cx.notify();
        } else if self.cancel_focus_handle.is_focused(window) {
            cx.emit(DismissEvent);
        } else if self.new_window_focus_handle.is_focused(window) {
            self.choose(OpenProjectIn::NewWindow, window, cx);
        } else {
            self.choose(OpenProjectIn::ThisWindow, window, cx);
        }
    }

    pub fn toggle_do_not_ask(&mut self, cx: &mut Context<Self>) {
        self.do_not_ask = !self.do_not_ask;
        cx.notify();
    }
}

impl Render for OpenProjectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("FeatherOpenProjectDialog")
            .track_focus(&self.focus_handle)
            .w(rems(30.))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                Modal::new("feather-open-project", None)
                    .header(
                        ModalHeader::new()
                            .headline("Open Project")
                            .show_dismiss_button(true),
                    )
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_3()
                                .child(Label::new("How would you like to open the project?"))
                                .child(
                                    div()
                                        .id("do-not-ask-again")
                                        .track_focus(&self.do_not_ask_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.toggle_do_not_ask(cx)
                                            }),
                                        )
                                        .child(
                                            Checkbox::new(
                                                "do-not-ask-again-box",
                                                self.do_not_ask.into(),
                                            )
                                            .label("Don't ask again"),
                                        ),
                                ),
                        ),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap(Metrics::get(cx).dialog_button_gap.rems())
                                .child(
                                    Button::new("open-this-window", "This Window")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .track_focus(&self.this_window_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.choose(OpenProjectIn::ThisWindow, window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("open-new-window", "New Window")
                                        .for_dialog()
                                        .track_focus(&self.new_window_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.choose(OpenProjectIn::NewWindow, window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("open-cancel", "Cancel")
                                        .for_dialog()
                                        .track_focus(&self.cancel_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                                ),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc, time::Duration};

    use fs::FakeFs;
    use gpui::{PathPromptOptions, TestAppContext, VisualTestContext};
    use project::{DirectoryLister, DisableAiSettings, Project};
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;

    use super::*;
    use crate::OpenPathPromptMode;

    async fn open_first_project(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<MultiWorkspace>, &mut VisualTestContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            DisableAiSettings::register(cx);
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.workspace.open_project_in = Some(OpenProjectIn::Ask);
                });
            });
        });
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
        fs.insert_tree(path!("/first"), json!({ "a.txt": "" }))
            .await;
        fs.insert_tree(path!("/second"), json!({ "b.txt": "" }))
            .await;
        let project = Project::test(fs.clone(), [path!("/first").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        cx.run_until_parked();
        (fs, multi_workspace, cx)
    }

    #[gpui::test]
    async fn test_the_folder_window_does_not_name_a_window_that_is_asked_for(
        cx: &mut TestAppContext,
    ) {
        let (_, multi_workspace, cx) = open_first_project(cx).await;
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        for (open_project_in, button) in [
            (OpenProjectIn::Ask, "Open"),
            (OpenProjectIn::ThisWindow, "Open in This Window"),
        ] {
            cx.update(|_, cx| {
                cx.update_global::<SettingsStore, _>(|store, cx| {
                    store.update_user_settings(cx, |settings| {
                        settings.workspace.open_project_in = Some(open_project_in);
                        settings.workspace.use_system_path_prompts = Some(true);
                    });
                });
            });
            let _paths = workspace.update_in(cx, |workspace, window, cx| {
                let lister = DirectoryLister::Project(workspace.project().clone());
                let options = PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: None,
                };
                let mode = OpenPathPromptMode::CurrentWindow;
                workspace.prompt_for_open_path(options, lister, mode, window, cx)
            });
            cx.simulate_path_prompt_response(|options| {
                assert_eq!(options.prompt.as_deref(), Some(button));
                None
            });
            cx.run_until_parked();
        }
    }

    fn open_second_project(multi_workspace: &Entity<MultiWorkspace>, cx: &mut VisualTestContext) {
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace
                .open_project_from_ui(vec![PathBuf::from(path!("/second"))], window, cx)
                .detach_and_log_err(cx);
        });
        cx.run_until_parked();
    }

    fn dialog(
        multi_workspace: &Entity<MultiWorkspace>,
        cx: &mut VisualTestContext,
    ) -> Option<Entity<OpenProjectDialog>> {
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update(cx, |workspace, cx| {
            workspace.active_modal::<OpenProjectDialog>(cx)
        })
    }

    fn open_folders(
        multi_workspace: &Entity<MultiWorkspace>,
        cx: &mut VisualTestContext,
    ) -> Vec<PathBuf> {
        multi_workspace.read_with(cx, |multi_workspace, cx| {
            let mut folders: Vec<PathBuf> = std::iter::once(multi_workspace.workspace())
                .chain(multi_workspace.workspaces())
                .flat_map(|workspace| {
                    workspace
                        .read(cx)
                        .project()
                        .read(cx)
                        .visible_worktrees(cx)
                        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                        .collect::<Vec<_>>()
                })
                .collect();
            folders.sort();
            folders.dedup();
            folders
        })
    }

    #[gpui::test]
    async fn test_a_cancelled_question_opens_nothing(cx: &mut TestAppContext) {
        let (_, multi_workspace, cx) = open_first_project(cx).await;
        open_second_project(&multi_workspace, cx);
        assert!(dialog(&multi_workspace, cx).is_some());
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();

        assert!(dialog(&multi_workspace, cx).is_none());
        assert_eq!(
            open_folders(&multi_workspace, cx),
            [Path::new(path!("/first"))]
        );
        assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
    }

    #[gpui::test]
    async fn test_this_window_replaces_the_project(cx: &mut TestAppContext) {
        let (_, multi_workspace, cx) = open_first_project(cx).await;
        open_second_project(&multi_workspace, cx);
        let dialog = dialog(&multi_workspace, cx).expect("the question is asked");
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.choose(OpenProjectIn::ThisWindow, window, cx)
        });
        cx.run_until_parked();

        assert_eq!(
            open_folders(&multi_workspace, cx),
            [Path::new(path!("/second"))]
        );
        assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
    }

    #[gpui::test]
    async fn test_new_window_keeps_the_project_and_can_be_remembered(cx: &mut TestAppContext) {
        let (fs, multi_workspace, cx) = open_first_project(cx).await;
        open_second_project(&multi_workspace, cx);
        let dialog = dialog(&multi_workspace, cx).expect("the question is asked");
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.toggle_do_not_ask(cx);
            dialog.choose(OpenProjectIn::NewWindow, window, cx)
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();

        assert_eq!(
            open_folders(&multi_workspace, cx),
            [Path::new(path!("/first"))]
        );
        assert_eq!(cx.update(|_, cx| cx.windows().len()), 2);
        let fs: Arc<dyn fs::Fs> = fs;
        let settings_text = SettingsStore::load_settings(&fs)
            .await
            .expect("the settings file is there");
        assert!(
            settings_text.contains(r#""open_project_in": "new_window""#),
            "{settings_text}"
        );
    }
}
