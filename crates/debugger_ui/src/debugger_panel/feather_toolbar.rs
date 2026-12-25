//! Feather: the top of the Debug window as in JetBrains IDEs, a tab for each session and the
//! toolbar, and the actions that open the windows of the debugger.

use std::{any::TypeId, path::Path, sync::Arc};

use dap::{Capabilities, debugger_settings::DebuggerSettings};
use editor::{
    Editor,
    actions::{EvaluateSelectedText, RunToCursor, ToggleInlineValues},
};
use feather_debug::{
    BreakpointId, BreakpointsDialog, DebugTarget, EvaluateDialog, EvaluateExpression,
    ForceRunToCursor, QuickEvaluate, QuickEvaluatePopup, ShowExecutionPoint, SmartStepInto,
    StepTargetsDialog, ViewBreakpoints, function_breakpoints,
};
use gpui::{
    Action, Anchor, App, Context, DispatchPhase, Entity, Focusable as _, WeakEntity, Window,
};
use language::{Language, Point, language_settings::all_language_settings};
use project::debugger::{
    breakpoint_store::{BreakpointState, BreakpointStore, SourceBreakpoint},
    session::{Session, ThreadStatus},
};
use settings::Settings as _;
use ui::{
    ContextMenu, ContextMenuEntry, Divider, DocumentationSide, Indicator, PopoverMenu,
    ToolWindowHeader, ToolWindowTab, Tooltip, prelude::*,
};
use util::{
    ResultExt as _,
    feather_guide::{DEBUGGER, guide_url},
};
use workspace::{Toast, Workspace, notifications::NotificationId};

use super::DebugPanel;
use crate::{
    Continue, ContinueThread, Detach, Pause, Rerun, RerunSession, StepInto, StepOut, StepOver,
    Stop, ToggleIgnoreBreakpoints,
    persistence::DebuggerPaneItem,
    session::{DebugSession, running::RunningState},
};

struct DebugNotice;

fn show_notice(workspace: &mut Workspace, message: &'static str, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<DebugNotice>(), message),
        cx,
    );
}

/// The session that the Debug window shows, unless it has ended.
fn debug_target(workspace: &Workspace, cx: &App) -> Option<DebugTarget> {
    let panel = workspace.panel_of_project::<DebugPanel>(cx)?;
    let session = panel.read(cx).active_session()?;
    let running = session.read(cx).running_state().read(cx);
    let session = running.session().clone();
    if session.read(cx).is_terminated() {
        return None;
    }
    let is_stopped = running.thread_status(cx) == Some(ThreadStatus::Stopped);
    Some(DebugTarget {
        session,
        thread_id: running.selected_thread_id(),
        frame_id: is_stopped
            .then(|| running.selected_stack_frame_id(cx))
            .flatten(),
    })
}

/// The file and the line of the newest caret of the editor in front.
fn caret_line(workspace: &Workspace, cx: &mut App) -> Option<(Arc<Path>, u32)> {
    let editor = workspace.active_item_as::<Editor>(cx)?;
    let (buffer, position) = editor.update(cx, |editor, cx| {
        let point = editor
            .selections
            .newest::<Point>(&editor.display_snapshot(cx))
            .head();
        editor.buffer().read(cx).point_to_buffer_point(point, cx)
    })?;
    let path = BreakpointStore::abs_path_from_buffer(&buffer, cx)?;
    Some((path, position.row))
}

/// The selected text of the editor in front, and the language at its caret.
fn selection_and_language(workspace: &Workspace, cx: &mut App) -> (String, Option<Arc<Language>>) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        return Default::default();
    };
    editor.update(cx, |editor, cx| {
        let selection = editor
            .selections
            .newest::<Point>(&editor.display_snapshot(cx));
        let buffer = editor.buffer().read(cx);
        let text = buffer
            .snapshot(cx)
            .text_for_range(selection.start..selection.end)
            .collect::<String>();
        let language = buffer
            .point_to_buffer_point(selection.head(), cx)
            .and_then(|(buffer, _)| buffer.read(cx).language().cloned());
        (text, language)
    })
}

