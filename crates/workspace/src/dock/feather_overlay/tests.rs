use fs::FakeFs;
use gpui::{ClickEvent, Modifiers, TestAppContext, VisualTestContext, actions};
use project::Project;

use super::*;
use crate::{CloseActiveDock, ModalView, MultiWorkspace, ToggleAllDocks};

actions!(feather_overlay_test, [ToggleTestWindow]);

const PROJECT: u8 = 0;
const STRUCTURE: u8 = 1;
const TERMINAL: u8 = 2;

/// A panel with a button at the start of its header and the usual actions below. `KIND` gives each one a type and a name of
/// its own.
struct TestWindow<const KIND: u8> {
    position: DockPosition,
    focus_handle: FocusHandle,
    is_active: bool,
    clicks: usize,
}

impl<const KIND: u8> EventEmitter<PanelEvent> for TestWindow<KIND> {}

impl<const KIND: u8> Focusable for TestWindow<KIND> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl<const KIND: u8> Render for TestWindow<KIND> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .debug_selector(|| Self::persistent_name().to_string())
            .track_focus(&self.focus_handle)
            .child(
                div()
                    .id("button")
                    .debug_selector(|| format!("{}-button", Self::persistent_name()))
                    .size(px(20.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.clicks += 1)),
            )
            .child(crate::tool_window_actions(cx.entity_id(), cx))
    }
}

impl<const KIND: u8> Panel for TestWindow<KIND> {
    fn persistent_name() -> &'static str {
        match KIND {
            PROJECT => "Project",
            STRUCTURE => "Structure",
            _ => "Terminal",
        }
    }

    fn panel_key() -> &'static str {
        Self::persistent_name()
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.update_global::<SettingsStore, _>(|_, _| {});
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(300.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        None
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some(Self::persistent_name())
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        ToggleTestWindow.boxed_clone()
    }

    fn set_active(&mut self, active: bool, _: &mut Window, _: &mut Context<Self>) {
        self.is_active = active;
    }

    fn activation_priority(&self) -> u32 {
        u32::from(KIND)
    }
}

struct Dialog {
    focus_handle: FocusHandle,
}

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus_handle).size_4()
    }
}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<gpui::DismissEvent> for Dialog {}

impl ModalView for Dialog {}

async fn init(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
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
    cx.simulate_resize(size(px(1200.), px(900.)));
    cx.run_until_parked();
    (workspace, cx)
}

fn add<const KIND: u8>(
    workspace: &Entity<Workspace>,
    position: DockPosition,
    cx: &mut VisualTestContext,
) -> Entity<TestWindow<KIND>> {
    workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| TestWindow::<KIND> {
            position,
            focus_handle: cx.focus_handle(),
            is_active: false,
            clicks: 0,
        });
        workspace.add_panel(panel.clone(), window, cx);
        panel
    })
}

fn set_mode(panel_key: &str, mode: ToolWindowMode, cx: &mut VisualTestContext) {
    cx.update(|_, cx| ToolWindowLayout::set(panel_key, cx, |preferences| preferences.mode = mode));
    cx.run_until_parked();
}

fn focus<const KIND: u8>(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<TestWindow<KIND>>(window, cx);
    });
    cx.run_until_parked();
}

fn focus_editor(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        let focus_handle = workspace.active_pane().read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();
}

fn shown<const COUNT: usize>(
    workspace: &Entity<Workspace>,
    panels: [EntityId; COUNT],
    cx: &mut VisualTestContext,
) -> [bool; COUNT] {
    workspace.read_with(cx, |workspace, cx| {
        panels.map(|panel_id| {
            workspace
                .tool_window_dock(panel_id, cx)
                .is_some_and(|dock| dock.read(cx).feather_is_shown(panel_id))
        })
    })
}

fn area(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    workspace.read_with(cx, |workspace, _| workspace.bounds)
}

fn width_of_left_side(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Pixels {
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace
                .left_dock()
                .read(cx)
                .stored_active_panel_size(window, cx)
        })
        .expect("the left side is open")
}

fn drag(from: Point<Pixels>, distance: Point<Pixels>, cx: &mut VisualTestContext) {
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    // The card follows from the place where the drag is recognized.
    let start = from + point(px(4.), px(4.));
    cx.simulate_mouse_down(from, button, modifiers);
    cx.simulate_mouse_move(start, button, modifiers);
    cx.simulate_mouse_move(start + distance, button, modifiers);
    cx.simulate_mouse_up(start + distance, button, modifiers);
    cx.run_until_parked();
}

