//! What a turn or a command that was stopped looks like in the thread: a quiet "Stopped" after the
//! entry, and not the text that Claude Code writes for its model. That text comes through the ACP
//! adapter: as the output of a command at once, as the result of a tool and as a message of the
//! user when a session is opened again.

use std::collections::{BTreeSet, HashMap};

use agent_client_protocol::{v1::schema as acp_v1, v2::schema as acp_v2};
use gpui::{App, Context};

use crate::{AcpThread, AcpThreadEvent, TerminalProviderEvent};

/// The whole text of a message that Claude Code writes in the name of the user.
const INTERRUPTIONS: [&str; 2] = [
    "[Request interrupted by user]",
    "[Request interrupted by user for tool use]",
];
/// How the result of a tool begins that was refused, or stopped while it ran.
const REFUSALS: [&str; 2] = [
    "The user doesn't want to proceed with this tool use.",
    "The user doesn't want to take this action right now.",
];
/// What stands before the words of the user in such a result.
const WORDS_OF_USER: &str = "the user said:";

#[derive(Default)]
pub(crate) struct Stops {
    after_entries: BTreeSet<usize>,
    /// The output of a command that may be the text for the model. Only the exit tells: a stopped
    /// command has no exit code, and one that printed the same text has one.
    held_output: HashMap<acp_v2::TerminalId, Vec<u8>>,
}

impl Stops {
    pub(crate) fn truncate(&mut self, entry_count: usize) {
        self.after_entries.retain(|index| *index < entry_count);
    }
}

fn is_interruption(text: &str) -> bool {
    INTERRUPTIONS.contains(&text.trim())
}

/// The words of the user in the result of a tool that was stopped or refused, which are empty most
/// of the time. `None` for every other result.
fn words_in_refusal(text: &str) -> Option<&str> {
    let text = without_fence(text);
    if is_interruption(text) {
        return Some("");
    }
    if !REFUSALS.iter().any(|refusal| text.starts_with(refusal)) {
        return None;
    }
    Some(
        text.split_once(WORDS_OF_USER)
            .map_or("", |(_, words)| words.trim()),
    )
}

/// The adapter puts the text of a failed tool into a code block.
fn without_fence(text: &str) -> &str {
    let text = text.trim();
    if !text.starts_with("```") {
        return text;
    }
    text.split_once('\n')
        .map_or(text, |(_, body)| body.trim_end_matches('`').trim())
}

fn text_of_content(content: &[acp_v1::ToolCallContent]) -> Option<&str> {
    let [acp_v1::ToolCallContent::Content(content)] = content else {
        return None;
    };
    match &content.content {
        acp_v1::ContentBlock::Text(text) => Some(&text.text),
        _ => None,
    }
}

fn text_of_raw_output(output: &serde_json::Value) -> Option<&str> {
    match output {
        serde_json::Value::String(text) => Some(text),
        serde_json::Value::Array(blocks) => match blocks.as_slice() {
            [block] => block.get("text")?.as_str(),
            _ => None,
        },
        _ => None,
    }
}

/// Takes the text for the model out of an update, so that what the tool call showed before stays,
/// such as the difference of a file. Returns whether there was one.
pub(crate) fn take_refusal(update: &mut acp_v1::ToolCallUpdate) -> bool {
    let fields = &mut update.fields;
    if fields
        .status
        .is_some_and(|status| status != acp_v1::ToolCallStatus::Failed)
    {
        return false;
    }
    let shown = fields
        .content
        .as_deref()
        .and_then(text_of_content)
        .and_then(words_in_refusal)
        .map(str::to_owned);
    let raw = fields
        .raw_output
        .as_ref()
        .and_then(text_of_raw_output)
        .and_then(words_in_refusal)
        .map(str::to_owned);
    let words = match (shown, raw) {
        (Some(words), _) => {
            fields.content = None;
            words
        }
        (None, Some(words)) => words,
        (None, None) => return false,
    };
    fields.raw_output = None;
    if !words.is_empty() {
        fields.content = Some(vec![words.into()]);
    }
    true
}

impl AcpThread {
    /// Whether the work ended here because the user stopped it or refused it.
    pub fn is_stopped_after(&self, entry_index: usize) -> bool {
        self.stops.after_entries.contains(&entry_index)
    }

    /// Whether a new message comes after a stop, and is not the rest of the message before it.
    pub(crate) fn ends_with_stop(&self) -> bool {
        self.entries
            .len()
            .checked_sub(1)
            .is_some_and(|last| self.is_stopped_after(last))
    }