fn view_breakpoints(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    function_breakpoints::load(workspace, cx);
    // Exception and data breakpoints belong to the session, also while the program runs.
    let session = workspace
        .panel_of_project::<DebugPanel>(cx)
        .and_then(|panel| panel.read(cx).active_session())
        .map(|session| session.read(cx).session(cx));
    let initial = caret_line(workspace, cx).map(|(path, row)| BreakpointId::Line { path, row });
    let project = workspace.project().clone();
    let weak_workspace = workspace.weak_handle();
    let key = function_breakpoints::key(workspace, cx);
    workspace.toggle_modal(window, cx, |window, cx| {
        BreakpointsDialog::new(project, weak_workspace, key, session, initial, window, cx)
    });
}

const NOT_PAUSED: &str = "Expressions are evaluated while the program is paused.";

fn evaluate_expression(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(target) = debug_target(workspace, cx).filter(|target| target.frame_id.is_some())
    else {
        show_notice(workspace, NOT_PAUSED, cx);
        return;
    };
    let (selection, language) = selection_and_language(workspace, cx);
    let project = workspace.project().clone();
    workspace.toggle_modal(window, cx, |window, cx| {
        EvaluateDialog::new(project, target, selection, language, window, cx)
    });
}

fn quick_evaluate(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(target) = debug_target(workspace, cx).filter(|target| target.frame_id.is_some())
    else {
        show_notice(workspace, NOT_PAUSED, cx);
        return;
    };
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        return;
    };
    let (selection, _) = selection_and_language(workspace, cx);
    let selection = selection.trim().to_string();
    if selection.is_empty() {
        // The hover of the debugger finds the expression at the caret itself.
        window.focus(&editor.focus_handle(cx), cx);
        window.dispatch_action(editor::actions::Hover.boxed_clone(), cx);
        return;
    }
    let project = workspace.project().clone();
    let popup = cx.new(|cx| QuickEvaluatePopup::new(project, target, selection, window, cx));
    editor.update(cx, |editor, cx| {
        editor.show_popup_at_caret(popup, window, cx)
    });
}

fn show_execution_point(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = workspace
        .panel_of_project::<DebugPanel>(cx)
        .and_then(|panel| panel.read(cx).active_session())
    else {
        return;
    };
    let running = session.read(cx).running_state().clone();
    running.update(cx, |running, cx| {
        running.go_to_selected_stack_frame(window, cx)
    });
}

fn smart_step_into(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(target) = debug_target(workspace, cx) else {
        return;
    };
    let Some((frame_id, thread_id)) = target.frame_id.zip(target.thread_id) else {
        show_notice(workspace, "Step Into needs a paused program.", cx);
        return;
    };
    let session = target.session;
    if !session
        .read(cx)
        .capabilities()
        .supports_step_in_targets_request
        .unwrap_or_default()
    {
        show_notice(
            workspace,
            "The debug adapter of this session cannot list the calls of a line.",
            cx,
        );
        return;
    }
    let targets = session.read(cx).step_in_targets(frame_id);
    cx.spawn_in(window, async move |workspace, cx| {
        let targets = targets.await?;
        workspace.update_in(cx, |workspace, window, cx| {
            let only = targets
                .first()
                .filter(|_| targets.len() == 1)
                .map(|target| target.id);
            if targets.is_empty() {
                show_notice(workspace, "There is no call to step into in this line.", cx);
            } else if let Some(target_id) = only {
                session.update(cx, |session, cx| {
                    session.step_into_target(thread_id, target_id, cx)
                });
            } else {
                workspace.toggle_modal(window, cx, |_, cx| {
                    StepTargetsDialog::new(session, thread_id, targets, cx)
                });
            }
        })
    })
    .detach_and_log_err(cx);
}

