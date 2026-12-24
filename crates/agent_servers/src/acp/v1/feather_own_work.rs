//! Learns from the adapter of Claude Code when Claude Code runs. ACP v1 tells only the end of the
//! turns that the client began, and Claude Code also begins turns itself, for example when a job is
//! due that it has planned.

use super::{super::ClientContext, AcpConnection, session_thread};
use crate::CLAUDE_AGENT_ID;
use agent_client_protocol::{JsonRpcNotification, v1::schema as acp, v2::schema as acp_v2};
use gpui::AsyncApp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use util::ResultExt as _;

const ADAPTER_NAME: &str = "claude-agent-acp";
const STATE_CHANGED: &str = "session_state_changed";

/// A message of the Agent SDK that the adapter hands on because `own_work_meta` asks for it.
#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "_claude/sdkMessage")]
#[serde(rename_all = "camelCase")]
pub(super) struct ClaudeMessage {
    session_id: String,
    message: Value,
}

impl ClaudeMessage {
    fn runs(&self) -> Option<bool> {
        if self.message.get("subtype")?.as_str()? != STATE_CHANGED {
            return None;
        }
        match self.message.get("state")?.as_str()? {
            "running" => Some(true),
            "idle" => Some(false),
            _ => None,
        }
    }
}

pub(super) fn handle_claude_message(
    notification: ClaudeMessage,
    cx: &mut AsyncApp,
    context: &ClientContext,
) {
    let Some(runs) = notification.runs() else {
        return;
    };
    let session_id = acp_v2::SessionId::new(notification.session_id);
    let Ok(thread) = session_thread(context, &session_id) else {
        return;
    };
    thread
        .update(cx, |thread, cx| thread.agent_reports_running(runs, cx))
        .log_err();
}

impl AcpConnection {
    /// Goes with the request that opens a session. `None` for every other agent.
    pub(super) fn own_work_meta(&self) -> Option<acp::Meta> {
        let is_claude =
            self.id.as_ref() == CLAUDE_AGENT_ID || self.telemetry_id.ends_with(ADAPTER_NAME);
        is_claude.then(|| {
            acp::Meta::from_iter([(
                "claudeCode".to_owned(),
                json!({
                    "emitRawSDKMessages": [{ "type": "system", "subtype": STATE_CHANGED }],
                }),
            )])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_state_of_the_session_counts() {
        let message = |message: Value| {
            serde_json::from_value::<ClaudeMessage>(json!({
                "sessionId": "one",
                "message": message,
            }))
            .unwrap()
            .runs()
        };
        let state = |state: &str| json!({ "type": "system", "subtype": "session_state_changed", "state": state });
        assert_eq!(message(state("running")), Some(true));
        assert_eq!(message(state("idle")), Some(false));
        assert_eq!(message(state("requires_action")), None);
        assert_eq!(
            message(json!({ "type": "system", "subtype": "init", "state": "running" })),
            None
        );
        assert_eq!(message(json!(null)), None);
    }
}
