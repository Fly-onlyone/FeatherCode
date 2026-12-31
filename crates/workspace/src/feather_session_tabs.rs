//! Feather: agent sessions are tabs of the editor area, and a tool window lists them. The crate of
//! that window sets [`SessionTabs`], and without it everything here is off and the agent panel
//! stays in its dock. A session can belong to a project of the window that is not on the screen.
//! The workspace of such a project is held in the background.

use crate::{ItemHandle, ModalLayer, OpenOptions, OpenVisible, Panel, ToastLayer, Workspace};
use anyhow::{Result, anyhow};
use collections::HashMap;
use gpui::{App, Context, Entity, EntityId, Global, Task, TaskExt as _, WeakEntity, Window};
use project::ProjectPath;

/// What the list of sessions does in place of the threads sidebar.
#[derive(Clone, Copy)]
pub struct SessionTabs {
    /// Shows and focuses the list, or hides it.
    pub toggle_list: fn(&mut Window, &mut App),
    /// Moves the focus into the list, or back to where it was.
    pub focus_list: fn(&mut Window, &mut App),
    /// Opens the next or the previous session of the list.
    pub step: fn(forward: bool, &mut Window, &mut App),
}

impl Global for SessionTabs {}

/// Where the tab of a session opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabPlacement {
    /// In front, with the focus.
    Focused,
    /// In front, but behind the tab that the user works in.
    Shown,
    /// Behind the tab on the screen, whatever the user does. For a session that a script starts.
    Behind,
}

impl From<bool> for TabPlacement {
    fn from(focus: bool) -> Self {
        if focus { Self::Focused } else { Self::Shown }
    }
}

pub fn session_tabs_enabled(cx: &App) -> bool {
    cx.has_global::<SessionTabs>()
}