/// The actions of the debugger that an editor has: in a side window they find the session only when
/// they are used.
pub(crate) fn register_in_side_window(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let dap_store = workspace.read(cx).project().read(cx).dap_store();
    let mut is_debugged = false;
    let mut is_stopped = false;
    for session in dap_store.read(cx).sessions() {
        let session = session.read(cx);
        is_debugged |= !session.is_terminated();
        is_stopped |= !session.is_terminated() && session.any_stopped_thread();
    }
    window.on_action_when(is_stopped, TypeId::of::<RunToCursor>(), {
        let workspace = workspace.downgrade();
        move |_, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                workspace
                    .update(cx, |workspace, cx| run_to_cursor(workspace, false, cx))
                    .log_err();
            }
        }
    });
    window.on_action_when(is_debugged, TypeId::of::<EvaluateSelectedText>(), {
        let workspace = workspace.downgrade();
        move |_, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                workspace.update(cx, evaluate_selected_text).log_err();
            }
        }
    });
}

fn evaluate_selected_text(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(target) = debug_target(workspace, cx) else {
        return;
    };
    let (text, _) = selection_and_language(workspace, cx);
    target.session.update(cx, |session, cx| {
        session
            .evaluate(
                text,
                Some(dap::EvaluateArgumentsContext::Repl),
                target.frame_id,
                None,
                cx,
            )
            .detach();
    });
}

fn run_to_cursor(workspace: &mut Workspace, is_forced: bool, cx: &mut Context<Workspace>) {
    let Some(target) = debug_target(workspace, cx) else {
        return;
    };
    let Some(thread_id) = target.thread_id.filter(|_| target.frame_id.is_some()) else {
        show_notice(workspace, "Run to Cursor needs a paused program.", cx);
        return;
    };
    let Some((path, row)) = caret_line(workspace, cx) else {
        return;
    };
    let breakpoint = SourceBreakpoint {
        row,
        path,
        message: None,
        condition: None,
        hit_condition: None,
        state: BreakpointState::Enabled,
    };
    target.session.update(cx, |session, cx| {
        if is_forced {
            session.force_run_to_position(breakpoint, thread_id, cx);
        } else {
            session.run_to_position(breakpoint, thread_id, cx);
        }
    });
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|workspace, _: &ViewBreakpoints, window, cx| {
            view_breakpoints(workspace, window, cx)
        })
        .register_action(|workspace, _: &EvaluateExpression, window, cx| {
            evaluate_expression(workspace, window, cx)
        })
        .register_action(|workspace, _: &QuickEvaluate, window, cx| {
            quick_evaluate(workspace, window, cx)
        })
        .register_action(|workspace, _: &ShowExecutionPoint, window, cx| {
            show_execution_point(workspace, window, cx)
        })
        .register_action(|workspace, _: &SmartStepInto, window, cx| {
            smart_step_into(workspace, window, cx)
        })
        .register_action(|workspace, _: &ForceRunToCursor, _, cx| {
            run_to_cursor(workspace, true, cx)
        });
}

/// What the toolbar has to know of the session it shows.
#[derive(Clone)]
struct ToolbarState {
    running: Entity<RunningState>,
    session: Entity<Session>,
    status: Option<ThreadStatus>,
    capabilities: Capabilities,
    is_terminated: bool,
    /// Whether the adapter runs and takes requests.
    is_connected: bool,
    is_attached: bool,
    ignores_breakpoints: bool,
}

impl ToolbarState {
    fn new(session: &Entity<DebugSession>, cx: &App) -> Self {
        let running = session.read(cx).running_state().clone();
        let state = running.read(cx);
        let session = state.session().clone();
        let status = state.thread_status(cx);
        let read = session.read(cx);
        Self {
            status,
            capabilities: read.capabilities().clone(),
            is_terminated: read.is_terminated(),
            is_connected: read.as_running().is_some(),
            is_attached: read.is_attached(),
            ignores_breakpoints: read.ignore_breakpoints(),
            session,
            running,
        }
    }

