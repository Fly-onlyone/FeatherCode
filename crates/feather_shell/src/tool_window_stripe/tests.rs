use super::*;
use fs::FakeFs;
use gpui::{
    Action as _, EventEmitter, FocusHandle, Focusable, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, actions,
};
use project::Project;
use workspace::{MultiWorkspace, Panel, dock::PanelEvent};

actions!(feather_shell_test, [ToggleTestToolWindow]);

const PROJECT: u8 = 0;
const STRUCTURE: u8 = 1;
const TERMINAL: u8 = 2;
const DEBUGGER: u8 = 3;
/// Has no button, as long as there is nothing in it.
const FIND: u8 = 4;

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
        div()
            .size_full()
            .debug_selector(|| Self::persistent_name().to_string())
            .track_focus(&self.focus_handle)
    }
}

impl<const KIND: u8> Panel for TestToolWindow<KIND> {
    fn persistent_name() -> &'static str {
        match KIND {
            PROJECT => "Project",
            STRUCTURE => "Structure",
            TERMINAL => "Terminal",
            FIND => "Find Panel",
            5 => "Window 5",
            6 => "Window 6",
            7 => "Window 7",
            8 => "Window 8",
            9 => "Window 9",
            10 => "Window 10",
            11 => "Window 11",
            12 => "Window 12",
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
        match KIND {
            PROJECT => Some(IconName::FileTree),
            STRUCTURE => Some(IconName::ListTree),
            TERMINAL => Some(IconName::Terminal),
            FIND => None,
            5.. => Some(IconName::Blocks),
            _ => Some(IconName::Debug),
        }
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
    dock_buttons(dock, false, window, cx)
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

/// Project in the upper half of the left side and Structure in the lower one, both open.
async fn split_left_side(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    EntityId,
    EntityId,
    &mut VisualTestContext,
) {
    let (workspace, cx) = init_workspace(cx).await;
    let project = add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    let structure = add_tool_window::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    cx.update(|_, cx| {
        ToolWindowLayout::set("Structure", cx, |preferences| {
            preferences.is_in_lower_half = true
        })
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<TestToolWindow<PROJECT>>(window, cx);
        workspace.focus_panel::<TestToolWindow<STRUCTURE>>(window, cx);
    });
    cx.run_until_parked();
    (workspace, project.entity_id(), structure.entity_id(), cx)
}

fn shown_on_the_left(
    workspace: &Entity<Workspace>,
    panels: [EntityId; 2],
    cx: &mut VisualTestContext,
) -> [bool; 2] {
    workspace.read_with(cx, |workspace, cx| {
        let dock = workspace.left_dock().read(cx);
        panels.map(|panel| is_shown(dock, panel))
    })
}

#[gpui::test]
async fn test_two_tool_windows_share_a_side(cx: &mut TestAppContext) {
    let (workspace, project, structure, cx) = split_left_side(cx).await;

    assert_eq!(
        shown_on_the_left(&workspace, [project, structure], cx),
        [true, true]
    );
    let upper = cx.debug_bounds("Project").expect("Project window");
    let lower = cx.debug_bounds("Structure").expect("Structure window");
    assert!(upper.origin.y < lower.origin.y);
    assert_eq!(upper.size.width, lower.size.width);

    // The button of one of the two hides only that one.
    let button = cx.debug_bounds("ICON-FileTree").expect("Project button");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shown_on_the_left(&workspace, [project, structure], cx),
        [false, true]
    );
}

#[gpui::test]
async fn test_hiding_a_split_side_by_key_keeps_the_other_window(cx: &mut TestAppContext) {
    let (workspace, project, structure, cx) = split_left_side(cx).await;

    cx.dispatch_action(workspace::CloseActiveDock);
    cx.run_until_parked();

    // Structure was opened last, so it has the focus.
    assert_eq!(
        shown_on_the_left(&workspace, [project, structure], cx),
        [true, false]
    );
}

#[gpui::test]
async fn test_a_dragged_button_takes_the_place_of_the_other(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    add_tool_window::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    cx.run_until_parked();

    let from = cx.debug_bounds("ICON-ListTree").expect("Structure button");
    let to = cx.debug_bounds("ICON-FileTree").expect("Project button");
    cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(to.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(all_titles(&workspace, cx)[0], vec!["Structure", "Project"]);
}

#[gpui::test]
async fn test_a_window_taken_off_the_stripe_is_among_the_others(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    add_tool_window::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ICON-Ellipsis").is_none());

    cx.update(|_, cx| {
        ToolWindowLayout::set("Structure", cx, |preferences| {
            preferences.is_hidden_from_stripe = true
        })
    });
    cx.run_until_parked();

    assert_eq!(all_titles(&workspace, cx)[0], vec!["Project"]);
    assert!(cx.debug_bounds("ICON-Ellipsis").is_some());
}

#[gpui::test]
async fn test_a_window_without_a_button_has_one_while_it_is_open(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    workspace.update_in(cx, |workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleTestToolWindow, window, cx| {
            workspace.toggle_panel_focus::<TestToolWindow<FIND>>(window, cx);
        });
    });
    let panel = add_tool_window::<FIND>(&workspace, DockPosition::Left, cx);
    cx.run_until_parked();
    assert!(all_titles(&workspace, cx)[0].is_empty());