    pub(crate) fn mark_stopped_at_end(&mut self, cx: &mut Context<Self>) {
        if let Some(last) = self.entries.len().checked_sub(1) {
            self.mark_stopped_after(last, cx);
        }
    }

    pub(crate) fn mark_tool_call_stopped(
        &mut self,
        id: &acp_v2::ToolCallId,
        cx: &mut Context<Self>,
    ) {
        if let Some((index, _)) = self.tool_call(id) {
            self.mark_stopped_after(index, cx);
        }
    }

    fn mark_stopped_after(&mut self, entry_index: usize, cx: &mut Context<Self>) {
        if self.stops.after_entries.insert(entry_index) {
            cx.emit(AcpThreadEvent::EntryUpdated(entry_index));
            cx.notify();
        }
    }

    /// Whether this is a message that Claude Code wrote in the name of the user.
    pub(crate) fn take_interruption(
        &mut self,
        content: &acp_v2::ContentBlock,
        cx: &mut Context<Self>,
    ) -> bool {
        let acp_v2::ContentBlock::Text(text) = content else {
            return false;
        };
        if !is_interruption(&text.text) {
            return false;
        }
        self.mark_stopped_at_end(cx);
        true
    }

    /// Holds the output that may be the text for the model until the exit tells what it is. Returns
    /// the event if it is to be handled now.
    pub(crate) fn hold_refusal(
        &mut self,
        event: TerminalProviderEvent,
        cx: &mut Context<Self>,
    ) -> Option<TerminalProviderEvent> {
        match &event {
            TerminalProviderEvent::Output { terminal_id, data } => {
                let is_refusal =
                    std::str::from_utf8(data).is_ok_and(|text| words_in_refusal(text).is_some());
                if !is_refusal {
                    return Some(event);
                }
                self.stops
                    .held_output
                    .insert(acp_v2::TerminalId::new(terminal_id.0.clone()), data.clone());
                None
            }
            TerminalProviderEvent::Exit {
                terminal_id,
                status,
            } => {
                let terminal_id = acp_v2::TerminalId::new(terminal_id.0.clone());
                if let Some(data) = self.stops.held_output.remove(&terminal_id) {
                    let words = std::str::from_utf8(&data)
                        .ok()
                        .and_then(words_in_refusal)
                        .unwrap_or_default();
                    if status.exit_code.is_some() {
                        self.write_held_output(terminal_id, data, cx);
                    } else {
                        let words = words.as_bytes().to_vec();
                        if let Some(index) = self.entry_of_terminal(&terminal_id, cx) {
                            self.mark_stopped_after(index, cx);
                        }
                        self.write_held_output(terminal_id, words, cx);
                    }
                }
                Some(event)
            }
            _ => Some(event),
        }
    }

    fn write_held_output(
        &mut self,
        terminal_id: acp_v2::TerminalId,
        data: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        if data.is_empty() {
            return;
        }
        if let Some(terminal) = self.terminals.get(&terminal_id) {
            terminal.update(cx, |terminal, cx| terminal.write_display_output(&data, cx));
        } else {
            self.pending_terminal_output
                .entry(terminal_id)
                .or_default()
                .push(data);
        }
    }