    /// Why the program cannot be paused now.
    fn pause_obstacle(&self) -> Option<&'static str> {
        match self.status {
            _ if self.is_terminated => Some("The session has ended."),
            Some(ThreadStatus::Running) => None,
            Some(_) => Some("The program is paused."),
            None => Some("The session is still starting."),
        }
    }

    /// Why the program cannot go on or step now.
    fn step_obstacle(&self) -> Option<&'static str> {
        match self.status {
            _ if self.is_terminated => Some("The session has ended."),
            Some(ThreadStatus::Stopped) => None,
            _ => Some("The program is running."),
        }
    }
}

fn tool_button(
    id: &'static str,
    icon: IconName,
    title: &'static str,
    action: Box<dyn Action>,
    obstacle: Option<&'static str>,
    focus_handle: &gpui::FocusHandle,
) -> IconButton {
    let focus_handle = focus_handle.clone();
    ToolWindowHeader::button(id, icon)
        .aria_label(title)
        .tab_index(0isize)
        .disabled(obstacle.is_some())
        .tooltip(move |_, cx| match obstacle {
            Some(obstacle) => {
                Tooltip::with_meta_in(title, Some(&*action), obstacle, &focus_handle, cx)
            }
            None => Tooltip::for_action_in(title, &*action, &focus_handle, cx),
        })
}

fn inline_values_are_shown(cx: &App) -> bool {
    all_language_settings(None, cx)
        .defaults
        .inlay_hints
        .show_value_hints
}

impl DebugPanel {
    /// The tabs of the sessions and the toolbar.
    pub(super) fn render_feather_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let active_session = self.active_session.clone()?;
        let state = ToolbarState::new(&active_session, cx);
        // The threads are asked for here, so that Pause works before the first stop.
        if state.session.read(cx).is_started() {
            state.session.update(cx, |session, cx| session.threads(cx));
        }

