//! Feather: the Debug window with its two tabs, and what the debugger adds to the breakpoints.

#![expect(clippy::result_large_err)]

use std::sync::{Arc, Mutex};

use crate::{
    DebugPanel, Start, StepOver,
    new_process_modal::NewProcessModal,
    persistence::DebuggerPaneItem,
    session::running::{RunningState, feather_view::DebugTab},
    tests::{active_debug_session_panel, init_test, init_test_workspace, start_debug_session},
};
use dap::{
    Scope, StackFrame, Variable,
    client::DebugAdapterClient,
    requests::{
        Evaluate, Initialize, Next, Scopes, SetBreakpoints, StackTrace, Threads, Variables,
    },
};
use gpui::{BackgroundExecutor, Entity, Focusable as _, TestAppContext, VisualTestContext};
use language::Point;
use project::{
    FakeFs, Project,
    debugger::breakpoint_store::{
        Breakpoint, BreakpointEditAction, BreakpointState, BreakpointWithPosition,
        FunctionBreakpointEntry,
    },
};
use serde_json::json;
use util::{path, rel_path::RelPath};

fn stopped(
    reason: dap::StoppedEventReason,
    hit_breakpoint_ids: Option<Vec<i64>>,
) -> dap::messages::Events {
    dap::messages::Events::Stopped(dap::StoppedEvent {
        reason,
        description: None,
        thread_id: Some(1),
        preserve_focus_hint: None,
        text: None,
        all_threads_stopped: None,
        hit_breakpoint_ids,
    })
}

/// One thread with one frame whose only variable is `count`.
fn answer_requests(client: &Arc<DebugAdapterClient>, count: Arc<Mutex<String>>) {
    client.on_request::<Threads, _>(|_, _| {
        Ok(dap::ThreadsResponse {
            threads: vec![dap::Thread {
                id: 1,
                name: "main".into(),
            }],
        })
    });
    client.on_request::<StackTrace, _>(|_, _| {
        Ok(dap::StackTraceResponse {
            stack_frames: vec![StackFrame {
                id: 1,
                name: "main".into(),
                source: Some(dap::Source {
                    name: Some("main.js".into()),
                    path: Some(path!("/project/main.js").into()),
                    source_reference: None,
                    presentation_hint: None,
                    origin: None,
                    sources: None,
                    adapter_data: None,
                    checksums: None,
                }),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                can_restart: None,
                instruction_pointer_reference: None,
                module_id: None,
                presentation_hint: None,
            }],
            total_frames: None,
        })
    });
    client.on_request::<Scopes, _>(|_, _| {
        Ok(dap::ScopesResponse {
            scopes: vec![Scope {
                name: "Locals".into(),
                presentation_hint: None,
                variables_reference: 2,
                named_variables: None,
                indexed_variables: None,
                expensive: false,
                source: None,
                line: None,
                column: None,
                end_line: None,
                end_column: None,
            }],
        })
    });
    client.on_request::<Variables, _>(move |_, _| {
        let value = count.lock().map(|count| count.clone()).unwrap_or_default();
        Ok(dap::VariablesResponse {
            variables: vec![Variable {
                name: "count".into(),
                value,
                type_: None,
                presentation_hint: None,
                evaluate_name: None,
                variables_reference: 0,
                named_variables: None,
                indexed_variables: None,
                memory_reference: None,
                declaration_location_reference: None,
                value_location_reference: None,
            }],
        })
    });
    client.on_request::<Evaluate, _>(|_, arguments| {
        Ok(dap::EvaluateResponse {
            result: format!("value of {}", arguments.expression),
            type_: None,
            presentation_hint: None,
            variables_reference: 0,
            named_variables: None,
            indexed_variables: None,
            memory_reference: None,
            value_location_reference: None,
        })
    });
}

async fn project(executor: BackgroundExecutor, cx: &mut TestAppContext) -> Entity<Project> {
    init_test(cx);
    let fs = FakeFs::new(executor);
    fs.insert_tree(
        path!("/project"),
        json!({ "main.js": "let count = 1;\ncount += 1;\n" }),
    )
    .await;
    Project::test(fs, [path!("/project").as_ref()], cx).await
}

