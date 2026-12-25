//! Feather: what the Debug window and the Breakpoints dialog need from a session on top of upstream.

use std::{path::Path, sync::Arc};

use anyhow::{Result, anyhow};
use dap::{
    Capabilities, EvaluateArgumentsContext, StackFramePresentationHint, StepInTargetsArguments,
    StoppedEvent, VariableReference,
};
use gpui::{App, AppContext as _, Context, Entity, Task, TaskExt as _};
use util::ResultExt as _;

use super::{RunningMode, Session, SessionEvent, SessionState, ThreadId, ThreadStatus};
use crate::debugger::{
    breakpoint_store::{BreakpointStore, BreakpointUpdatedReason, SourceBreakpoint},
    dap_command::{self, EvaluateCommand, LocalDapCommand, LocationsCommand, VariablesCommand},
};

#[derive(Debug, PartialEq, Eq, Hash)]
struct SetFunctionBreakpointsCommand {
    breakpoints: Vec<dap::FunctionBreakpoint>,
}

impl LocalDapCommand for SetFunctionBreakpointsCommand {
    type Response = Vec<dap::Breakpoint>;
    type DapRequest = dap::requests::SetFunctionBreakpoints;

    fn is_supported(capabilities: &Capabilities) -> bool {
        capabilities.supports_function_breakpoints.unwrap_or(false)
    }

    fn to_dap(&self) -> <Self::DapRequest as dap::requests::Request>::Arguments {
        dap::SetFunctionBreakpointsArguments {
            breakpoints: self.breakpoints.clone(),
        }
    }