        let sessions = self
            .sessions_with_children
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut tabs = Vec::with_capacity(sessions.len());
        for (index, session) in sessions.into_iter().enumerate() {
            let label = session
                .update(cx, |session, cx| session.label(cx))
                .unwrap_or_else(|| "(child)".into());
            let indicator = {
                let running = session.read(cx).running_state().read(cx);
                if running.session().read(cx).is_terminated() {
                    Color::Error
                } else if running.thread_status(cx) == Some(ThreadStatus::Stopped) {
                    Color::Conflict
                } else {
                    Color::Success
                }
            };
            let entity_id = session.entity_id();
            let is_active = session == active_session;
            tabs.push(
                ToolWindowTab::new(("debug-session-tab", index), label)
                    .toggle_state(is_active)
                    .tab_index(0isize)
                    .end_slot(
                        h_flex()
                            .gap_1()
                            .child(Indicator::dot().color(indicator))
                            .child(
                                IconButton::new(("close-debug-session", index), IconName::Close)
                                    .icon_size(IconSize::XSmall)
                                    .aria_label("Close Session")
                                    .tooltip(Tooltip::text("Close Session"))
                                    .on_click(cx.listener(move |panel, _, window, cx| {
                                        cx.stop_propagation();
                                        panel.close_session(entity_id, window, cx);
                                    })),
                            ),
                    )
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.activate_session(session.clone(), window, cx);
                        panel.focus_active_item(window, cx);
                    })),
            );
        }

        let header = ToolWindowHeader::new("debug-sessions")
            .title("Debug")
            .tabs(tabs)
            .action(
                ToolWindowHeader::button("debug-new-session", IconName::Plus)
                    .aria_label("Start Debug Session")
                    .tab_index(0isize)
                    .tooltip(Tooltip::text("Start Debug Session"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(crate::Start.boxed_clone(), cx)
                    }),
            )
            .action(workspace::tool_window_actions(cx.entity_id(), cx));

        Some(
            v_flex()
                .w_full()
                .flex_none()
                .child(header)
                .child(self.render_feather_toolbar(state, window, cx)),
        )
    }

    fn render_feather_toolbar(
        &mut self,
        state: ToolbarState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus_handle = self.focus_handle.clone();
        let step_obstacle = state.step_obstacle();
        let running = state.running.clone();
        let step = |button: IconButton,
                    run: fn(&mut RunningState, &mut Context<RunningState>),
                    window: &mut Window| {
            button
                .on_click(window.listener_for(&running, move |running, _, _, cx| run(running, cx)))
        };
        let rerun = tool_button(
            "debug-rerun",
            IconName::Rerun,
            "Rerun",
            RerunSession.boxed_clone(),
            None,
            &focus_handle,
        )
        .on_click(cx.listener(|panel, _, window, cx| panel.feather_rerun(window, cx)));
        let stop = tool_button(
            "debug-stop",
            IconName::Stop,
            "Stop",
            Stop.boxed_clone(),
            state.is_terminated.then_some("The session has ended."),
            &focus_handle,
        );
        let stop = step(stop, |running, cx| running.shutdown(cx), window);
        let resume = tool_button(
            "debug-continue",
            IconName::DebugContinue,
            "Resume Program",
            Continue.boxed_clone(),
            step_obstacle,
            &focus_handle,
        );
        let resume = step(resume, RunningState::continue_program, window);
        let pause = tool_button(
            "debug-pause",
            IconName::DebugPause,
            "Pause Program",
            Pause.boxed_clone(),
            state.pause_obstacle(),
            &focus_handle,
        );
        let pause = step(pause, |running, cx| running.pause_thread(cx), window);
        let step_over = tool_button(
            "debug-step-over",
            IconName::DebugStepOver,
            "Step Over",
            StepOver.boxed_clone(),
            step_obstacle,
            &focus_handle,
        );
        let step_over = step(step_over, RunningState::step_over, window);
        let step_into = tool_button(
            "debug-step-into",
            IconName::DebugStepInto,
            "Step Into",
            StepInto.boxed_clone(),
            step_obstacle,
            &focus_handle,
        );
        let step_into = step(step_into, RunningState::step_in, window);
        let step_out = tool_button(
            "debug-step-out",
            IconName::DebugStepOut,
            "Step Out",
            StepOut.boxed_clone(),
            step_obstacle,
            &focus_handle,
        );
        let step_out = step(step_out, RunningState::step_out, window);
        let view_breakpoints = tool_button(
            "debug-view-breakpoints",
            IconName::DebugBreakpoint,
            "View Breakpoints",
            ViewBreakpoints.boxed_clone(),
            None,
            &focus_handle,
        )
        .on_click(|_, window, cx| window.dispatch_action(ViewBreakpoints.boxed_clone(), cx));
        let mute = tool_button(
            "debug-mute-breakpoints",
            IconName::DebugIgnoreBreakpoints,
            "Mute Breakpoints",
            ToggleIgnoreBreakpoints.boxed_clone(),
            (!state.is_connected || state.is_terminated)
                .then_some("The session is not connected to an adapter."),
            &focus_handle,
        )
        .toggle_state(state.ignores_breakpoints);
        let mute = step(mute, RunningState::toggle_ignore_breakpoints, window);

        h_flex()
            .w_full()
            .px_1()
            .py_0p5()
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(rerun)
            .child(stop)
            .child(Divider::vertical())
            .child(resume)
            .child(pause)
            .child(step_over)
            .child(step_into)
            .child(step_out)
            .child(Divider::vertical())
            .child(view_breakpoints)
            .child(mute)
            .child(self.render_more_menu(state, cx))
            .into_any_element()
    }

    /// Runs the session again. One that has ended and was not started from a run configuration is
    /// no longer there, so the last debug task starts again.
    pub(crate) fn feather_rerun(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_session) = self.active_session.clone() else {
            window.dispatch_action(Rerun.boxed_clone(), cx);
            return;
        };
        let running = active_session.read(cx).running_state().clone();
        let session = running.read(cx).session().read(cx);
        let is_gone = session.is_terminated()
            && !session
                .label()
                .is_some_and(|label| feather_run::was_debugged(&label, cx));
        if is_gone {
            window.dispatch_action(Rerun.boxed_clone(), cx);
        } else {
            running.update(cx, |running, cx| running.rerun_session(window, cx));
        }
    }

    fn run_to_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).active_item_as::<Editor>(cx))
        else {
            return;
        };
        editor.update(cx, |editor, cx| {
            let row = editor
                .selections
                .newest::<Point>(&editor.display_snapshot(cx))
                .head()
                .row;
            editor.run_to_line(row, window, cx);
        });
    }

    fn toggle_inline_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let show = !inline_values_are_shown(cx);
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings
                .project
                .all_languages
                .defaults
                .inlay_hints
                .get_or_insert_default()
                .show_value_hints = Some(show);
        });
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        // Editors that are open already keep their own switch.
        let editors = workspace
            .read(cx)
            .items_of_type::<Editor>(cx)
            .collect::<Vec<_>>();
        for editor in editors {
            editor.update(cx, |editor, cx| {
                if editor.inline_values_enabled() != show {
                    editor.toggle_inline_values(&ToggleInlineValues, window, cx);
                }
            });
        }
    }

    fn render_more_menu(
        &self,
        state: ToolbarState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let panel = cx.weak_entity();
        let focus_handle = self.focus_handle.clone();
        PopoverMenu::new("debug-more-menu")
            .trigger_with_tooltip(
                ToolWindowHeader::button("debug-more", IconName::Ellipsis)
                    .aria_label("More")
                    .tab_index(0isize),
                Tooltip::text("More"),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                Some(more_menu(
                    panel.clone(),
                    state.clone(),
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
    }
}

/// An entry that is grey, with the reason beside it.
fn disabled_entry(label: &'static str, reason: &'static str) -> ContextMenuEntry {
    ContextMenuEntry::new(label)
        .disabled(true)
        .documentation_aside(DocumentationSide::Right, move |_| {
            Label::new(reason).into_any_element()
        })
}

fn action_entry(
    menu: ContextMenu,
    label: &'static str,
    action: Box<dyn Action>,
    obstacle: Option<&'static str>,
) -> ContextMenu {
    match obstacle {
        Some(reason) => menu.item(disabled_entry(label, reason)),
        None => menu.action(label, action),
    }
}

fn more_menu(
    panel: WeakEntity<DebugPanel>,
    state: ToolbarState,
    focus_handle: gpui::FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let shows_values = inline_values_are_shown(cx);
    let uses_panes = DebuggerSettings::get_global(cx).pane_layout;
    ContextMenu::build(window, cx, move |menu, _, _| {
        let step_obstacle = state.step_obstacle();
        let supports = |flag: Option<bool>| flag.unwrap_or_default();
        let smart_step_obstacle = step_obstacle.or_else(|| {
            (!supports(state.capabilities.supports_step_in_targets_request))
                .then_some("The debug adapter of this session cannot list the calls of a line.")
        });
        let menu = menu.context(focus_handle);
        let menu = action_entry(
            menu,
            "Smart Step Into",
            SmartStepInto.boxed_clone(),
            smart_step_obstacle,
        );
        // Upstream handles Run to Cursor on the editor, which does not have the focus here.
        let menu = match step_obstacle {
            Some(reason) => menu.item(disabled_entry("Run to Cursor", reason)),
            None => {
                let panel = panel.clone();
                menu.entry(
                    "Run to Cursor",
                    Some(editor::actions::RunToCursor.boxed_clone()),
                    move |window, cx| {
                        panel
                            .update(cx, |panel, cx| panel.run_to_caret(window, cx))
                            .log_err();
                    },
                )
            }
        };
        let menu = action_entry(
            menu,
            "Force Run to Cursor",
            ForceRunToCursor.boxed_clone(),
            step_obstacle,
        );
        let menu = action_entry(
            menu.separator(),
            "Show Execution Point",
            ShowExecutionPoint.boxed_clone(),
            step_obstacle,
        );
        let menu = action_entry(
            menu,
            "Evaluate Expression…",
            EvaluateExpression.boxed_clone(),
            step_obstacle,
        );

        let reset_frame_obstacle = step_obstacle.or_else(|| {
            (!supports(state.capabilities.supports_restart_frame))
                .then_some("The debug adapter of this session cannot reset a frame.")
        });
        let menu = match reset_frame_obstacle {
            Some(reason) => menu.item(disabled_entry("Reset Frame", reason)),
            None => {
                let running = state.running.clone();
                menu.entry("Reset Frame", None, move |_, cx| {
                    let (frames, frame_id) = {
                        let running = running.read(cx);
                        (
                            running.stack_frame_list().clone(),
                            running.selected_stack_frame_id(cx),
                        )
                    };
                    if let Some(frame_id) = frame_id {
                        frames.update(cx, |frames, cx| frames.restart_stack_frame(frame_id, cx));
                    }
                })
            }
        };
        let menu = match step_obstacle {
            None if supports(state.capabilities.supports_single_thread_execution_requests) => {
                menu.action("Resume This Thread", ContinueThread.boxed_clone())
            }
            _ => menu,
        };
        let detach_obstacle = (!state.is_attached || state.is_terminated)
            .then_some("Detach works for a process that the debugger was attached to.");
        let menu = action_entry(menu, "Detach", Detach.boxed_clone(), detach_obstacle);

        let toggle_values = panel.clone();
        let fs_panel = panel;
        let menu = menu
            .separator()
            .toggleable_entry(
                "Show Values Inline",
                shows_values,
                IconPosition::Start,
                None,
                move |window, cx| {
                    toggle_values
                        .update(cx, |panel, cx| panel.toggle_inline_values(window, cx))
                        .log_err();
                },
            )
            .toggleable_entry(
                "Pane Layout",
                uses_panes,
                IconPosition::Start,
                None,
                move |_, cx| {
                    fs_panel
                        .update(cx, |panel, cx| {
                            settings::update_settings_file(
                                panel.fs.clone(),
                                cx,
                                move |settings, _| {
                                    settings.debugger.get_or_insert_default().pane_layout =
                                        Some(!uses_panes);
                                },
                            );
                        })
                        .log_err();
                },
            );

        let views = [
            (
                DebuggerPaneItem::MemoryView,
                supports(state.capabilities.supports_read_memory_request),
                "The debug adapter of this session cannot read memory.",
            ),
            (
                DebuggerPaneItem::Modules,
                supports(state.capabilities.supports_modules_request),
                "The debug adapter of this session does not list modules.",
            ),
            (
                DebuggerPaneItem::LoadedSources,
                supports(state.capabilities.supports_loaded_sources_request),
                "The debug adapter of this session does not list its sources.",
            ),
        ];
        let mut menu = menu.separator();
        for (item, is_supported, reason) in views {
            let label: SharedString = item.to_shared_string();
            if is_supported {
                let running = state.running.clone();
                menu = menu.entry(label, None, move |window, cx| {
                    running.update(cx, |running, cx| running.activate_item(item, window, cx));
                });
            } else {
                menu = menu.item(
                    ContextMenuEntry::new(label)
                        .disabled(true)
                        .documentation_aside(DocumentationSide::Right, move |_| {
                            Label::new(reason).into_any_element()
                        }),
                );
            }
        }

        menu.separator()
            .action(
                "Edit Debug Configurations",
                zed_actions::OpenProjectDebugTasks.boxed_clone(),
            )
            .action(
                "Debug Adapter Logs",
                debugger_tools::OpenDebugAdapterLogs.boxed_clone(),
            )
            .entry("Documentation", None, |_, cx| {
                cx.open_url(&guide_url(DEBUGGER))
            })
    })
}