    fn entry_of_terminal(&self, terminal_id: &acp_v2::TerminalId, cx: &App) -> Option<usize> {
        self.entries.iter().rposition(|entry| {
            entry
                .terminals()
                .any(|terminal| terminal.read(cx).id() == terminal_id)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, rc::Rc, time::Duration};

    use agent_client_protocol::{v1::schema as acp_v1, v2::schema as acp_v2};
    use gpui::{AppContext as _, Entity, TestAppContext};
    use project::{FakeFs, Project};
    use serde_json::{Value, json};
    use settings::SettingsStore;
    use util::{path_list::PathList, paths::PathStyle};

    use super::words_in_refusal;
    use crate::{
        AcpThread, AgentConnection as _, AgentThreadEntry, AuthorizationKind, PermissionOptions,
        SelectedPermissionOutcome, StubAgentConnection, TerminalProviderEvent, ToolCallContent,
    };

    const REFUSED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file).";

    fn stopped_text() -> String {
        format!(
            "{REFUSED} STOP what you are doing and wait for the user to tell you how to proceed. Correction to the text above: this call was stopped while running, not refused before it ran."
        )
    }

    async fn new_thread(cx: &mut TestAppContext) -> Entity<AcpThread> {
        cx.update(|cx| {
            let mut settings_store = SettingsStore::test(cx);
            settings_store.register_setting::<feature_flags::FeatureFlagsSettings>();
            cx.set_global(settings_store);
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        cx.update(|cx| {
            Rc::new(StubAgentConnection::new()).new_session(
                project,
                PathList::new(&[Path::new("/test")]),
                cx,
            )
        })
        .await
        .expect("a session")
    }

    fn update(thread: &Entity<AcpThread>, update: Value, cx: &mut TestAppContext) {
        let update = serde_json::from_value(update).expect("an update of a session");
        thread
            .update(cx, |thread, cx| thread.handle_session_update(update, cx))
            .expect("the update applies");
    }

    fn user_message(text: &str) -> Value {
        json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": text },
        })
    }

    fn stops(thread: &Entity<AcpThread>, cx: &TestAppContext) -> Vec<usize> {
        thread.read_with(cx, |thread, _| {
            (0..thread.entries().len())
                .filter(|index| thread.is_stopped_after(*index))
                .collect()
        })
    }

    #[test]
    fn only_the_text_for_the_model_is_a_refusal() {
        assert_eq!(words_in_refusal(&stopped_text()), Some(""));
        assert_eq!(
            words_in_refusal(&format!("```\n{}\n```", stopped_text())),
            Some("")
        );
        assert_eq!(
            words_in_refusal(&format!(
                "{REFUSED} To tell you how to proceed, the user said:\nUse the other file"
            )),
            Some("Use the other file")
        );
        assert_eq!(
            words_in_refusal("[Request interrupted by user for tool use]"),
            Some("")
        );
        assert_eq!(words_in_refusal("Exit code 1\nno such file"), None);
        assert_eq!(
            words_in_refusal(&format!("The log says: {}", stopped_text())),
            None
        );
    }

    #[gpui::test]
    async fn an_interruption_in_the_history_is_no_message_of_the_user(cx: &mut TestAppContext) {
        let thread = new_thread(cx).await;
        update(&thread, user_message("Run the tests"), cx);
        update(
            &thread,
            user_message("[Request interrupted by user for tool use]"),
            cx,
        );
        update(&thread, user_message("Run them again"), cx);
        update(
            &thread,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Running" },
            }),
            cx,
        );
        update(&thread, user_message("[Request interrupted by user]"), cx);
        update(
            &thread,
            user_message("Why do I read [Request interrupted by user]?"),
            cx,
        );