/// A menu takes the focus two frames after it opened.
fn draw_frames(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }
}

fn card(selector: &'static str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds(selector).expect("a card is drawn")
}

#[track_caller]
fn assert_inside(card: Bounds<Pixels>, area: Bounds<Pixels>) {
    let tolerance = px(0.5);
    assert!(
        card.left() >= area.left() - tolerance
            && card.top() >= area.top() - tolerance
            && card.right() <= area.right() + tolerance
            && card.bottom() <= area.bottom() + tolerance,
        "{card:?} is not inside {area:?}"
    );
}

#[gpui::test]
async fn test_an_undocked_window_lies_over_the_editor_and_hides_for_it(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let project = add::<PROJECT>(&workspace, DockPosition::Left, cx).entity_id();
    set_mode("Project", ToolWindowMode::Undock, cx);
    focus::<PROJECT>(&workspace, cx);

    let area = area(&workspace, cx);
    let card = card("card-Project", cx);
    assert_eq!(card.origin, area.origin);
    assert_eq!(card.size, size(px(300.), area.size.height));
    workspace.read_with(cx, |workspace, cx| {
        let dock = workspace.left_dock().read(cx);
        assert!(dock.is_open());
        assert!(dock.visible_panel().is_none(), "it takes no room");
    });

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| Dialog {
            focus_handle: cx.focus_handle(),
        });
    });
    cx.run_until_parked();
    assert_eq!(shown(&workspace, [project], cx), [true]);

    focus_editor(&workspace, cx);
    assert_eq!(shown(&workspace, [project], cx), [false]);
    assert!(cx.debug_bounds("card-Project").is_none());
}

#[gpui::test]
async fn test_a_click_in_the_editor_hides_an_undocked_window_without_the_focus(
    cx: &mut TestAppContext,
) {
    let (workspace, cx) = init(cx).await;
    let project = add::<PROJECT>(&workspace, DockPosition::Left, cx).entity_id();
    set_mode("Project", ToolWindowMode::Undock, cx);
    focus_editor(&workspace, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_panel::<TestWindow<PROJECT>>(window, cx)
    });
    cx.run_until_parked();
    assert_eq!(shown(&workspace, [project], cx), [true]);

    // Its line is not the editor.
    let card = card("card-Project", cx);
    let line = point(card.right() + px(1.), card.center().y);
    drag(line, point(px(100.), px(0.)), cx);
    assert_eq!(shown(&workspace, [project], cx), [true]);
    let area = area(&workspace, cx);
    let stretched = cx.debug_bounds("card-Project").expect("still open");
    assert_eq!(stretched.right(), line.x + px(104.));

    cx.simulate_click(area.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(shown(&workspace, [project], cx), [false]);
}

#[gpui::test]
async fn test_a_docked_window_stays_below_an_undocked_one(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let project = add::<PROJECT>(&workspace, DockPosition::Left, cx).entity_id();
    let structure = add::<STRUCTURE>(&workspace, DockPosition::Left, cx).entity_id();
    let terminal = add::<TERMINAL>(&workspace, DockPosition::Bottom, cx).entity_id();
    set_mode("Structure", ToolWindowMode::Undock, cx);
    focus::<PROJECT>(&workspace, cx);
    focus::<STRUCTURE>(&workspace, cx);
    assert_eq!(shown(&workspace, [project, structure], cx), [true, true]);

    focus_editor(&workspace, cx);
    assert_eq!(shown(&workspace, [project, structure], cx), [true, false]);

    // Another tool window takes the focus from it too, also at another side.
    focus::<STRUCTURE>(&workspace, cx);
    focus::<TERMINAL>(&workspace, cx);
    assert_eq!(
        shown(&workspace, [project, structure, terminal], cx),
        [true, false, true]
    );

    focus::<STRUCTURE>(&workspace, cx);
    let area = area(&workspace, cx);
    let card = card("card-Structure", cx);
    assert_eq!(
        card.bottom(),
        area.bottom() - px(300.),
        "it ends above the bottom window"
    );
}

