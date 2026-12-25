use fs::FakeFs;
use gpui::TestAppContext;
use project::Project;
use settings::SettingsStore;

use super::*;
use crate::{ItemHandle, MultiWorkspace, StatusItemView};

struct FirstWidget;
struct SecondWidget;

macro_rules! widget {
    ($name:ident, $selector:literal) => {
        impl Render for $name {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().debug_selector(|| $selector.into()).child($selector)
            }
        }

        impl StatusItemView for $name {
            fn set_active_pane_item(
                &mut self,
                _: Option<&dyn ItemHandle>,
                _: &mut Window,
                _: &mut Context<Self>,
            ) {
            }

            fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
                None
            }
        }
    };
}

widget!(FirstWidget, "first-widget");
widget!(SecondWidget, "second-widget");

#[gpui::test]
async fn test_widgets_are_moved_and_hidden(cx: &mut TestAppContext) {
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
    let status_bar = workspace.read_with(cx, |workspace, _| workspace.status_bar().clone());
    status_bar.update_in(cx, |status_bar, window, cx| {
        let first = cx.new(|_| FirstWidget);
        let second = cx.new(|_| SecondWidget);
        status_bar.add_left_item(first, window, cx);
        status_bar.add_left_item(second, window, cx);
    });
    cx.run_until_parked();
    let first = std::any::type_name::<FirstWidget>();
    let second = std::any::type_name::<SecondWidget>();

    status_bar.update(cx, |status_bar, cx| {
        let dragged = DraggedWidget {
            name: second,
            is_right: false,
        };
        status_bar.move_widget(&dragged, first, false, cx);
    });
    cx.run_until_parked();
    let first_bounds = cx.debug_bounds("first-widget").expect("first widget");
    let second_bounds = cx.debug_bounds("second-widget").expect("second widget");
    assert!(second_bounds.origin.x < first_bounds.origin.x);

    cx.update(|_, cx| StatusWidgets::set_hidden(first, true, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("first-widget").is_none());
    assert!(cx.debug_bounds("second-widget").is_some());
    // A hidden widget stays in the list, so that it can be shown again.
    // The buttons of the docks are in the tool window stripes, and empty here.
    status_bar.read_with(cx, |status_bar, cx| {
        let names = status_bar.widget_names(cx);
        assert!(names.contains(&first));
        assert!(!names.contains(&std::any::type_name::<PanelButtons>()));
    });

    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings.workspace.tool_window_stripes = Some(false);
        });
    });
    status_bar.read_with(cx, |status_bar, cx| {
        let labels = status_bar
            .widget_names(cx)
            .into_iter()
            .map(widget_label)
            .filter(|label| *label == "Tool Windows")
            .count();
        assert_eq!(labels, 1);
    });
}

#[test]
fn test_widgets_have_readable_names() {
    assert_eq!(
        widget_label("line_ending_selector::LineEndingIndicator"),
        "Line Separator"
    );
    assert_eq!(widget_label("some_crate::NewWidget"), "NewWidget");
}

struct LongMessage;

impl Render for LongMessage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "long-message".into())
            .min_w_0()
            .overflow_x_hidden()
            .whitespace_nowrap()
            .child("a long message of a language server ".repeat(100))
    }
}

impl StatusItemView for LongMessage {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }

    fn gives_way(&self) -> bool {
        true
    }
}

#[gpui::test]
async fn test_a_long_message_is_cut_and_the_other_widgets_stay(cx: &mut TestAppContext) {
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
    let status_bar = workspace.read_with(cx, |workspace, _| workspace.status_bar().clone());
    status_bar.update_in(cx, |status_bar, window, cx| {
        // The first one added stands at the right end.
        let widget = cx.new(|_| FirstWidget);
        let message = cx.new(|_| LongMessage);
        status_bar.add_right_item(widget, window, cx);
        status_bar.add_right_item(message, window, cx);
    });
    cx.run_until_parked();

    let window_width = cx.update(|window, _| window.viewport_size().width);
    let widget = cx.debug_bounds("first-widget").expect("the widget");
    let message = cx.debug_bounds("long-message").expect("the message");
    assert!(
        widget.right() <= window_width,
        "{widget:?} in {window_width:?}"
    );
    assert!(widget.size.width > px(0.));
    assert!(message.right() <= widget.left(), "{message:?} {widget:?}");
    assert!(message.size.width < window_width);
}