        assert_eq!(stops(&thread, cx), [0, 2]);
        thread.read_with(cx, |thread, cx| {
            let messages = thread
                .entries()
                .iter()
                .filter_map(|entry| entry.user_message())
                .map(|message| message.content.to_markdown(cx).trim().to_owned())
                .collect::<Vec<_>>();
            assert_eq!(
                messages,
                [
                    "Run the tests",
                    "Run them again",
                    "Why do I read [Request interrupted by user]?",
                ]
            );
        });
    }

    #[gpui::test]
    async fn a_refused_edit_keeps_its_difference(cx: &mut TestAppContext) {
        let thread = new_thread(cx).await;
        for id in ["refused", "answered", "finished"] {
            update(
                &thread,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": id,
                    "title": "Write hello.txt",
                    "kind": "edit",
                    "status": "pending",
                    "content": [{
                        "type": "diff",
                        "path": "/test/hello.txt",
                        "oldText": null,
                        "newText": "hi",
                    }],
                }),
                cx,
            );
        }
        let result = |id: &str, status: &str, text: &str| {
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": status,
                "rawOutput": text,
                "content": [{
                    "type": "content",
                    "content": { "type": "text", "text": format!("```\n{text}\n```") },
                }],
            })
        };
        update(&thread, result("refused", "failed", &stopped_text()), cx);
        update(
            &thread,
            result(
                "answered",
                "failed",
                &format!("{REFUSED} To tell you how to proceed, the user said:\nNot this one"),
            ),
            cx,
        );
        update(
            &thread,
            result("finished", "completed", &stopped_text()),
            cx,
        );

        assert_eq!(stops(&thread, cx), [0, 1]);
        thread.read_with(cx, |thread, cx| {
            let contents = thread
                .entries()
                .iter()
                .map(|entry| match entry {
                    AgentThreadEntry::ToolCall(call) => call.content(),
                    _ => panic!("only tool calls were reported"),
                })
                .collect::<Vec<_>>();
            assert!(matches!(contents[0], [ToolCallContent::LegacyDiff { .. }]));
            assert_eq!(contents[1].len(), 1);
            assert_eq!(contents[1][0].to_markdown(cx).trim(), "Not this one");
            assert!(contents[2][0].to_markdown(cx).contains("doesn't want"));
        });
    }

    fn run_command(
        thread: &Entity<AcpThread>,
        id: &str,
        output: &str,
        exit_code: Option<u32>,
        cx: &mut TestAppContext,
    ) -> String {
        create_terminal(thread, id, cx);
        thread.update(cx, |thread, cx| {
            let terminal_id = acp_v1::TerminalId::new(id.to_owned());
            thread.on_terminal_provider_event(
                TerminalProviderEvent::Output {
                    terminal_id: terminal_id.clone(),
                    data: output.as_bytes().to_vec(),
                },
                cx,
            );
            thread.on_terminal_provider_event(
                TerminalProviderEvent::Exit {
                    terminal_id,
                    status: acp_v1::TerminalExitStatus::new().exit_code(exit_code),
                },
                cx,
            );
        });
        cx.run_until_parked();
        thread.read_with(cx, |thread, cx| {
            let terminal = thread
                .terminal(acp_v2::TerminalId::new(id.to_owned()))
                .expect("the terminal of the command");
            terminal.read(cx).current_output(cx).output
        })
    }

    fn create_terminal(thread: &Entity<AcpThread>, id: &str, cx: &mut TestAppContext) {
        let terminal = cx.new(|cx| {
            ::terminal::TerminalBuilder::new_display_only(
                ::terminal::terminal_settings::CursorShape::default(),
                ::terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .subscribe(cx)
        });
        thread.update(cx, |thread, cx| {
            thread.on_terminal_provider_event(
                TerminalProviderEvent::Created {
                    terminal_id: acp_v1::TerminalId::new(id.to_owned()),
                    label: "ping".into(),
                    cwd: None,
                    output_byte_limit: None,
                    terminal,
                },
                cx,
            );
        });
        update(
            thread,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "title": "ping",
                "kind": "execute",
                "status": "pending",
                "content": [{ "type": "terminal", "terminalId": id }],
            }),
            cx,
        );
    }

    #[gpui::test]
    async fn a_stopped_command_does_not_show_the_text_for_the_model(cx: &mut TestAppContext) {
        let thread = new_thread(cx).await;

        let stopped = run_command(&thread, "stopped", &stopped_text(), None, cx);
        assert_eq!(stopped.trim(), "");
        let printed = run_command(&thread, "printed", &stopped_text(), Some(0), cx);
        assert!(printed.contains("doesn't want to proceed"), "{printed}");
        let failed = run_command(&thread, "failed", "no such file", None, cx);
        assert!(failed.contains("no such file"), "{failed}");

        assert_eq!(stops(&thread, cx), [0]);
    }

    #[gpui::test]
    async fn a_turn_that_the_user_stops_ends_with_a_stop(cx: &mut TestAppContext) {
        let thread = new_thread(cx).await;
        let turn = thread.update(cx, |thread, cx| thread.send_raw("Count to a million", cx));
        cx.run_until_parked();
        assert!(stops(&thread, cx).is_empty());

        thread
            .update(cx, |thread, cx| thread.cancel(cx))
            .await
            .expect("the turn stops");
        turn.await.expect("a stopped turn is no error");
        assert_eq!(stops(&thread, cx), [0]);
    }

    #[gpui::test]
    async fn the_clock_of_a_command_starts_with_the_answer(cx: &mut TestAppContext) {
        let thread = new_thread(cx).await;
        create_terminal(&thread, "command", cx);
        let started_at = |cx: &TestAppContext| {
            thread.read_with(cx, |thread, cx| {
                thread
                    .terminal(acp_v2::TerminalId::new("command"))
                    .expect("the terminal of the command")
                    .read(cx)
                    .started_at()
            })
        };
        let announced_at = started_at(cx);
        let answer = thread
            .update(cx, |thread, cx| {
                thread.request_tool_call_authorization(
                    acp_v1::ToolCallUpdate::new("command", acp_v1::ToolCallUpdateFields::new()),
                    PermissionOptions::Flat(vec![acp_v2::PermissionOption::new(
                        "allow",
                        "Allow",
                        acp_v2::PermissionOptionKind::AllowOnce,
                    )]),
                    AuthorizationKind::PermissionGrant,
                    cx,
                )
            })
            .expect("the agent asks");
        std::thread::sleep(Duration::from_millis(20));
        thread.update(cx, |thread, cx| {
            thread.authorize_tool_call(
                acp_v2::ToolCallId::new("command"),
                SelectedPermissionOutcome::new(
                    acp_v2::PermissionOptionId::new("allow"),
                    acp_v2::PermissionOptionKind::AllowOnce,
                ),
                cx,
            );
        });
        answer.await;

        assert!(started_at(cx) >= announced_at + Duration::from_millis(20));
    }
}