#[gpui::test]
async fn test_a_floating_window_stays_and_moves_by_its_header(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let panel = add::<PROJECT>(&workspace, DockPosition::Left, cx);
    let project = panel.entity_id();
    set_mode("Project", ToolWindowMode::Float, cx);
    focus::<PROJECT>(&workspace, cx);
    focus_editor(&workspace, cx);
    assert_eq!(shown(&workspace, [project], cx), [true]);

    let before = card("card-Project", cx);
    assert_inside(before, area(&workspace, cx));

    let button = cx
        .debug_bounds("Project-button")
        .expect("the button of the header");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(panel.read_with(cx, |panel, _| panel.clicks), 1);
    assert_eq!(card("card-Project", cx), before);

    let header = point(before.center().x, before.top() + px(10.));
    drag(header, point(px(60.), px(40.)), cx);
    let moved = card("card-Project", cx);
    let place = moved.origin - before.origin;
    assert!((place.x - px(60.)).abs() < px(0.5) && (place.y - px(40.)).abs() < px(0.5));
    assert_eq!(moved.size, before.size);

    // As the next start does.
    cx.update(|_, cx| {
        cx.set_global(ToolWindowLayout::default());
        ToolWindowLayout::load(cx);
    });
    cx.run_until_parked();
    assert_eq!(card("card-Project", cx), moved);

    // Not past the edge.
    let header = point(moved.center().x, moved.top() + px(10.));
    drag(header, point(px(5000.), px(-5000.)), cx);
    let at_the_edge = card("card-Project", cx);
    let area = area(&workspace, cx);
    assert_inside(at_the_edge, area);
    assert!((at_the_edge.right() - area.right()).abs() < px(0.5));
    assert!((at_the_edge.top() - area.top()).abs() < px(0.5));
}

#[gpui::test]
async fn test_a_floating_window_is_resized_at_its_corner(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    add::<PROJECT>(&workspace, DockPosition::Left, cx);
    set_mode("Project", ToolWindowMode::Float, cx);
    focus::<PROJECT>(&workspace, cx);
    let before = card("card-Project", cx);

    // The part of the corner that hangs over.
    let corner = before.bottom_right() + point(px(3.), px(3.));
    drag(corner, point(px(50.), px(30.)), cx);
    let larger = card("card-Project", cx);
    assert_eq!(larger.origin, before.origin);
    assert!((larger.size.width - before.size.width - px(50.)).abs() < px(0.5));
    assert!((larger.size.height - before.size.height - px(30.)).abs() < px(0.5));

    let corner = larger.bottom_right() + point(px(3.), px(3.));
    drag(corner, point(px(-5000.), px(-5000.)), cx);
    let smallest = card("card-Project", cx);
    assert!((smallest.size.width - px(240.)).abs() < px(0.5));
    assert!((smallest.size.height - px(120.)).abs() < px(0.5));
}

#[gpui::test]
async fn test_a_floating_window_stays_inside_when_the_main_window_shrinks(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    add::<PROJECT>(&workspace, DockPosition::Left, cx);
    cx.update(|_, cx| {
        ToolWindowLayout::set("Project", cx, |preferences| {
            preferences.mode = ToolWindowMode::Float;
            preferences.floating_place = Some(FloatingPlace {
                x: 0.7,
                y: 0.6,
                width: 0.3,
                height: 0.4,
            });
        })
    });
    cx.run_until_parked();
    focus::<PROJECT>(&workspace, cx);
    let before = card("card-Project", cx);

    for (width, height) in [(700., 500.), (400., 300.), (200., 160.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        assert_inside(card("card-Project", cx), area(&workspace, cx));
    }

    cx.simulate_resize(size(px(1200.), px(900.)));
    cx.run_until_parked();
    assert_eq!(card("card-Project", cx), before);
}

#[gpui::test]
async fn test_maximize_gives_both_halves_the_whole_width_and_back(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    add::<PROJECT>(&workspace, DockPosition::Left, cx);
    add::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    cx.update(|_, cx| {
        ToolWindowLayout::set("Structure", cx, |preferences| {
            preferences.is_in_lower_half = true
        })
    });
    focus::<PROJECT>(&workspace, cx);
    focus::<STRUCTURE>(&workspace, cx);
    let area = area(&workspace, cx);
    let largest = area.size.width - RESIZE_HANDLE_SIZE;

    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();
    assert_eq!(width_of_left_side(&workspace, cx), largest);

    // The other half ends it as well.
    focus::<PROJECT>(&workspace, cx);
    assert_eq!(width_of_left_side(&workspace, cx), largest);
    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();
    assert_eq!(width_of_left_side(&workspace, cx), px(300.));
    focus::<STRUCTURE>(&workspace, cx);
    assert_eq!(width_of_left_side(&workspace, cx), px(300.));

    // A size that the user chose is the one that comes back.
    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.resize_dock(DockPosition::Left, px(420.), window, cx)
    });
    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();
    assert_eq!(width_of_left_side(&workspace, cx), largest);
    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();
    assert_eq!(width_of_left_side(&workspace, cx), px(420.));
}

