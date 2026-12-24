use std::{path::Path, sync::Arc};

use editor::Editor;
use gpui::{Entity, TestAppContext, VisualTestContext};
use language::Point;
use project::{
    Project,
    debugger::breakpoint_store::{
        Breakpoint, BreakpointEditAction, BreakpointState, BreakpointWithPosition, SourceBreakpoint,
    },
};
use serde_json::json;
use util::{path, rel_path::RelPath};
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::{BreakpointId, BreakpointSupport, BreakpointsDialog, function_breakpoints};

#[test]
fn without_a_session_everything_can_be_set() {
    let nothing_known = BreakpointSupport::of(None);
    assert!(nothing_known.condition && nothing_known.log_message);
    assert!(nothing_known.hit_condition && nothing_known.function_breakpoints);

    let poor_adapter = BreakpointSupport::of(Some(&dap::Capabilities::default()));
    assert_eq!(poor_adapter, BreakpointSupport::default());
}

struct Fixture {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
}

async fn open(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        editor::init(cx);
        app_state
    });
    let fs = app_state.fs.as_fake();
    fs.insert_tree(
        path!("/project"),
        json!({ "main.rs": "fn main() {\n    let first = 1;\n    let second = 2;\n}\n" }),
    )
    .await;
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    (Fixture { workspace, project }, cx)
}

impl Fixture {
    async fn set_breakpoint(&self, row: u32, cx: &mut VisualTestContext) {
        let worktree_id = self.project.read_with(cx, |project, cx| {
            project
                .visible_worktrees(cx)
                .next()
                .expect("the project has a folder")
                .read(cx)
                .id()
        });
        let buffer = self
            .project
            .update(cx, |project, cx| {
                let path = RelPath::from_unix_str("main.rs").expect("a relative path");
                project.open_buffer((worktree_id, path), cx)
            })
            .await
            .expect("the file opens");
        self.project.update(cx, |project, cx| {
            let position = buffer.read(cx).snapshot().anchor_before(Point::new(row, 0));
            project.breakpoint_store().update(cx, |store, cx| {
                store.toggle_breakpoint(
                    buffer.clone(),
                    BreakpointWithPosition {
                        position,
                        bp: Breakpoint::new_standard(),
                    },
                    BreakpointEditAction::Toggle,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    fn breakpoints(&self, cx: &mut VisualTestContext) -> Vec<SourceBreakpoint> {
        self.project.read_with(cx, |project, cx| {
            project
                .breakpoint_store()
                .read(cx)
                .all_source_breakpoints(cx)
                .into_values()
                .flatten()
                .collect()
        })
    }

    fn open_dialog(&self, cx: &mut VisualTestContext) -> Entity<BreakpointsDialog> {
        self.workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let weak_workspace = workspace.weak_handle();
            let key = function_breakpoints::key(workspace, cx);
            workspace.toggle_modal(window, cx, |window, cx| {
                BreakpointsDialog::new(project, weak_workspace, key, None, None, window, cx)
            });
        });
        cx.run_until_parked();
        self.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<BreakpointsDialog>(cx)
                .expect("the dialog is open")
        })
    }
}

fn type_into(field: &Entity<Editor>, text: &str, cx: &mut VisualTestContext) {
    field.update_in(cx, |editor, window, cx| {
        editor.set_text(text.to_string(), window, cx)
    });
}

fn file() -> Arc<Path> {
    Path::new(path!("/project/main.rs")).into()
}

#[gpui::test]
async fn the_dialog_keeps_what_was_typed_when_it_closes(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.set_breakpoint(1, cx).await;
    fixture.set_breakpoint(2, cx).await;
    let dialog = fixture.open_dialog(cx);
    let rows = dialog.read_with(cx, |dialog, cx| dialog.visible_rows(cx));
    assert_eq!(
        rows,
        [
            "Line Breakpoints [x] main.rs:2",
            "Line Breakpoints [x] main.rs:3",
        ]
    );

    dialog.update_in(cx, |dialog, window, cx| {
        let second = BreakpointId::Line {
            path: file(),
            row: 2,
        };
        dialog.select(Some(second), window, cx);
    });
    let field = dialog.read_with(cx, |dialog, _| dialog.condition_field().clone());
    type_into(&field, "second > 1", cx);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();

    let breakpoints = fixture.breakpoints(cx);
    assert_eq!(breakpoints.len(), 2);
    assert_eq!(breakpoints[0].condition, None);
    assert_eq!(breakpoints[1].condition.as_deref(), Some("second > 1"));
}

#[gpui::test]
async fn removing_a_breakpoint_with_a_condition_asks_first(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.set_breakpoint(1, cx).await;
    let dialog = fixture.open_dialog(cx);
    let field = dialog.read_with(cx, |dialog, _| dialog.log_message_field().clone());
    type_into(&field, "first is {first}", cx);

    dialog.update_in(cx, |dialog, window, cx| dialog.remove_selected(window, cx));
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    let breakpoints = fixture.breakpoints(cx);
    assert_eq!(breakpoints.len(), 1);
    assert_eq!(breakpoints[0].message.as_deref(), Some("first is {first}"));

    dialog.update_in(cx, |dialog, window, cx| dialog.remove_selected(window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(fixture.breakpoints(cx).is_empty());
}

#[gpui::test]
async fn a_breakpoint_that_is_turned_off_keeps_its_properties(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.set_breakpoint(1, cx).await;
    let dialog = fixture.open_dialog(cx);
    let field = dialog.read_with(cx, |dialog, _| dialog.condition_field().clone());
    type_into(&field, "first == 1", cx);
    dialog.update(cx, |dialog, cx| {
        let id = BreakpointId::Line {
            path: file(),
            row: 1,
        };
        dialog.set_enabled(&id, false, cx);
    });
    cx.run_until_parked();

    let breakpoints = fixture.breakpoints(cx);
    assert_eq!(breakpoints[0].state, BreakpointState::Disabled);
    assert_eq!(breakpoints[0].condition.as_deref(), Some("first == 1"));
}

#[gpui::test]
async fn a_function_breakpoint_is_added_once(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let dialog = fixture.open_dialog(cx);
    let field = dialog.read_with(cx, |dialog, _| dialog.function_name_field().clone());
    for _ in 0..2 {
        type_into(&field, "main", cx);
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.add_function_breakpoint(window, cx)
        });
        cx.run_until_parked();
    }
    let rows = dialog.read_with(cx, |dialog, cx| dialog.visible_rows(cx));
    assert_eq!(rows, ["Function Breakpoints [x] main"]);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.selected().cloned()),
        Some(BreakpointId::Function("main".into()))
    );
}