    let more = cx.debug_bounds("ICON-Ellipsis").expect("More button");
    cx.simulate_click(more.center(), Modifiers::none());
    cx.run_until_parked();
    let icon = cx.update(|window, cx| icon_of(&panel, window, cx));
    assert_eq!(icon, IconName::MagnifyingGlass);
    let entry = cx
        .debug_bounds("MENU_ITEM-Find Panel")
        .expect("the entry of the menu");
    cx.simulate_click(entry.center(), Modifiers::none());
    cx.run_until_parked();
    let is_open = |workspace: &Workspace, cx: &App| {
        is_shown(workspace.left_dock().read(cx), panel.entity_id())
    };
    assert!(workspace.read_with(cx, is_open));
    assert_eq!(all_titles(&workspace, cx)[0], vec!["Find Panel"]);

    let button = cx
        .debug_bounds("ICON-MagnifyingGlass")
        .expect("Find button");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(!workspace.read_with(cx, is_open));
    assert!(all_titles(&workspace, cx)[0].is_empty());
}

fn zoom_to_200_percent(height: f32, cx: &mut VisualTestContext) {
    cx.update_global(|store: &mut SettingsStore, cx| {
        store.update_user_settings(cx, |settings| settings.theme.ide_zoom = Some(200));
    });
    cx.simulate_resize(gpui::size(px(1024.), px(height)));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
async fn test_buttons_without_room_are_among_the_others(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    workspace.update_in(cx, |workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleTestToolWindow, window, cx| {
            workspace.toggle_panel_focus::<TestToolWindow<8>>(window, cx);
        });
    });
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    add_tool_window::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    add_tool_window::<5>(&workspace, DockPosition::Left, cx);
    add_tool_window::<6>(&workspace, DockPosition::Left, cx);
    add_tool_window::<7>(&workspace, DockPosition::Left, cx);
    let panel = add_tool_window::<8>(&workspace, DockPosition::Left, cx);
    add_tool_window::<TERMINAL>(&workspace, DockPosition::Bottom, cx);
    add_tool_window::<9>(&workspace, DockPosition::Bottom, cx);
    add_tool_window::<10>(&workspace, DockPosition::Bottom, cx);
    add_tool_window::<11>(&workspace, DockPosition::Bottom, cx);
    let names = [
        "stripe-button-Project",
        "stripe-button-Structure",
        "stripe-button-Window 5",
        "stripe-button-Window 6",
        "stripe-button-Window 7",
        "stripe-button-Window 8",
        "stripe-button-Terminal",
        "stripe-button-Window 9",
        "stripe-button-Window 10",
        "stripe-button-Window 11",
    ];
    cx.simulate_resize(gpui::size(px(1920.), px(1080.)));
    cx.run_until_parked();
    assert!(
        names
            .into_iter()
            .all(|name| cx.debug_bounds(name).is_some())
    );
    assert!(cx.debug_bounds("ICON-Ellipsis").is_none());

    zoom_to_200_percent(500., cx);

    for name in names {
        if let Some(bounds) = cx.debug_bounds(name) {
            assert!(bounds.bottom() <= px(500.), "{name}: {bounds:?}");
        }
    }
    assert!(cx.debug_bounds("stripe-button-Project").is_some());
    assert!(cx.debug_bounds("stripe-button-Terminal").is_some());
    assert!(cx.debug_bounds("stripe-button-Window 8").is_none());
    let more = cx.debug_bounds("ICON-Ellipsis").expect("More button");
    assert!(more.bottom() <= px(500.), "{more:?}");

    cx.simulate_click(more.center(), Modifiers::none());
    cx.run_until_parked();
    let entry = cx
        .debug_bounds("MENU_ITEM-Window 8")
        .expect("the entry of the menu");
    cx.simulate_click(entry.center(), Modifiers::none());
    cx.run_until_parked();

    let is_open = |workspace: &Workspace, cx: &App| {
        is_shown(workspace.left_dock().read(cx), panel.entity_id())
    };
    assert!(workspace.read_with(cx, is_open));
    cx.update(|_, cx| {
        assert!(!ToolWindowLayout::preferences("Window 8", cx).is_hidden_from_stripe);
    });
    let button = cx
        .debug_bounds("stripe-button-Window 8")
        .expect("an open window has its button");
    assert!(button.bottom() <= px(500.), "{button:?}");

    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(!workspace.read_with(cx, is_open));
}