#[gpui::test]
async fn test_maximize_fills_the_window_with_one_over_the_editor(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    add::<PROJECT>(&workspace, DockPosition::Left, cx);
    for mode in [ToolWindowMode::Undock, ToolWindowMode::Float] {
        set_mode("Project", mode, cx);
        focus::<PROJECT>(&workspace, cx);
        let before = card("card-Project", cx);

        cx.dispatch_action(MaximizeToolWindow);
        cx.run_until_parked();
        assert_eq!(card("card-Project", cx), area(&workspace, cx), "{mode:?}");

        cx.dispatch_action(MaximizeToolWindow);
        cx.run_until_parked();
        assert_eq!(card("card-Project", cx), before, "{mode:?}");
    }
}

#[gpui::test]
async fn test_a_maximized_window_does_not_take_its_size_to_another_side(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let project = add::<PROJECT>(&workspace, DockPosition::Left, cx).entity_id();
    focus::<PROJECT>(&workspace, cx);
    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.move_tool_window(project, DockPosition::Right, false, window, cx)
    });
    cx.run_until_parked();

    let width = workspace.update_in(cx, |workspace, window, cx| {
        workspace
            .right_dock()
            .read(cx)
            .stored_active_panel_size(window, cx)
    });
    assert_eq!(width, Some(px(300.)));
}

/// Project in the upper half of the left side, Structure in the lower one and Terminal floating.
async fn split_side_with_a_floating_window(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, [EntityId; 3], &mut VisualTestContext) {
    let (workspace, cx) = init(cx).await;
    let project = add::<PROJECT>(&workspace, DockPosition::Left, cx).entity_id();
    let structure = add::<STRUCTURE>(&workspace, DockPosition::Left, cx).entity_id();
    let terminal = add::<TERMINAL>(&workspace, DockPosition::Left, cx).entity_id();
    cx.update(|_, cx| {
        ToolWindowLayout::set("Structure", cx, |preferences| {
            preferences.is_in_lower_half = true
        });
        ToolWindowLayout::set("Terminal", cx, |preferences| {
            preferences.mode = ToolWindowMode::Float
        });
    });
    cx.run_until_parked();
    focus::<PROJECT>(&workspace, cx);
    focus::<STRUCTURE>(&workspace, cx);
    focus::<TERMINAL>(&workspace, cx);
    let panels = [project, structure, terminal];
    assert_eq!(shown(&workspace, panels, cx), [true; 3]);
    (workspace, panels, cx)
}

#[gpui::test]
async fn test_hiding_the_floating_window_keeps_the_split_side(cx: &mut TestAppContext) {
    let (workspace, panels, cx) = split_side_with_a_floating_window(cx).await;
    let upper = cx.debug_bounds("Project").expect("Project");
    let lower = cx.debug_bounds("Structure").expect("Structure");
    assert!(upper.bottom() <= lower.top());

    cx.dispatch_action(CloseActiveDock);
    cx.run_until_parked();
    assert_eq!(shown(&workspace, panels, cx), [true, true, false]);

    // And the other way round.
    focus::<TERMINAL>(&workspace, cx);
    focus::<PROJECT>(&workspace, cx);
    cx.dispatch_action(CloseActiveDock);
    cx.run_until_parked();
    assert_eq!(shown(&workspace, panels, cx), [false, true, true]);
}