async fn set_breakpoint(
    project: &Entity<Project>,
    state: BreakpointState,
    cx: &mut TestAppContext,
) {
    let worktree_id = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .next()
            .expect("the project has a folder")
            .read(cx)
            .id()
    });
    let buffer = project
        .update(cx, |project, cx| {
            let path = RelPath::from_unix_str("main.js").expect("a relative path");
            project.open_buffer((worktree_id, path), cx)
        })
        .await
        .expect("the file opens");
    project.update(cx, |project, cx| {
        let position = buffer.read(cx).snapshot().anchor_before(Point::new(0, 0));
        project.breakpoint_store().update(cx, |store, cx| {
            store.toggle_breakpoint(
                buffer.clone(),
                BreakpointWithPosition {
                    position,
                    bp: Breakpoint {
                        state,
                        ..Breakpoint::new_standard()
                    },
                },
                BreakpointEditAction::Toggle,
                cx,
            );
        });
    });
}

fn breakpoint_count(project: &Entity<Project>, cx: &mut VisualTestContext) -> usize {
    project.read_with(cx, |project, cx| {
        project
            .breakpoint_store()
            .read(cx)
            .all_source_breakpoints(cx)
            .values()
            .map(Vec::len)
            .sum()
    })
}

#[gpui::test]
async fn a_stop_shows_frames_and_variables_and_marks_what_a_step_changed(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    let workspace = init_test_workspace(&project, cx).await;
    workspace
        .update(cx, |workspace, window, cx| {
            workspace.focus_panel::<DebugPanel>(window, cx);
        })
        .expect("the window is there");
    let cx = &mut VisualTestContext::from_window(*workspace, cx);
    let count = Arc::new(Mutex::new("1".to_string()));
    let session = start_debug_session(&workspace, cx, |_| {}).expect("the session starts");
    let client = session.update(cx, |session, _| {
        session.adapter_client().expect("the adapter runs")
    });
    answer_requests(&client, count.clone());

    let running: Entity<RunningState> = active_debug_session_panel(workspace, cx)
        .update(cx, |item, _| item.running_state().clone());
    assert_eq!(
        running.read_with(cx, |running, _| running.feather_tab()),
        DebugTab::Console
    );

    client
        .fake_event(stopped(dap::StoppedEventReason::Pause, None))
        .await;
    cx.run_until_parked();
    let variables = running.read_with(cx, |running, _| running.variable_list().clone());
    running.read_with(cx, |running, _| {
        assert_eq!(running.feather_tab(), DebugTab::ThreadsAndVariables);
    });
    variables.read_with(cx, |variables, _| {
        variables.assert_visual_entries(vec!["v Locals", "    > count"]);
        assert!(variables.changed_names().is_empty());
    });

    if let Ok(mut count) = count.lock() {
        *count = "2".into();
    }
    client
        .fake_event(stopped(dap::StoppedEventReason::Step, None))
        .await;
    cx.run_until_parked();
    variables.read_with(cx, |variables, _| {
        assert_eq!(variables.changed_names(), ["count"]);
    });

    // The field above the variables evaluates with Enter.
    running.update_in(cx, |running, window, cx| {
        let field = running.expression_field().clone();
        field.update(cx, |field, cx| field.set_text("count * 2", window, cx));
        field.focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    let result = running.read_with(cx, |running, _| running.expression_result().clone());
    result.read_with(cx, |result, _| {
        assert_eq!(result.visible_rows(), ["count * 2 = value of count * 2"]);
    });

    // The views of the panes are reached through the tabs.
    running.update_in(cx, |running, window, cx| {
        running.activate_item(DebuggerPaneItem::Console, window, cx);
        assert_eq!(running.feather_tab(), DebugTab::Console);
    });
}

#[gpui::test]
async fn threads_asked_for_while_the_adapter_boots_are_asked_for_again(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    let workspace = init_test_workspace(&project, cx).await;
    // As the Debug window does when it draws a session that is still starting.
    cx.update(|cx| {
        cx.observe_new::<project::debugger::session::Session>(|session, _, cx| {
            session.threads(cx);
        })
        .detach();
    });

    let session = start_debug_session(&workspace, cx, |client| {
        answer_requests(client, Arc::default());
    })
    .expect("the session starts");
    cx.run_until_parked();
    session.update(cx, |session, cx| {
        session.threads(cx);
    });
    cx.run_until_parked();

    let threads = session.update(cx, |session, cx| session.threads(cx));
    assert_eq!(threads.len(), 1);
}

#[gpui::test]
async fn a_temporary_breakpoint_goes_once_hit(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    set_breakpoint(&project, BreakpointState::Temporary, cx).await;
    let workspace = init_test_workspace(&project, cx).await;
    let cx = &mut VisualTestContext::from_window(*workspace, cx);
    let session = start_debug_session(&workspace, cx, |client| {
        client.on_request::<SetBreakpoints, _>(|_, arguments| {
            Ok(dap::SetBreakpointsResponse {
                breakpoints: arguments
                    .breakpoints
                    .unwrap_or_default()
                    .into_iter()
                    .map(|breakpoint| dap::Breakpoint {
                        id: Some(7),
                        verified: true,
                        message: None,
                        source: None,
                        line: Some(breakpoint.line),
                        column: None,
                        end_line: None,
                        end_column: None,
                        instruction_reference: None,
                        offset: None,
                        reason: None,
                    })
                    .collect(),
            })
        });
    })
    .expect("the session starts");
    let client = session.update(cx, |session, _| {
        session.adapter_client().expect("the adapter runs")
    });
    answer_requests(&client, Arc::new(Mutex::new("1".into())));
    assert_eq!(breakpoint_count(&project, cx), 1);

    client
        .fake_event(stopped(dap::StoppedEventReason::Breakpoint, Some(vec![7])))
        .await;
    cx.run_until_parked();
    assert_eq!(breakpoint_count(&project, cx), 0);
}

#[gpui::test]
async fn muting_sends_no_breakpoints_and_shows_in_the_store(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    set_breakpoint(&project, BreakpointState::Enabled, cx).await;
    let workspace = init_test_workspace(&project, cx).await;
    let cx = &mut VisualTestContext::from_window(*workspace, cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let session = start_debug_session(&workspace, cx, {
        let sent = sent.clone();
        move |client| {
            let sent = sent.clone();
            client.on_request::<SetBreakpoints, _>(move |_, arguments| {
                if let Ok(mut sent) = sent.lock() {
                    sent.push(arguments.breakpoints.unwrap_or_default().len());
                }
                Ok(dap::SetBreakpointsResponse {
                    breakpoints: Vec::new(),
                })
            });
        }
    })
    .expect("the session starts");
    let client = session.update(cx, |session, _| {
        session.adapter_client().expect("the adapter runs")
    });
    answer_requests(&client, Arc::new(Mutex::new("1".into())));
    cx.run_until_parked();

    let running = active_debug_session_panel(workspace, cx)
        .update(cx, |item, _| item.running_state().clone());
    running.update(cx, |running, cx| running.toggle_ignore_breakpoints(cx));
    cx.run_until_parked();

    let is_muted = project.read_with(cx, |project, cx| {
        project.breakpoint_store().read(cx).is_muted()
    });
    assert!(is_muted);
    assert_eq!(
        sent.lock().ok().and_then(|sent| sent.last().copied()),
        Some(0)
    );
}

#[gpui::test]
async fn function_breakpoints_reach_an_adapter_that_has_them(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    project.update(cx, |project, cx| {
        project.breakpoint_store().update(cx, |store, cx| {
            store.set_function_breakpoints(
                vec![
                    FunctionBreakpointEntry {
                        name: "main".into(),
                        condition: None,
                        hit_condition: None,
                        enabled: true,
                    },
                    FunctionBreakpointEntry {
                        name: "unused".into(),
                        condition: None,
                        hit_condition: None,
                        enabled: false,
                    },
                ],
                cx,
            )
        })
    });
    let workspace = init_test_workspace(&project, cx).await;
    let cx = &mut VisualTestContext::from_window(*workspace, cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    start_debug_session(&workspace, cx, {
        let sent = sent.clone();
        move |client| {
            client.on_request::<Initialize, _>(|_, _| {
                Ok(dap::Capabilities {
                    supports_function_breakpoints: Some(true),
                    ..Default::default()
                })
            });
            let sent = sent.clone();
            client.on_request::<dap::requests::SetFunctionBreakpoints, _>(move |_, arguments| {
                if let Ok(mut sent) = sent.lock() {
                    sent.extend(
                        arguments
                            .breakpoints
                            .into_iter()
                            .map(|breakpoint| breakpoint.name),
                    );
                }
                Ok(dap::SetFunctionBreakpointsResponse {
                    breakpoints: Vec::new(),
                })
            });
        }
    })
    .expect("the session starts");
    cx.run_until_parked();

    assert_eq!(
        sent.lock().map(|sent| sent.clone()).unwrap_or_default(),
        ["main"]
    );
}

#[gpui::test]
async fn a_step_in_a_side_window_reaches_the_session_of_the_main_window(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    let main_window = init_test_workspace(&project, cx).await;
    let (side_window, side) = workspace::feather_side_windows::open_for_test(main_window, cx);
    side_window
        .update(cx, |_, window, _| window.activate_window())
        .expect("the side window is open");
    let has_context = |name: &str, cx: &TestAppContext| {
        side.read_with(cx, |side, cx| side.key_context(cx).contains(name))
    };
    assert!(!has_context("debugger_session", cx));

    let session = start_debug_session(&main_window, cx, |client| {
        answer_requests(client, Arc::default());
    })
    .expect("the session starts");
    let client = session.update(cx, |session, _| session.adapter_client().expect("a client"));
    let steps = Arc::new(Mutex::new(0));
    client.on_request::<Next, _>({
        let steps = steps.clone();
        move |_, _| {
            if let Ok(mut steps) = steps.lock() {
                *steps += 1;
            }
            Ok(())
        }
    });
    cx.run_until_parked();
    client
        .fake_event(stopped(dap::StoppedEventReason::Pause, None))
        .await;
    cx.run_until_parked();
    assert!(has_context("debugger_stopped", cx));

    side_window
        .update(cx, |_, window, _| window.activate_window())
        .expect("the side window is open");
    for window in cx.windows() {
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .expect("the window is open");
    }
    cx.dispatch_action(side_window.into(), StepOver);
    cx.run_until_parked();
    assert_eq!(steps.lock().map(|steps| *steps).ok(), Some(1));
    cx.update(|cx| {
        assert_eq!(cx.active_window(), Some(side_window.into()));
    });
}

#[gpui::test]
async fn start_in_a_side_window_is_about_its_file(
    executor: BackgroundExecutor,
    cx: &mut TestAppContext,
) {
    let project = project(executor, cx).await;
    let main_window = init_test_workspace(&project, cx).await;
    let (side_window, side) = workspace::feather_side_windows::open_for_test(main_window, cx);
    let opened = side_window
        .update(cx, |_, window, cx| {
            side.update(cx, |side, cx| {
                side.open_abs_path(
                    path!("/project/main.js").into(),
                    Default::default(),
                    window,
                    cx,
                )
            })
        })
        .expect("the side window is open");
    opened.await.expect("the file opens");
    cx.run_until_parked();

    cx.dispatch_action(side_window.into(), Start);
    cx.run_until_parked();
    let main = main_window
        .read_with(cx, |main_window, _| main_window.workspace().clone())
        .expect("the main window is open");
    side.read_with(cx, |side, cx| {
        assert!(side.active_modal::<NewProcessModal>(cx).is_some());
    });
    main.read_with(cx, |main, cx| {
        assert!(main.active_modal::<NewProcessModal>(cx).is_none());
    });
    let contexts = gpui::AnyWindowHandle::from(side_window)
        .update(cx, |_, window, cx| {
            side.update(cx, |side, cx| tasks_ui::task_contexts(side, window, cx))
        })
        .expect("the side window is open")
        .await;
    let file = contexts
        .active_context()
        .and_then(|context| context.task_variables.get(&task::VariableName::Filename))
        .map(str::to_string);
    assert_eq!(file.as_deref(), Some("main.js"));
}