/// Calls the list after the updates that run now, because it may update the same entities. Returns
/// false when there is none.
pub(crate) fn ask_list(
    request: impl FnOnce(SessionTabs, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(tabs) = cx.try_global::<SessionTabs>().copied() else {
        return false;
    };
    window.defer(cx, move |window, cx| request(tabs, window, cx));
    true
}

/// Shows the list where an earlier version had left the threads sidebar open. The focus stays.
pub(crate) fn show_list_for_sidebar(window: &mut Window, cx: &mut App) -> bool {
    ask_list(
        |tabs, window, cx| {
            let focused = window.focused(cx);
            (tabs.focus_list)(window, cx);
            if let Some(focused) = focused {
                window.focus(&focused, cx);
            }
        },
        window,
        cx,
    )
}

/// The modals and the toasts of every workspace. A workspace in the background finds those of its
/// presenter here, because the presenter itself can be in the middle of an update.
#[derive(Default)]
struct Layers(HashMap<EntityId, (WeakEntity<ModalLayer>, WeakEntity<ToastLayer>)>);

impl Global for Layers {}

pub(crate) fn register_layers(
    workspace: EntityId,
    modal_layer: &Entity<ModalLayer>,
    toast_layer: &Entity<ToastLayer>,
    cx: &mut App,
) {
    let layers = &mut cx.default_global::<Layers>().0;
    layers.retain(|_, (modal_layer, _)| modal_layer.is_upgradable());
    layers.insert(
        workspace,
        (modal_layer.downgrade(), toast_layer.downgrade()),
    );
}

impl Workspace {
    pub(crate) fn shown_modal_layer(&self, cx: &App) -> Entity<ModalLayer> {
        self.presenter()
            .and_then(|presenter| {
                let layers = cx.try_global::<Layers>()?;
                layers.0.get(&presenter.entity_id())?.0.upgrade()
            })
            .unwrap_or_else(|| self.modal_layer.clone())
    }

    pub(crate) fn shown_toast_layer(&self, cx: &App) -> Entity<ToastLayer> {
        self.presenter()
            .and_then(|presenter| {
                let layers = cx.try_global::<Layers>()?;
                layers.0.get(&presenter.entity_id())?.1.upgrade()
            })
            .unwrap_or_else(|| self.toast_layer.clone())
    }

    /// Sets the workspace that shows what this one opens while it is not on the screen itself.
    pub fn set_presenter(&mut self, presenter: Option<WeakEntity<Workspace>>) {
        self.presenter = presenter;
    }

    /// The workspace on the screen while this one is not, if it has a presenter.
    pub fn presenter(&self) -> Option<Entity<Workspace>> {
        if self.owns_window_chrome() {
            return None;
        }
        self.presenter.as_ref()?.upgrade()
    }

    /// The window shows another workspace from now on. A workspace without a presenter stays so.
    pub(crate) fn presenter_changed(&mut self, presenter: &WeakEntity<Workspace>) {
        if self.presenter.is_some() {
            self.presenter = Some(presenter.clone());
        }
    }

    /// Asks the panel for its tab when tabs show what it holds. The panel gets the request after
    /// the running updates, so a caller that loads a session into it first is served right.
    pub(crate) fn show_panel_in_tab<T: Panel>(
        &self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<T>> {
        if !session_tabs_enabled(cx) {
            return None;
        }
        let panel = self
            .panel::<T>(cx)
            .filter(|panel| panel.read(cx).shown_in_tabs(cx))?;
        window.defer(cx, {
            let panel = panel.clone();
            move |window, cx| {
                panel.update(cx, |panel, cx| panel.show_in_tab(focus, window, cx));
            }
        });
        Some(panel)
    }

    /// Shows the tab of a session in the pane that was used last, or where it is already.
    pub fn show_session_tab(
        &mut self,
        tab: Box<dyn ItemHandle>,
        placement: impl Into<TabPlacement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_pane = self
            .panes
            .iter()
            .find(|pane| pane.read(cx).index_for_item(tab.as_ref()).is_some())
            .cloned();
        let is_new = current_pane.is_none();
        let pane = current_pane
            .or_else(|| self.last_active_center_pane.as_ref()?.upgrade())
            .unwrap_or_else(|| self.active_pane.clone());
        let placement = placement.into();
        let focus = placement == TabPlacement::Focused;
        let activates = match placement {
            TabPlacement::Focused => true,
            TabPlacement::Shown => !pane.read(cx).has_focus(window, cx),
            TabPlacement::Behind => pane.read(cx).active_item().is_none(),
        };
        if is_new {
            pane.update(cx, |pane, cx| {
                pane.add_item_inner(tab, focus, focus, activates, None, window, cx);
            });
        } else if activates {
            self.activate_item(tab.as_ref(), focus, focus, window, cx);
        }
    }

    /// Opens a file where the user sees it. `None` when this workspace is on the screen, or has no
    /// presenter.
    pub(crate) fn open_in_presenter(
        &self,
        path: &ProjectPath,
        focus: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Task<Result<Box<dyn ItemHandle>>>> {
        let presenter = self.presenter()?.downgrade();
        let project = self.project.read(cx);
        let abs_path = project
            .is_local()
            .then(|| project.absolute_path(path, cx))
            .flatten();
        let Some(abs_path) = abs_path else {
            return Some(Task::ready(Err(anyhow!(
                "This file is not on this computer. Open its project to see it."
            ))));
        };
        Some(window.spawn(cx, async move |cx| {
            presenter
                .update_in(cx, |presenter, window, cx| {
                    let options = OpenOptions {
                        focus: Some(focus),
                        visible: Some(OpenVisible::None),
                        ..OpenOptions::default()
                    };
                    presenter.open_abs_path(abs_path, options, window, cx)
                })?
                .await
        }))
    }

    /// A project behind the one on the screen does not ask by itself whether the user trusts it.
    /// The question would open over what the user does, where the next key could answer it.
    pub(crate) fn leaves_trust_question_to_tab(&self, cx: &App) -> bool {
        self.is_in_background && session_tabs_enabled(cx)
    }

    /// Asks whether the user trusts this project, unless that was decided. For the tab of a session,
    /// once the user is in it.
    pub fn ask_about_trust_in_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaves_trust_question_to_tab(cx) {
            self.check_worktree_trust_prompt(window, cx);
        }
    }

    pub(crate) fn enter_background(&mut self, presenter: WeakEntity<Workspace>) {
        self.is_in_background = true;
        // The next start does not restore a project that the user never opened.
        self.session_id.take();
        self.is_only_for_sessions = true;
        self.set_presenter(Some(presenter));
    }

    /// The user opened the project, so it gets its editors and belongs to the session.
    pub(crate) fn leave_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_in_background = false;
        self.show_worktree_trust_security_modal(false, window, cx);
        self.session_id = Some(self.app_state.session.read(cx).id().to_owned());
        self.is_only_for_sessions = false;
        self.update_history(cx);
        if let Some(items) = self.postponed_items.take() {
            items.open(window, cx).detach_and_log_err(cx);
        }
        self.serialize_workspace(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppState, DockData, DockPosition, DockStructure, MultiWorkspace, OpenMode, PathList,
        SerializedWorkspaceLocation, Toast, WorkspaceDb,
        dock::{PanelEvent, test::TestPanel},
        item::test::TestItem,
        notifications::NotificationId,
        persistence::model::{SerializedPane, SerializedPaneGroup, SerializedWorkspace},
        tests::init_test,
    };
    use gpui::{AppContext as _, Focusable as _, TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use util::{path, paths::PathStyle};

    #[derive(Default)]
    struct Requests(Vec<&'static str>);

    impl Global for Requests {}

    fn enable_session_tabs(cx: &mut App) {
        cx.set_global(SessionTabs {
            toggle_list: |_, cx| cx.default_global::<Requests>().0.push("toggle"),
            focus_list: |_, cx| cx.default_global::<Requests>().0.push("focus"),
            step: |forward, _, cx| {
                let name = if forward { "next" } else { "previous" };
                cx.default_global::<Requests>().0.push(name);
            },
        });
    }

    async fn open_window(
        cx: &mut TestAppContext,
    ) -> (
        Entity<MultiWorkspace>,
        Entity<Workspace>,
        &mut VisualTestContext,
    ) {
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(path!("/shown"), json!({ "file.txt": "" }))
            .await;
        let project = Project::test(fs, [Path::new(path!("/shown"))], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        (multi_workspace, workspace, cx)
    }

    fn add_panel_with_tabs(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<TestPanel> {
        workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel {
                shown_in_tabs: true,
                ..TestPanel::new(DockPosition::Right, 14, cx)
            });
            workspace.add_panel(panel.clone(), window, cx);
            panel
        })
    }

    fn saved_layout() -> DockData {
        DockData {
            visible: true,
            active_panel: Some("TestPanel".to_string()),
            zoom: false,
        }
    }

    fn right_dock_is_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
        workspace.read_with(cx, |workspace, cx| workspace.right_dock.read(cx).is_open())
    }

    #[gpui::test]
    async fn test_a_panel_shown_in_tabs_never_opens_its_dock(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(enable_session_tabs);
        let (_, workspace, cx) = open_window(cx).await;
        let panel = add_panel_with_tabs(&workspace, cx);

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<TestPanel>(window, cx);
            assert_eq!(
                workspace.focus_panel::<TestPanel>(window, cx).as_ref(),
                Some(&panel)
            );
            assert!(workspace.toggle_panel_focus::<TestPanel>(window, cx));
            workspace.reveal_panel::<TestPanel>(window, cx);
            assert!(
                panel.read(cx).tab_requests.is_empty(),
                "the panel is asked while its workspace is being updated"
            );
        });
        cx.run_until_parked();
        panel.update(cx, |_, cx| cx.emit(PanelEvent::Activate));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.tab_requests, [false, true, true, false, true]);
            assert!(panel.activation_history.is_empty());
        });
        assert!(!right_dock_is_open(&workspace, cx));

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_dock(DockPosition::Right, window, cx);
        });
        assert!(!right_dock_is_open(&workspace, cx));
    }

    #[gpui::test]
    async fn test_without_session_tabs_the_panel_opens_its_dock(cx: &mut TestAppContext) {
        init_test(cx);
        let (multi_workspace, workspace, cx) = open_window(cx).await;
        let panel = add_panel_with_tabs(&workspace, cx);

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<TestPanel>(window, cx);
            assert!(panel.read(cx).focus_handle(cx).is_focused(window));
        });
        assert!(right_dock_is_open(&workspace, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(!workspace.toggle_panel_focus::<TestPanel>(window, cx));
            workspace.close_panel::<TestPanel>(window, cx);
        });
        assert!(!right_dock_is_open(&workspace, cx));
        panel.read_with(cx, |panel, _| assert!(panel.tab_requests.is_empty()));

        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.toggle_sidebar(window, cx);
            assert!(multi_workspace.sidebar_open());
        });
    }

    #[gpui::test]
    async fn test_an_old_layout_does_not_bring_back_an_empty_dock(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(enable_session_tabs);
        for panel_is_first in [true, false] {
            let (_, workspace, cx) = open_window(cx).await;
            if panel_is_first {
                add_panel_with_tabs(&workspace, cx);
            }
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.right_dock.update(cx, |dock, cx| {
                    dock.restore_serialized_state(saved_layout(), window, cx);
                });
            });
            if !panel_is_first {
                add_panel_with_tabs(&workspace, cx);
            }
            assert!(!right_dock_is_open(&workspace, cx));
        }
    }

    #[gpui::test]
    async fn test_an_old_layout_is_restored_without_session_tabs(cx: &mut TestAppContext) {
        init_test(cx);
        let (_, workspace, cx) = open_window(cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.right_dock.update(cx, |dock, cx| {
                dock.restore_serialized_state(saved_layout(), window, cx);
            });
        });
        let panel = add_panel_with_tabs(&workspace, cx);
        assert!(right_dock_is_open(&workspace, cx));
        panel.read_with(cx, |panel, _| assert!(panel.active));
    }

    #[gpui::test]
    async fn test_the_list_of_sessions_replaces_the_sidebar(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(enable_session_tabs);
        let (multi_workspace, _, cx) = open_window(cx).await;
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.toggle_sidebar(window, cx);
            multi_workspace.focus_sidebar(window, cx);
            multi_workspace.open_sidebar(cx);
            assert!(!multi_workspace.sidebar_open());
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(cx.global::<Requests>().0, ["toggle", "focus"]));
    }

    #[gpui::test]
    async fn test_a_project_in_the_background_is_no_open_project(cx: &mut TestAppContext) {
        init_test(cx);
        let (multi_workspace, shown, cx) = open_window(cx).await;
        let project = shown.read_with(cx, |workspace, _| workspace.project().clone());
        let other_project = Project::test(
            project.read_with(cx, |project, _| project.fs().clone()),
            [],
            cx,
        )
        .await;
        let hidden = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            let workspace = cx.new(|cx| Workspace::test_new(other_project, window, cx));
            multi_workspace.hold_in_background(workspace.clone(), window, cx);
            workspace
        });
        cx.run_until_parked();
        multi_workspace.read_with(cx, |multi_workspace, cx| {
            assert_eq!(multi_workspace.workspace(), &shown);
            assert!(multi_workspace.is_in_background(&hidden));
            assert!(!multi_workspace.is_in_background(&shown));
            assert!(!multi_workspace.is_workspace_retained(&hidden));
            assert!(multi_workspace.project_group_keys().is_empty());
            assert_eq!(hidden.read(cx).session_id(), None);
            assert_eq!(hidden.read(cx).presenter().as_ref(), Some(&shown));
            assert_eq!(shown.read(cx).presenter(), None);
        });

        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(hidden.clone(), None, window, cx);
        });
        cx.run_until_parked();
        multi_workspace.update(cx, |multi_workspace, cx| {
            assert!(!multi_workspace.is_in_background(&hidden));
            assert!(multi_workspace.is_workspace_retained(&hidden));
            assert!(hidden.read(cx).session_id().is_some());
            assert_eq!(hidden.read(cx).presenter(), None);
            assert!(!multi_workspace.unload_background(&hidden, cx));
        });

        // Its dialogs follow the window to the project that is shown next.
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(shown.clone(), None, window, cx);
        });
        cx.run_until_parked();
        hidden.read_with(cx, |workspace, _| {
            assert_eq!(workspace.presenter().as_ref(), Some(&shown));
        });
    }

    #[gpui::test]
    async fn test_a_tab_opens_behind_wherever_the_focus_is(cx: &mut TestAppContext) {
        init_test(cx);
        let (_, workspace, cx) = open_window(cx).await;
        let add = |placement: TabPlacement, cx: &mut VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                let item = cx.new(TestItem::new);
                workspace.show_session_tab(Box::new(item.clone()), placement, window, cx);
                item
            })
        };
        let active = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.active_item(cx).map(|item| item.item_id())
            })
        };

        // Nothing is on the screen that it could stand behind.
        let first = add(TabPlacement::Behind, cx);
        assert_eq!(active(cx), Some(first.entity_id()));

        // The user works in a tool window.
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Right, 14, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.focus_panel::<TestPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        let panel_has_focus = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| panel.focus_handle(cx).contains_focused(window, cx))
        };
        assert!(panel_has_focus(cx));
        let behind = add(TabPlacement::Behind, cx);
        assert_eq!(active(cx), Some(first.entity_id()));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.show_session_tab(Box::new(behind.clone()), TabPlacement::Behind, window, cx);
        });
        assert_eq!(active(cx), Some(first.entity_id()));

        let shown = add(TabPlacement::Shown, cx);
        assert_eq!(active(cx), Some(shown.entity_id()));
        assert!(panel_has_focus(cx));

        let focused = add(TabPlacement::Focused, cx);
        cx.run_until_parked();
        assert_eq!(active(cx), Some(focused.entity_id()));
        add(TabPlacement::Shown, cx);
        assert_eq!(active(cx), Some(focused.entity_id()));
    }

    #[gpui::test]
    async fn test_a_project_in_the_background_asks_about_trust_later(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            enable_session_tabs(cx);
            project::trusted_worktrees::init(Default::default(), cx);
        });
        let (multi_workspace, shown, cx) = open_window(cx).await;
        let fs = shown.read_with(cx, |workspace, cx| {
            workspace.project().read(cx).fs().clone()
        });
        fs.as_fake()
            .insert_tree(path!("/hidden"), json!({ "file.txt": "" }))
            .await;
        let project =
            Project::test_with_worktree_trust(fs, [Path::new(path!("/hidden"))], cx).await;
        project.update(cx, |project, cx| {
            let worktrees = project.worktree_store();
            let id = project.worktrees(cx).next().unwrap().read(cx).id();
            let trusted = project::trusted_worktrees::TrustedWorktrees::try_get_global(cx).unwrap();
            trusted.update(cx, |trusted, cx| {
                assert!(!trusted.can_trust(&worktrees, id, cx));
            });
        });
        let hidden = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            let workspace = cx.new(|cx| Workspace::test_new(project, window, cx));
            multi_workspace.hold_in_background(workspace.clone(), window, cx);
            workspace
        });
        // The dialog itself needs an editor, which this crate has none of. So the check that opens it
        // is taken away before it runs.
        let is_asked = |cx: &mut VisualTestContext| {
            hidden.update(cx, |workspace, _| {
                workspace.worktree_trust_prompt_check.take().is_some()
            })
        };

        hidden.update_in(cx, |workspace, window, cx| {
            workspace.show_worktree_trust_security_modal(false, window, cx);
        });
        assert!(!is_asked(cx));
        hidden.update_in(cx, |workspace, window, cx| {
            workspace.ask_about_trust_in_tab(window, cx);
        });
        assert!(is_asked(cx));

        // The user opens the project.
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(hidden.clone(), None, window, cx);
        });
        assert!(is_asked(cx));
    }

    struct Question(gpui::FocusHandle);

    impl gpui::EventEmitter<gpui::DismissEvent> for Question {}

    impl gpui::Focusable for Question {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.0.clone()
        }
    }

    impl crate::ModalView for Question {}

    impl gpui::Render for Question {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::InteractiveElement::track_focus(gpui::div(), &self.0)
        }
    }

    #[gpui::test]
    async fn test_what_a_project_in_the_background_opens_is_on_the_screen(cx: &mut TestAppContext) {
        init_test(cx);
        // Of its own: a client takes the handlers of only one workspace store.
        let project = Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, shown, cx) = open_window(cx).await;
        let hidden = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            let workspace = cx.new(|cx| Workspace::test_new(project, window, cx));
            multi_workspace.hold_in_background(workspace.clone(), window, cx);
            workspace
        });
        cx.run_until_parked();

        // An action of the workspace on the screen can be what reaches the other one.
        let id = NotificationId::named("message".into());
        shown.update_in(cx, |_, window, cx| {
            hidden.update(cx, |hidden, cx| {
                let item = cx.new(TestItem::new);
                hidden.add_item_to_active_pane(Box::new(item), None, true, window, cx);
                hidden.show_toast(Toast::new(id.clone(), "Look here"), cx);
                hidden.toggle_modal(window, cx, |_, cx| Question(cx.focus_handle()));
                assert!(hidden.active_modal::<Question>(cx).is_some());
            });
        });
        cx.run_until_parked();
        shown.update_in(cx, |shown, window, cx| {
            assert_eq!(shown.items(cx).count(), 1);
            assert!(shown.has_notification(&id));
            assert!(shown.has_active_modal(window, cx));
        });
        hidden.update_in(cx, |hidden, window, cx| {
            assert_eq!(hidden.items(cx).count(), 0);
            assert!(!hidden.has_notification(&id));
            assert!(!hidden.has_active_modal(window, cx));
            hidden.dismiss_toast(&id, cx);
            hidden.hide_modal(window, cx);
        });
        cx.run_until_parked();
        shown.update_in(cx, |shown, window, cx| {
            assert!(!shown.has_notification(&id));
            assert!(!shown.has_active_modal(window, cx));
        });
    }

    #[gpui::test]
    async fn test_only_a_project_in_the_background_is_unloaded(cx: &mut TestAppContext) {
        init_test(cx);
        // Of its own: a client takes the handlers of only one workspace store.
        let project = Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, shown, cx) = open_window(cx).await;
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            assert!(!multi_workspace.unload_background(&shown, cx));
            let hidden = cx.new(|cx| Workspace::test_new(project, window, cx));
            multi_workspace.hold_in_background(hidden.clone(), window, cx);
            assert_eq!(multi_workspace.workspaces().count(), 2);
            assert!(multi_workspace.unload_background(&hidden, cx));
            assert_eq!(multi_workspace.workspaces().count(), 1);
            assert!(!multi_workspace.unload_background(&hidden, cx));
        });
    }

    #[gpui::test]
    async fn test_a_project_loads_in_the_background_without_its_editors(cx: &mut TestAppContext) {
        init_test(cx);
        let app_state = cx.update(AppState::test);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/hidden"), json!({ "file.txt": "" }))
            .await;
        let (multi_workspace, shown, cx) = open_window(cx).await;
        let db = cx.update(|_, cx| WorkspaceDb::global(cx));
        let workspace_id = db.next_id().await.unwrap();
        let saved_docks = DockStructure {
            right: saved_layout(),
            ..DockStructure::default()
        };
        db.save_workspace(SerializedWorkspace {
            id: workspace_id,
            paths: PathList::new(&[path!("/hidden")]),
            identity_paths: None,
            location: SerializedWorkspaceLocation::Local,
            center_group: SerializedPaneGroup::Pane(SerializedPane::new(Vec::new(), true, 0)),
            window_bounds: Default::default(),
            display: Default::default(),
            docks: saved_docks.clone(),
            centered_layout: false,
            bookmarks: Default::default(),
            breakpoints: Default::default(),
            session_id: None,
            window_id: None,
            user_toolchains: Default::default(),
            recent_navigation_history: Default::default(),
            path_style: PathStyle::local(),
        })
        .await;

        let opening = cx.update(|window, cx| {
            Workspace::new_local(
                vec![PathBuf::from(path!("/hidden"))],
                app_state,
                window.window_handle().downcast::<MultiWorkspace>(),
                None,
                None,
                OpenMode::Background,
                cx,
            )
        });
        cx.run_until_parked();
        let hidden = opening.await.unwrap().workspace;
        cx.run_until_parked();

        hidden.read_with(cx, |workspace, _| {
            assert_eq!(workspace.database_id(), Some(workspace_id));
            assert!(workspace.postponed_items.is_some());
        });
        shown.update_in(cx, |workspace, window, cx| {
            assert!(workspace.focus_handle(cx).contains_focused(window, cx));
        });
        // Whatever the background project saves meanwhile, its layout stays.
        hidden
            .update_in(cx, |workspace, window, cx| {
                workspace.flush_serialization(window, cx)
            })
            .await;
        let docks = db.workspace_for_id(workspace_id).unwrap().docks;
        assert_eq!(docks, saved_docks);

        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(hidden.clone(), None, window, cx);
        });
        cx.run_until_parked();
        hidden.read_with(cx, |workspace, _| {
            assert!(workspace.postponed_items.is_none());
            assert!(!workspace.is_restoring());
        });
    }

    #[gpui::test]
    async fn test_a_project_is_a_recent_one_once_the_user_opened_it(cx: &mut TestAppContext) {
        init_test(cx);
        let app_state = cx.update(AppState::test);
        let fs = app_state.fs.clone();
        fs.as_fake()
            .insert_tree(path!("/of-session"), json!({ "file.txt": "" }))
            .await;
        let (multi_workspace, _, cx) = open_window(cx).await;
        let db = cx.update(|_, cx| WorkspaceDb::global(cx));
        let is_recent = async || {
            db.recent_project_workspaces(fs.as_ref())
                .await
                .unwrap()
                .iter()
                .any(|workspace| workspace.paths.paths() == [PathBuf::from(path!("/of-session"))])
        };

        let opening = cx.update(|window, cx| {
            Workspace::new_local(
                vec![PathBuf::from(path!("/of-session"))],
                app_state,
                window.window_handle().downcast::<MultiWorkspace>(),
                None,
                None,
                OpenMode::Background,
                cx,
            )
        });
        cx.run_until_parked();
        let of_session = opening.await.unwrap().workspace;
        of_session
            .update_in(cx, |workspace, window, cx| {
                workspace.flush_serialization(window, cx)
            })
            .await;
        assert!(db.has_workspace_for_roots(&[path!("/of-session")]));
        assert!(!is_recent().await);

        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(of_session.clone(), None, window, cx);
        });
        of_session
            .update_in(cx, |workspace, window, cx| {
                workspace.flush_serialization(window, cx)
            })
            .await;
        assert!(is_recent().await);
    }

    /// A row of version 1.0.1: only the history of files shows that the user opened the project.
    #[gpui::test]
    async fn test_a_session_keeps_an_older_worktree_of_the_user_and_its_history(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let app_state = cx.update(AppState::test);
        let fs = app_state.fs.clone();
        let folder = PathBuf::from(path!("/of-user/worktrees/fix"));
        fs.as_fake()
            .insert_tree(
                &folder,
                json!({ ".git": "gitdir: /of-user/.git/worktrees/fix", "file.txt": "" }),
            )
            .await;
        let (_, _, cx) = open_window(cx).await;
        let db = cx.update(|_, cx| WorkspaceDb::global(cx));
        let workspace_id = db.next_id().await.unwrap();
        let history = vec![folder.join("file.txt")];
        db.save_workspace(SerializedWorkspace {
            id: workspace_id,
            paths: PathList::new(&[&folder]),
            identity_paths: None,
            location: SerializedWorkspaceLocation::Local,
            center_group: SerializedPaneGroup::Pane(SerializedPane::new(Vec::new(), true, 0)),
            window_bounds: Default::default(),
            display: Default::default(),
            docks: DockStructure::default(),
            centered_layout: false,
            bookmarks: Default::default(),
            breakpoints: Default::default(),
            session_id: None,
            window_id: None,
            user_toolchains: Default::default(),
            recent_navigation_history: history.clone(),
            path_style: PathStyle::local(),
        })
        .await;

        let opening = cx.update(|window, cx| {
            Workspace::new_local(
                vec![folder.clone()],
                app_state,
                window.window_handle().downcast::<MultiWorkspace>(),
                None,
                None,
                OpenMode::Background,
                cx,
            )
        });
        cx.run_until_parked();
        let of_session = opening.await.unwrap().workspace;
        of_session
            .update_in(cx, |workspace, window, cx| {
                assert_eq!(workspace.database_id(), Some(workspace_id));
                workspace.flush_serialization(window, cx)
            })
            .await;

        let recent = db.recent_project_workspaces(fs.as_ref()).await.unwrap();
        assert!(
            recent
                .iter()
                .any(|workspace| workspace.workspace_id == workspace_id)
        );
        let origin = db::feather_project_origins::project_origin(&db, workspace_id.into());
        assert_eq!(
            origin.unwrap(),
            db::feather_project_origins::ProjectOrigin::User
        );
        let saved = db.workspace_for_id(workspace_id).unwrap();
        assert_eq!(saved.recent_navigation_history, history);
    }
}