    fn response_from_dap(
        &self,
        message: <Self::DapRequest as dap::requests::Request>::Response,
    ) -> Result<Self::Response> {
        Ok(message.breakpoints)
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct StepInTargetsCommand {
    frame_id: u64,
}

impl LocalDapCommand for StepInTargetsCommand {
    type Response = Vec<dap::StepInTarget>;
    type DapRequest = dap::requests::StepInTargets;

    fn to_dap(&self) -> <Self::DapRequest as dap::requests::Request>::Arguments {
        StepInTargetsArguments {
            frame_id: self.frame_id,
        }
    }

    fn response_from_dap(
        &self,
        message: <Self::DapRequest as dap::requests::Request>::Response,
    ) -> Result<Self::Response> {
        Ok(message.targets)
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct StepIntoTargetCommand {
    thread_id: i64,
    target_id: u64,
    single_thread: Option<bool>,
}

impl LocalDapCommand for StepIntoTargetCommand {
    type Response = <dap::requests::StepIn as dap::requests::Request>::Response;
    type DapRequest = dap::requests::StepIn;

    fn to_dap(&self) -> <Self::DapRequest as dap::requests::Request>::Arguments {
        dap::StepInArguments {
            thread_id: self.thread_id,
            single_thread: self.single_thread,
            target_id: Some(self.target_id),
            granularity: None,
        }
    }

    fn response_from_dap(
        &self,
        _message: <Self::DapRequest as dap::requests::Request>::Response,
    ) -> Result<Self::Response> {
        Ok(())
    }
}

/// The exception at which a thread has stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExceptionStop {
    pub thread_id: ThreadId,
    name: String,
    message: String,
    /// Which stop this is of, so that a late answer does not describe a newer one.
    stop: u64,
}

impl ExceptionStop {
    /// The name and the whole message, such as `KeyError: 'b'`.
    pub fn full_text(&self) -> String {
        let Self { name, message, .. } = self;
        if message.is_empty() || message == name {
            name.clone()
        } else if message
            .strip_prefix(name.as_str())
            .is_some_and(|rest| rest.starts_with(':'))
        {
            message.clone()
        } else {
            format!("{name}: {message}")
        }
    }

    /// The first line of [`Self::full_text`].
    pub fn summary(&self) -> String {
        let text = self.full_text();
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default();
        if lines.next().is_some() {
            format!("{first}…")
        } else {
            first.to_string()
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct ExceptionInfoCommand {
    thread_id: i64,
}

impl LocalDapCommand for ExceptionInfoCommand {
    type Response = dap::ExceptionInfoResponse;
    type DapRequest = dap::requests::ExceptionInfo;

    fn is_supported(capabilities: &Capabilities) -> bool {
        capabilities
            .supports_exception_info_request
            .unwrap_or(false)
    }

    fn to_dap(&self) -> <Self::DapRequest as dap::requests::Request>::Arguments {
        dap::ExceptionInfoArguments {
            thread_id: self.thread_id,
        }
    }

    fn response_from_dap(
        &self,
        message: <Self::DapRequest as dap::requests::Request>::Response,
    ) -> Result<Self::Response> {
        Ok(message)
    }
}

impl RunningMode {
    pub(super) fn send_function_breakpoints(
        &self,
        breakpoint_store: &Entity<BreakpointStore>,
        muted: bool,
        cx: &App,
    ) -> Task<Result<()>> {
        let breakpoints = breakpoint_store
            .read(cx)
            .function_breakpoints()
            .iter()
            .filter(|breakpoint| breakpoint.enabled && !muted)
            .map(|breakpoint| dap::FunctionBreakpoint {
                name: breakpoint.name.clone(),
                condition: breakpoint.condition.clone(),
                hit_condition: breakpoint.hit_condition.clone(),
            })
            .collect();
        let request = self.request(SetFunctionBreakpointsCommand { breakpoints });
        cx.background_spawn(async move {
            request.await?;
            Ok(())
        })
    }
}

impl Session {
    /// Keeps what a stop says about its exception, and asks the adapter for more when it can tell.
    pub(super) fn read_exception(&mut self, event: &StoppedEvent, cx: &mut Context<Self>) {
        self.stop_count += 1;
        self.active_snapshot.exception = None;
        if event.reason != dap::StoppedEventReason::Exception {
            return;
        }
        let Some(thread_id) = event.thread_id else {
            return;
        };

        let filled = |text: &Option<String>| text.clone().filter(|text| !text.trim().is_empty());
        let (name, message) = match (filled(&event.text), filled(&event.description)) {
            // This description only repeats the reason of the stop.
            (Some(text), Some(description)) if description != "Paused on exception" => {
                (text, description)
            }
            (Some(text), _) => (text, String::new()),
            (None, Some(description)) => (description, String::new()),
            (None, None) => ("Exception".to_string(), String::new()),
        };
        let stop = self.stop_count;
        self.active_snapshot.exception = Some(ExceptionStop {
            thread_id: ThreadId(thread_id),
            name,
            message,
            stop,
        });

        let command = ExceptionInfoCommand { thread_id };
        if !ExceptionInfoCommand::is_supported(&self.capabilities) {
            return;
        }
        let response = self.state.request_dap(command);
        cx.spawn(async move |this, cx| {
            let response = response.await?;
            this.update(cx, |session, cx| {
                let Some(exception) = session
                    .active_snapshot
                    .exception
                    .as_mut()
                    .filter(|exception| exception.stop == stop)
                else {
                    return;
                };
                let details = response.details.as_ref();
                exception.name = details
                    .and_then(|details| filled(&details.type_name))
                    .unwrap_or(response.exception_id);
                exception.message = details
                    .and_then(|details| filled(&details.message))
                    .or_else(|| filled(&response.description))
                    .unwrap_or_default();
                cx.emit(SessionEvent::Variables);
                cx.emit(SessionEvent::InvalidateInlineValue);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// The exception a thread has stopped at, while it stands there.
    pub fn exception_of(&self, thread_id: ThreadId) -> Option<&ExceptionStop> {
        let is_historic = self.selected_snapshot_index.is_some();
        let snapshot = self.session_state();
        snapshot.exception.as_ref().filter(|exception| {
            exception.thread_id == thread_id
                && (is_historic
                    || snapshot.thread_states.thread_status(thread_id) == ThreadStatus::Stopped)
        })
    }

    /// The exception to show beside the line of a frame: that of the frame it was raised in,
    /// as far as the sources go.
    pub fn exception_at_frame(
        &self,
        thread_id: ThreadId,
        stack_frame_id: u64,
    ) -> Option<&ExceptionStop> {
        let raising_frame = self
            .session_state()
            .threads
            .get(&thread_id)?
            .stack_frames
            .iter()
            .find(|frame| {
                !matches!(
                    frame.dap.presentation_hint,
                    Some(
                        StackFramePresentationHint::Deemphasize
                            | StackFramePresentationHint::Subtle
                            | StackFramePresentationHint::Label
                    )
                ) && frame
                    .dap
                    .source
                    .as_ref()
                    .is_some_and(|source| source.path.is_some())
            })?;
        self.exception_of(thread_id)
            .filter(|_| raising_frame.dap.id == stack_frame_id)
    }

    pub(super) fn update_function_breakpoints(&mut self, cx: &mut App) {
        let supported = self
            .capabilities
            .supports_function_breakpoints
            .unwrap_or(false);
        if let Some(local) = self.as_running()
            && supported
            && !self.is_session_terminated
        {
            local
                .send_function_breakpoints(&self.breakpoint_store, self.ignore_breakpoints, cx)
                .detach_and_log_err(cx);
        }
    }

    /// The context for an expression that was entered to have it evaluated, outside of the
    /// Console. Debugpy evaluates what comes from a console and runs it when it is a statement,
    /// such as `x = 5`. Other adapters can take such input for one of their commands, as CodeLLDB
    /// does, and no capability tells them apart.
    pub(super) fn expression_context(&self) -> EvaluateArgumentsContext {
        if self.adapter.0.as_ref() == "Debugpy" {
            EvaluateArgumentsContext::Repl
        } else {
            EvaluateArgumentsContext::Watch
        }
    }

    /// Lets a session of the fake adapter stand for one of a real adapter.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_adapter_name(&mut self, name: &'static str) {
        self.adapter = dap::adapters::DebugAdapterName(name.into());
    }

    pub fn evaluate_for_result(
        &mut self,
        expression: String,
        frame_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Task<Result<dap::EvaluateResponse>> {
        let context = self.expression_context();
        let is_from_console = context == EvaluateArgumentsContext::Repl;
        let request = self.state.request_dap(EvaluateCommand {
            expression,
            context: Some(context),
            frame_id,
            source: None,
        });
        cx.spawn(async move |this, cx| {
            let mut response = request.await?;
            // Debugpy leaves `None` out of what it answers to a console. An empty string still
            // has its quotes.
            if is_from_console && response.result.is_empty() && response.variables_reference == 0 {
                response.result = "None".to_string();
            }
            // What was evaluated can have changed values.
            this.update(cx, |session, cx| {
                session.invalidate_command_type::<VariablesCommand>();
                cx.emit(SessionEvent::Variables);
            })?;
            Ok(response)
        })
    }

    /// Whether the children behind a reference have arrived.
    pub fn has_variables(&self, variables_reference: VariableReference) -> bool {
        self.session_state()
            .variables
            .contains_key(&variables_reference)
    }

    /// The name of a frame that the session has asked for already.
    pub fn frame_name(&self, stack_frame_id: u64) -> Option<String> {
        self.session_state()
            .stack_frames
            .get(&stack_frame_id)
            .map(|frame| frame.dap.name.clone())
    }

    pub fn location_of_reference(&self, reference: u64) -> Task<Result<dap::LocationsResponse>> {
        self.state.request_dap(LocationsCommand { reference })
    }

    pub fn step_in_targets(&self, frame_id: u64) -> Task<Result<Vec<dap::StepInTarget>>> {
        if !self
            .capabilities
            .supports_step_in_targets_request
            .unwrap_or(false)
        {
            return Task::ready(Err(anyhow!(
                "The debug adapter cannot list the calls of a line."
            )));
        }
        self.state.request_dap(StepInTargetsCommand { frame_id })
    }

    pub fn step_into_target(
        &mut self,
        thread_id: ThreadId,
        target_id: u64,
        cx: &mut Context<Self>,
    ) {
        self.select_historic_snapshot(None, cx);
        let command = StepIntoTargetCommand {
            thread_id: thread_id.0,
            target_id,
            single_thread: self.capabilities.supports_single_thread_execution_requests,
        };
        self.active_snapshot.thread_states.process_step(thread_id);
        self.request(
            command,
            Self::on_step_response::<StepIntoTargetCommand>(thread_id),
            cx,
        )
        .detach();
    }

    /// Runs to a line without stopping at any breakpoint on the way.
    pub fn force_run_to_position(
        &mut self,
        breakpoint: SourceBreakpoint,
        active_thread_id: ThreadId,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.active_snapshot
                .thread_states
                .thread_state(active_thread_id),
            Some(ThreadStatus::Stopped)
        ) {
            return;
        }
        let breakpoint_store = self.breakpoint_store.clone();
        let SessionState::Running(local) = &mut self.state else {
            return;
        };
        let path = breakpoint.path.clone();
        let cleared = local.send_source_breakpoints(true, &breakpoint_store, cx);
        local.tmp_breakpoint = Some(breakpoint.clone());
        self.skips_breakpoints_until_stop = true;
        cx.spawn(async move |this, cx| {
            for (path, error) in cleared.await {
                log::error!("failed to clear breakpoints for {path:?}: {error:#}");
            }
            let request = this.update(cx, |session, _| {
                session.as_running().map(|local| {
                    local.request(dap_command::SetBreakpoints {
                        source: super::client_source(&path),
                        source_modified: Some(false),
                        breakpoints: vec![breakpoint.into()],
                    })
                })
            })?;
            if let Some(request) = request
                && let Err(error) = request.await
            {
                // The program stays where it is, so it needs its breakpoints back.
                this.update(cx, |session, cx| {
                    if let Some(local) = session.as_running_mut() {
                        local.tmp_breakpoint = None;
                    }
                    session.restore_breakpoints_after_run(path, cx);
                })?;
                return Err(error);
            }
            this.update(cx, |session, cx| {
                session.continue_program(active_thread_id, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    /// Gives the adapter the breakpoints back after a run to a line. `path` is that of the line.
    pub(super) fn restore_breakpoints_after_run(
        &mut self,
        path: Arc<Path>,
        cx: &mut Context<Self>,
    ) {
        let skipped = std::mem::take(&mut self.skips_breakpoints_until_stop);
        let muted = self.ignore_breakpoints;
        let breakpoint_store = self.breakpoint_store.clone();
        let Some(local) = self.as_running() else {
            return;
        };
        if muted {
            let request = local.request(dap_command::SetBreakpoints {
                source: super::client_source(&path),
                source_modified: Some(false),
                breakpoints: Vec::new(),
            });
            cx.background_spawn(async move {
                request.await.log_err();
            })
            .detach();
            return;
        }
        if skipped {
            let restored = local.send_source_breakpoints(false, &breakpoint_store, cx);
            cx.background_spawn(async move {
                for (path, error) in restored.await {
                    log::error!("failed to set breakpoints for {path:?}: {error:#}");
                }
            })
            .detach();
        }
        local
            .send_breakpoints_from_path(
                path,
                BreakpointUpdatedReason::Toggled,
                &breakpoint_store,
                cx,
            )
            .detach();
    }

    /// Removes the temporary breakpoint at which the program has stopped.
    pub(super) fn remove_hit_temporary_breakpoint(
        &mut self,
        thread_id: ThreadId,
        frames: &[dap::StackFrame],
        cx: &mut Context<Self>,
    ) {
        if self.stopped_at_breakpoint != Some(thread_id) {
            return;
        }
        self.stopped_at_breakpoint = None;
        let Some(frame) = frames.first() else {
            return;
        };
        let Some(path) = frame.source.as_ref().and_then(|source| source.path.clone()) else {
            return;
        };
        let Some(row) = frame
            .line
            .checked_sub(1)
            .and_then(|row| u32::try_from(row).ok())
        else {
            return;
        };
        self.breakpoint_store.update(cx, |store, cx| {
            store.remove_temporary_breakpoint_at(Path::new(&path), row, cx)
        });
    }

    pub fn set_data_breakpoint(
        &mut self,
        data_id: &str,
        condition: Option<String>,
        hit_condition: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.data_breakpoints.get_mut(data_id) {
            state.dap.condition = condition;
            state.dap.hit_condition = hit_condition;
            self.send_data_breakpoints(cx);
            cx.notify();
        }
    }

    pub fn remove_data_breakpoint(&mut self, data_id: &str, cx: &mut Context<Self>) {
        if self.data_breakpoints.remove(data_id).is_some() {
            self.send_data_breakpoints(cx);
            cx.notify();
        }
    }
}