#[gpui::test]
async fn test_hide_all_tool_windows_hides_and_brings_back_every_mode(cx: &mut TestAppContext) {
    let (workspace, panels, cx) = split_side_with_a_floating_window(cx).await;

    cx.dispatch_action(ToggleAllDocks);
    cx.run_until_parked();
    assert_eq!(shown(&workspace, panels, cx), [false; 3]);
    assert!(cx.debug_bounds("card-Terminal").is_none());

    cx.dispatch_action(ToggleAllDocks);
    cx.run_until_parked();
    assert_eq!(shown(&workspace, panels, cx), [true; 3]);
    assert!(cx.debug_bounds("card-Terminal").is_some());
}

#[gpui::test]
async fn test_all_windows_of_a_side_come_back_after_a_restart(cx: &mut TestAppContext) {
    let (workspace, panels, cx) = split_side_with_a_floating_window(cx).await;
    let restart = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .left_dock()
                .clone()
                .update(cx, |dock, cx| dock.feather_restore_split_again(window, cx));
        });
        cx.run_until_parked();
    };

    restart(cx);
    assert_eq!(shown(&workspace, panels, cx), [true; 3]);

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.hide_tool_window(panels[2], window, cx)
    });
    cx.run_until_parked();
    restart(cx);
    assert_eq!(shown(&workspace, panels, cx), [true, true, false]);
}

#[gpui::test]
async fn test_a_window_stays_on_the_screen_when_its_mode_changes(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let project_panel = add::<PROJECT>(&workspace, DockPosition::Left, cx);
    let project = project_panel.entity_id();
    let structure = add::<STRUCTURE>(&workspace, DockPosition::Left, cx).entity_id();
    focus::<PROJECT>(&workspace, cx);

    for mode in [
        ToolWindowMode::Float,
        ToolWindowMode::Undock,
        ToolWindowMode::DockUnpinned,
        ToolWindowMode::Undock,
        ToolWindowMode::DockPinned,
    ] {
        set_mode("Project", mode, cx);
        assert_eq!(shown(&workspace, [project], cx), [true], "{mode:?}");
        let is_docked = workspace.read_with(cx, |workspace, cx| {
            workspace.left_dock().read(cx).visible_panel().is_some()
        });
        assert_eq!(is_docked, mode.is_docked());
        assert_eq!(cx.debug_bounds("card-Project").is_some(), !mode.is_docked());
    }

    // Two docked windows cannot share one half.
    set_mode("Structure", ToolWindowMode::Float, cx);
    focus::<STRUCTURE>(&workspace, cx);
    assert_eq!(shown(&workspace, [project, structure], cx), [true, true]);
    set_mode("Structure", ToolWindowMode::DockPinned, cx);
    assert_eq!(shown(&workspace, [project, structure], cx), [false, true]);
    assert!(!project_panel.read_with(cx, |panel, _| panel.is_active));
}

#[gpui::test]
async fn test_a_mode_from_the_menu_keeps_the_window_open(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let panel = add::<PROJECT>(&workspace, DockPosition::Left, cx);
    let project = panel.entity_id();
    focus::<PROJECT>(&workspace, cx);
    focus_editor(&workspace, cx);

    // View Mode is the first entry. The second round has the menu over an undocked window.
    for (steps, mode) in [
        (2, ToolWindowMode::Undock),
        (3, ToolWindowMode::Float),
        (2, ToolWindowMode::Undock),
    ] {
        let options = cx
            .debug_bounds("ICON-Ellipsis")
            .expect("the button Options");
        cx.simulate_click(options.center(), Modifiers::none());
        draw_frames(cx);
        assert_eq!(shown(&workspace, [project], cx), [true], "{mode:?}");
        cx.dispatch_action(menu::SelectFirst);
        cx.dispatch_action(menu::SelectChild);
        draw_frames(cx);
        for _ in 0..steps {
            cx.dispatch_action(menu::SelectNext);
        }
        cx.dispatch_action(menu::Confirm);
        draw_frames(cx);

        cx.update(|_, cx| {
            assert_eq!(ToolWindowLayout::preferences("Project", cx).mode, mode);
        });
        assert_eq!(shown(&workspace, [project], cx), [true], "{mode:?}");
        workspace.update_in(cx, |_, window, cx| {
            let focus_handle = panel.read(cx).focus_handle(cx);
            assert!(focus_handle.contains_focused(window, cx), "{mode:?}");
        });
    }
}

