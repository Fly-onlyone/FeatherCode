//! The review of a session: its changes since it began, and the comments that go to its agent.

use agent_ui::{AgentPanel, SessionConversation, TextDelivery};
use editor::{Editor, ReviewComment, SplittableEditor, actions::SendReviewToAgent};
use git_ui::git_panel::GitPanel;
use gpui::{App, Context, Entity, TaskExt as _, Window};
use workspace::Workspace;
use zed_actions::feather_sessions::{AddReviewComment, ReviewSession};

use crate::{
    review_message::review_message,
    session::{NO_AGENT_PANEL, message_toast, show_message},
    session_changes::{ReviewKind, Target, open_review},
};

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ReviewSession, window, cx| {
        in_front(workspace, window, cx, |target, window, cx| {
            let session = target.conversation_or_current(cx);
            if session.is_none() {
                return show_message("Open or start a session first.", true, window, cx);
            }
            open_review(&target.owner, session, ReviewKind::SinceStart, window, cx);
        });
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

/// Does something with the session in front, once the action that asks for it is over: the project
/// of the session can be that of the workspace that is being updated now.
pub fn in_front(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    act: impl FnOnce(Target, &mut Window, &mut App) + 'static,
) {
    match Target::in_front(workspace, cx) {
        Some(mut target) => {
            // A side window can show the diff, and the session is in the main window.
            if target.owner == cx.entity()
                && let Some(main) = workspace.main_workspace()
            {
                target.owner = main;
            }
            workspace.show_in_main_window(window, cx, move |_, window, cx| {
                window.defer(cx, move |window, cx| act(target, window, cx));
            });
        }
        None => refuse(
            workspace,
            "The project of this session is not loaded yet.",
            cx,
        ),
    }
}

pub fn show_not_a_session(window: &mut Window, cx: &mut App) {
    show_message(
        "This session works in the project folder itself, so there is no worktree. Start one with \
         “In a New Worktree…”.",
        true,
        window,
        cx,
    );
}

/// Opens the page of the hosting service for a pull request from the branch of the project.
pub fn create_pull_request(owner: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let Some(panel) = owner.read(cx).panel::<GitPanel>(cx) else {
        return show_message("The Git window is not there.", true, window, cx);
    };
    panel.update(cx, |panel, cx| panel.create_pull_request(window, cx));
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
    in_front(workspace, window, cx, move |target, window, cx| {
        deliver_review(target, editor, comments, message, window, cx);
    });
}

fn deliver_review(
    target: Target,
    editor: Entity<Editor>,
    comments: Vec<ReviewComment>,
    message: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel) = target.owner.read(cx).panel::<AgentPanel>(cx) else {
        return show_message(NO_AGENT_PANEL, true, window, cx);
    };
    let conversation = target.conversation(cx);
    target.owner.update(cx, |owner, cx| {
        if matches!(conversation, Some(SessionConversation::Terminal(_))) {
            // The user presses Enter there.
            owner.focus_panel::<AgentPanel>(window, cx);
        } else {
            owner.reveal_panel::<AgentPanel>(window, cx);
        }
    });
    let delivery = panel.update(cx, |panel, cx| {
        panel.send_to_conversation(conversation, message, window, cx)
    });
    window
        .spawn(cx, async move |cx| {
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