#[gpui::test]
async fn test_the_left_stripe_lists_what_the_right_one_has_no_room_for(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    add_tool_window::<5>(&workspace, DockPosition::Right, cx);
    add_tool_window::<6>(&workspace, DockPosition::Right, cx);
    add_tool_window::<7>(&workspace, DockPosition::Right, cx);
    add_tool_window::<8>(&workspace, DockPosition::Right, cx);
    add_tool_window::<9>(&workspace, DockPosition::Right, cx);
    add_tool_window::<10>(&workspace, DockPosition::Right, cx);
    add_tool_window::<11>(&workspace, DockPosition::Right, cx);
    add_tool_window::<12>(&workspace, DockPosition::Right, cx);
    cx.run_until_parked();

    zoom_to_200_percent(500., cx);

    assert!(cx.debug_bounds("stripe-button-Window 12").is_none());
    let more = cx.debug_bounds("ICON-Ellipsis").expect("More button");
    cx.simulate_click(more.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("MENU_ITEM-Window 12").is_some());
}

#[gpui::test]
async fn test_a_zoomed_tool_window_is_as_wide_as_its_header_needs(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<TestToolWindow<PROJECT>>(window, cx);
    });
    cx.simulate_resize(gpui::size(px(1920.), px(1080.)));
    cx.run_until_parked();
    let usual = cx.debug_bounds("Project").expect("Project window");
    assert!(
        usual.size.width > px(290.) && usual.size.width <= px(300.),
        "{usual:?}"
    );

    zoom_to_200_percent(768., cx);

    let zoomed = cx.debug_bounds("Project").expect("Project window");
    // 17 rems of 28 pixels, less the line at the edge.
    assert!(zoomed.size.width > px(470.), "{zoomed:?}");
    // The editor keeps its own width, 10 rems.
    assert!(zoomed.right() <= px(1024. - 280.), "{zoomed:?}");
}

#[gpui::test]
async fn test_an_unpinned_window_hides_when_the_editor_takes_the_focus(cx: &mut TestAppContext) {
    let (workspace, cx) = init_workspace(cx).await;
    add_tool_window::<PROJECT>(&workspace, DockPosition::Left, cx);
    cx.update(|_, cx| {
        ToolWindowLayout::set("Project", cx, |preferences| {
            preferences.mode = workspace::ToolWindowMode::DockUnpinned
        })
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<TestToolWindow<PROJECT>>(window, cx);
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.left_dock().read(cx).is_open());
    });

    workspace.update_in(cx, |workspace, window, cx| {
        let focus_handle = workspace.active_pane().focus_handle(cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        assert!(!workspace.left_dock().read(cx).is_open());
    });
}

#[gpui::test]
async fn test_a_split_comes_back_after_the_focus_moved_to_the_other_half(cx: &mut TestAppContext) {
    let (workspace, project, structure, cx) = split_left_side(cx).await;
    let upper = cx.debug_bounds("Project").expect("Project window");
    cx.simulate_click(upper.center(), Modifiers::none());
    cx.run_until_parked();

    workspace.update_in(cx, |workspace, window, cx| {
        workspace
            .left_dock()
            .clone()
            .update(cx, |dock, cx| dock.feather_restore_split_again(window, cx));
    });
    cx.run_until_parked();

    assert_eq!(
        shown_on_the_left(&workspace, [project, structure], cx),
        [true, true]
    );
}

#[gpui::test]
async fn test_a_window_moved_to_the_other_half_stays_on_the_screen(cx: &mut TestAppContext) {
    let (workspace, project, structure, cx) = split_left_side(cx).await;

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.move_tool_window(project, DockPosition::Left, true, window, cx)
    });
    cx.run_until_parked();

    assert_eq!(
        shown_on_the_left(&workspace, [project, structure], cx),
        [true, false]
    );
}