#[gpui::test]
async fn test_the_size_before_maximize_is_the_saved_one(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    add::<PROJECT>(&workspace, DockPosition::Left, cx);
    focus::<PROJECT>(&workspace, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.resize_dock(DockPosition::Left, px(420.), window, cx)
    });
    cx.run_until_parked();

    cx.dispatch_action(MaximizeToolWindow);
    cx.run_until_parked();

    assert!(width_of_left_side(&workspace, cx) > px(1000.));
    let saved = workspace.read_with(cx, |workspace, cx| {
        workspace.persisted_panel_size_state("Project", cx)
    });
    assert_eq!(saved.and_then(|state| state.size), Some(px(420.)));
}

#[gpui::test]
async fn test_a_floating_window_moves_to_another_side_alone(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    let project = add::<PROJECT>(&workspace, DockPosition::Left, cx).entity_id();
    let structure = add::<STRUCTURE>(&workspace, DockPosition::Right, cx).entity_id();
    set_mode("Project", ToolWindowMode::Float, cx);
    focus::<STRUCTURE>(&workspace, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.hide_tool_window(structure, window, cx)
    });
    focus::<PROJECT>(&workspace, cx);

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.move_tool_window(project, DockPosition::Right, false, window, cx)
    });
    cx.run_until_parked();

    assert_eq!(shown(&workspace, [project, structure], cx), [true, false]);
    assert!(cx.debug_bounds("card-Project").is_some());
}

#[gpui::test]
async fn test_a_card_covers_the_line_of_a_side_but_not_a_dialog(cx: &mut TestAppContext) {
    let (workspace, cx) = init(cx).await;
    add::<PROJECT>(&workspace, DockPosition::Left, cx);
    let structure = add::<STRUCTURE>(&workspace, DockPosition::Left, cx);
    cx.update(|_, cx| {
        ToolWindowLayout::set("Structure", cx, |preferences| {
            preferences.mode = ToolWindowMode::Float;
            preferences.floating_place = Some(FloatingPlace {
                x: 0.05,
                y: 0.2,
                width: 0.6,
                height: 0.6,
            });
        })
    });
    cx.run_until_parked();
    focus::<PROJECT>(&workspace, cx);
    focus::<STRUCTURE>(&workspace, cx);

    let line = area(&workspace, cx).left() + px(300.);
    let middle = card("card-Structure", cx).center();
    drag(point(line, middle.y), point(px(100.), px(0.)), cx);
    assert_eq!(width_of_left_side(&workspace, cx), px(300.));

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| Dialog {
            focus_handle: cx.focus_handle(),
        });
    });
    cx.run_until_parked();
    let button = cx
        .debug_bounds("Structure-button")
        .expect("the card stays below the dialog");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(structure.read_with(cx, |panel, _| panel.clicks), 0);
}

#[test]
fn test_an_undocked_window_never_leaves_the_main_window() {
    let area = size(px(500.), px(400.));
    let whole = Bounds::new(Point::default(), area);
    for position in [
        DockPosition::Left,
        DockPosition::Right,
        DockPosition::Bottom,
    ] {
        for (length, docked_below) in [(200., 0.), (200., 150.), (9000., 390.)] {
            assert_inside(
                undocked_bounds(position, px(length), area, px(docked_below)),
                whole,
            );
        }
    }
}

#[test]
fn test_dragged_edges_keep_a_card_inside_and_usable() {
    let area = size(px(800.), px(600.));
    let whole = Bounds::new(Point::default(), area);
    let card = Bounds::new(point(px(100.), px(100.)), size(px(400.), px(300.)));
    let far = px(3000.);
    for edges in [
        CardEdges::ALL,
        CardEdges {
            left: true,
            top: true,
            ..Default::default()
        },
        CardEdges {
            right: true,
            bottom: true,
            ..Default::default()
        },
    ] {
        for distance in [point(far, far), point(-far, -far), point(far, -far)] {
            let dragged = edges.drag(card, distance, area);
            assert_inside(dragged, whole);
            assert!(dragged.size.width >= px(240.) && dragged.size.height >= px(120.));
        }
    }
    let wider = CardEdges {
        left: true,
        ..Default::default()
    }
    .drag(card, point(px(-20.), px(50.)), area);
    assert_eq!(
        wider,
        Bounds::new(point(px(80.), px(100.)), size(px(420.), px(300.)))
    );
}
