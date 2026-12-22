//! The review of a session: its changes since it began, and the comments that go to its agent.

use agent_ui::{AgentPanel, SessionConversation, TextDelivery};
use editor::{Editor, SplittableEditor, actions::SendReviewToAgent};
use gpui::{App, Context, Entity, TaskExt as _, Window};
use workspace::Workspace;
use zed_actions::feather_sessions::{AddReviewComment, ReviewSession};

use crate::{
    review_message::review_message,
    session::{conversation_of, message_toast, open_session, show_message},
};

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ReviewSession, window, cx| {
        let Some(session) = open_session(workspace, cx) else {
            show_not_a_session(workspace, cx);
            return;
        };
        git_ui::feather_review::open_session_review(
            workspace,
            session.repository,
            &session.part.base_sha,
            window,
            cx,
        );
    });
    workspace.register_action(|workspace, _: &AddReviewComment, window, cx| {
        let is_open = review_editor(workspace, cx).is_some_and(|editor| {
            editor.update(cx, |editor, cx| {
                editor.add_review_comment_at_selection(window, cx)
            })
        });
        if !is_open {
            refuse(
                workspace,
                "Open a diff first. Comments belong to the lines of a diff.",
                cx,
            );
        }
    });
    workspace.register_action(send_review);
}

pub fn show_not_a_session(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    refuse(
        workspace,
        "This project is not the worktree of a session. Start one with New Session.",
        cx,
    );
}

/// The editor of the diff in front.
fn review_editor(workspace: &Workspace, cx: &App) -> Option<Entity<Editor>> {
    let diff = workspace.active_item(cx)?.act_as::<SplittableEditor>(cx)?;
    Some(diff.read(cx).rhs_editor().clone())
}

fn refuse(workspace: &mut Workspace, message: &'static str, cx: &mut Context<Workspace>) {
    let toast = message_toast(message, true, cx);
    workspace.toggle_status_toast(toast, cx);
}

fn send_review(
    workspace: &mut Workspace,
    _: &SendReviewToAgent,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = review_editor(workspace, cx) else {
        return refuse(workspace, "Open the diff with your comments first.", cx);
    };
    let mut comments = editor.read(cx).review_comments(cx);
    comments.retain(|comment| !comment.is_sent);
    let Some(message) = review_message(&comments) else {
        return refuse(workspace, "There are no comments to send.", cx);
    };
    let Some(panel) = workspace.panel::<AgentPanel>(cx) else {
        return refuse(
            workspace,
            "The agent panel is turned off. Turn on AI features in the settings first.",
            cx,
        );
    };

    let conversation =
        open_session(workspace, cx).and_then(|session| conversation_of(&session.record));
    if matches!(conversation, Some(SessionConversation::Terminal(_))) {
        // The user presses Enter there.
        workspace.focus_panel::<AgentPanel>(window, cx);
    } else {
        workspace.reveal_panel::<AgentPanel>(window, cx);
    }
    let delivery = panel.update(cx, |panel, cx| {
        panel.send_to_conversation(conversation, message, window, cx)
    });
    cx.spawn_in(window, async move |_, cx| {
        let delivery = delivery.await;
        cx.update(|window, cx| match delivery {
            Ok(delivery) => {
                editor.update(cx, |editor, cx| {
                    editor.mark_review_comments_sent(&comments, cx);
                });
                let message = match delivery {
                    TextDelivery::Sent => "The review was sent to the agent.",
                    TextDelivery::Queued => {
                        "The agent is busy and gets the review after its current turn."
                    }
                    TextDelivery::Inserted => {
                        "The review is in the terminal. Press Enter there to send it."
                    }
                };
                show_message(message, false, window, cx);
            }
            // The comments stay, so that they can be sent again.
            Err(error) => {
                show_message(
                    format!("The review was not sent. {error:#}"),
                    true,
                    window,
                    cx,
                );
            }
        })
    })
    .detach_and_log_err(cx);
}
