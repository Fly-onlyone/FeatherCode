use super::*;
use fs::FakeFs;
use gpui::{
    Action as _, EventEmitter, FocusHandle, Focusable, Modifiers, TestAppContext,
    VisualTestContext, actions,
};
use project::Project;
use workspace::{MultiWorkspace, Panel, dock::PanelEvent};

actions!(feather_shell_test, [ToggleTestToolWindow]);

const PROJECT: u8 = 0;
const STRUCTURE: u8 = 1;
const TERMINAL: u8 = 2;
const DEBUGGER: u8 = 3;

/// `KIND` gives each panel a type of its own, because a dock identifies a panel by its
/// type's name and `toggle_panel_focus` finds one by type.
struct TestToolWindow<const KIND: u8> {
    position: DockPosition,
    focus_handle: FocusHandle,
}

impl<const KIND: u8> EventEmitter<PanelEvent> for TestToolWindow<KIND> {}

impl<const KIND: u8> Focusable for TestToolWindow<KIND> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl<const KIND: u8> Render for TestToolWindow<KIND> {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus_handle)
    }
}

impl<const KIND: u8> Panel for TestToolWindow<KIND> {
    fn persistent_name() -> &'static str {
        match KIND {
            PROJECT => "Project",
            STRUCTURE => "Structure",
            TERMINAL => "Terminal",
            _ => "Debugger",
        }
    }

    fn panel_key() -> &'static str {
        Self::persistent_name()
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, _position: DockPosition) -> bool {
        true
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.position = position;
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(300.)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(match KIND {
            PROJECT => IconName::FileTree,
            STRUCTURE => IconName::ListTree,
            TERMINAL => IconName::Terminal,
            _ => IconName::Debug,
        })
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some(Self::persistent_name())
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        ToggleTestToolWindow.boxed_clone()
    }

    fn activation_priority(&self) -> u32 {
        u32::from(KIND)
    }
}

async fn init_workspace(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        crate::init(cx);
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    (workspace, cx)
}

fn add_tool_window<const KIND: u8>(
    workspace: &Entity<Workspace>,
    position: DockPosition,
    cx: &mut VisualTestContext,
) -> Entity<TestToolWindow<KIND>> {
    workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| TestToolWindow::<KIND> {
            position,
            focus_handle: cx.focus_handle(),
        });
        workspace.add_panel(panel.clone(), window, cx);
        panel
    })
}

fn titles(dock: &Entity<Dock>, window: &Window, cx: &App) -> Vec<&'static str> {
    dock_buttons(dock, window, cx)
        .into_iter()
        .map(|button| button.title)
        .collect()
}

fn all_titles(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> [Vec<&'static str>; 3] {
    workspace.update_in(cx, |workspace, window, cx| {
        [
            titles(workspace.left_dock(), window, cx),
            titles(workspace.bottom_dock(), window, cx),
            titles(workspace.right_dock(), window, cx),
        ]
    })
}

#[gpui::test]
async fn test_stripes_list_the_panels_of_each_dock_in_order(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    add_tool_window::<TERMINAL>(&workspace, DockPosition::Bottom, cx);
    add_tool_window::<DEBUGGER>(&workspace, DockPosition::Right, cx);
    cx.run_until_parked();

    assert_eq!(
        all_titles(&workspace, cx),
        [
            vec!["Project", "Structure"],
            vec!["Terminal"],
            vec!["Debugger"]
        ]
    );

    let project = cx.debug_bounds("ICON-FileTree").expect("Project button");
    let structure = cx.debug_bounds("ICON-ListTree").expect("Structure button");
    let terminal = cx.debug_bounds("ICON-Terminal").expect("Terminal button");
    let debugger = cx.debug_bounds("ICON-Debug").expect("Debugger button");
    assert!(project.origin.y < structure.origin.y);
    assert!(structure.origin.y < terminal.origin.y);
    assert_eq!(project.origin.x, terminal.origin.x);
    assert!(project.origin.x < debugger.origin.x);
}

#[gpui::test]
async fn test_stripe_button_opens_and_closes_its_panel(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    workspace.update_in(cx, |workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleTestToolWindow, window, cx| {
            workspace.toggle_panel_focus::<TestToolWindow<PROJECT>>(window, cx);
        });
    });
    let panel = add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    cx.run_until_parked();

    let button = cx.debug_bounds("ICON-FileTree").expect("Project button");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    workspace.update_in(cx, |workspace, window, cx| {
        let dock = workspace.left_dock().read(cx);
        assert!(is_shown(dock, panel.entity_id()));
        assert!(panel.read(cx).focus_handle(cx).contains_focused(window, cx));
    });

    let button = cx.debug_bounds("ICON-FileTree").expect("Project button");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(!workspace.left_dock().read(cx).is_open());
    });
}

#[gpui::test]
async fn test_turning_the_setting_off_removes_the_stripe_buttons(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    cx.run_until_parked();
    let stripe_button = cx.debug_bounds("ICON-FileTree").expect("stripe button");

    cx.update_global(|store: &mut SettingsStore, cx| {
        store.update_user_settings(cx, |settings| {
            settings.workspace.tool_window_stripes = Some(false);
        });
    });
    cx.run_until_parked();

    assert!(all_titles(&workspace, cx).iter().all(Vec::is_empty));
    let status_bar_button = cx.debug_bounds("ICON-FileTree").expect("status bar button");
    assert!(status_bar_button.origin.y > stripe_button.origin.y);
}
