use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;

use super::*;
use crate::{MultiWorkspace, dock::test::TestPanel};

async fn init_test_panel(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Entity<TestPanel>, &mut VisualTestContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
        workspace.add_panel(panel.clone(), window, cx);
        workspace.focus_panel::<TestPanel>(window, cx);
        panel
    });
    cx.run_until_parked();
    (workspace, panel, cx)
}

#[gpui::test]
async fn test_hide_closes_the_side_of_the_tool_window(cx: &mut TestAppContext) {
    let (workspace, panel, cx) = init_test_panel(cx).await;

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.hide_tool_window(panel.entity_id(), window, cx)
    });
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        assert!(!workspace.left_dock().read(cx).is_open());
    });
}

#[gpui::test]
async fn test_move_to_takes_the_window_to_the_side_and_half(cx: &mut TestAppContext) {
    let (workspace, panel, cx) = init_test_panel(cx).await;

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.move_tool_window(panel.entity_id(), DockPosition::Right, true, window, cx)
    });
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        let dock = workspace.right_dock().read(cx);
        assert!(dock.feather_is_shown(panel.entity_id()));
        assert!(ToolWindowLayout::preferences("TestPanel", cx).is_in_lower_half);
    });
}

#[gpui::test]
async fn test_stretching_changes_the_width_of_the_side(cx: &mut TestAppContext) {
    let (workspace, panel, cx) = init_test_panel(cx).await;
    let width = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .left_dock()
                .read(cx)
                .stored_active_panel_size(window, cx)
        })
    };
    let before = width(cx);

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.stretch_tool_window(panel.entity_id(), true, window, cx)
    });
    cx.run_until_parked();

    assert!(width(cx) > before);
}

#[gpui::test]
async fn test_the_choices_for_a_tool_window_are_remembered(cx: &mut TestAppContext) {
    let (_, _, cx) = init_test_panel(cx).await;
    cx.update(|_, cx| {
        ToolWindowLayout::set("TestPanel", cx, |preferences| {
            preferences.mode = ToolWindowMode::DockUnpinned;
            preferences.order = Some(3);
        });
        ToolWindowLayout::toggle_names(cx);
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        cx.set_global(ToolWindowLayout::default());
        ToolWindowLayout::load(cx);
        let preferences = ToolWindowLayout::preferences("TestPanel", cx);
        assert_eq!(preferences.mode, ToolWindowMode::DockUnpinned);
        assert_eq!(preferences.order, Some(3));
        assert!(ToolWindowLayout::shows_names(cx));
    });
}

struct Dialog {
    focus_handle: FocusHandle,
}

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus_handle).size_4()
    }
}

impl gpui::Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui::EventEmitter<gpui::DismissEvent> for Dialog {}

impl crate::ModalView for Dialog {}

#[gpui::test]
async fn test_an_unpinned_window_waits_for_a_dialog_and_hides_for_the_editor(
    cx: &mut TestAppContext,
) {
    let (workspace, _, cx) = init_test_panel(cx).await;
    cx.update(|_, cx| {
        ToolWindowLayout::set("TestPanel", cx, |preferences| {
            preferences.mode = ToolWindowMode::DockUnpinned
        })
    });

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| Dialog {
            focus_handle: cx.focus_handle(),
        });
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.left_dock().read(cx).is_open());
    });

    workspace.update_in(cx, |workspace, window, cx| {
        let focus_handle = gpui::Focusable::focus_handle(workspace.active_pane().read(cx), cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(!workspace.left_dock().read(cx).is_open());
    });
}

#[gpui::test]
fn test_the_choices_of_an_older_and_a_later_version_are_read(cx: &mut TestAppContext) {
    let saved = r#"{
        "windows": {
            "Project": { "is_unpinned": true, "order": 2 },
            "Structure": { "is_unpinned": false },
            "Run": { "mode": "a mode that this version does not know", "is_in_lower_half": true }
        }
    }"#;
    let layout: ToolWindowLayout = serde_json::from_str(saved).unwrap();
    cx.update(|cx| {
        cx.set_global(layout);
        let project = ToolWindowLayout::preferences("Project", cx);
        assert_eq!(project.mode, ToolWindowMode::DockUnpinned);
        assert_eq!(project.order, Some(2));
        let structure = ToolWindowLayout::preferences("Structure", cx);
        assert_eq!(structure.mode, ToolWindowMode::DockPinned);
        let run = ToolWindowLayout::preferences("Run", cx);
        assert_eq!(run.mode, ToolWindowMode::DockPinned);
        assert!(run.is_in_lower_half);
    });
}

#[test]
fn test_every_mode_survives_a_restart() {
    for (_, mode) in VIEW_MODES {
        let preferences = ToolWindowPreferences {
            mode,
            floating_place: Some(FloatingPlace::default()),
            ..Default::default()
        };
        let json = serde_json::to_string(&preferences).unwrap();
        assert_eq!(
            serde_json::from_str::<ToolWindowPreferences>(&json).unwrap(),
            preferences
        );
    }
}
