//! Starts requests from an editor, and opens the window that shows them.

use crate::{
    document::HttpDocument,
    response_panel::HttpClientPanel,
    show_notice,
    store::{HttpStore, SendRequest},
};
use feather_http::Selection;
use gpui::{App, Context, Entity, SharedString, Window};
use language::{Anchor, ToOffset as _};
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

pub const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather sends nothing from it. Trust it first.";

/// Runs what stands at a place of the document.
pub fn run_at(
    document: &Entity<HttpDocument>,
    position: Anchor,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(buffer) = document.read(cx).buffer() else {
        return;
    };
    let offset = position.to_offset(buffer.read(cx));
    let selection = HttpDocument::selection_at(&buffer.read(cx).text(), offset);
    run_document(document, selection, window, cx);
}

pub fn run_document(
    document: &Entity<HttpDocument>,
    selection: Option<Selection>,
    window: &mut Window,
    cx: &mut App,
) {
    let request = selection.and_then(|selection| document.read(cx).send_request(selection, cx));
    let Some(store) = document.read(cx).store() else {
        return;
    };
    let workspace = store.read(cx).workspace().clone();
    workspace
        .update(cx, |workspace, cx| match request {
            Some(request) => send(workspace, &store, request, window, cx),
            None => show_notice(workspace, "This file has no request yet.", cx),
        })
        .log_err();
}

pub fn send(
    workspace: &mut Workspace,
    store: &Entity<HttpStore>,
    request: SendRequest,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = store.clone();
    // The answer shows in a tool window.
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        if store.update(cx, |store, cx| store.send(request, window, cx)) {
            workspace.open_panel::<HttpClientPanel>(window, cx);
        } else {
            ask_for_trust(workspace, cx);
        }
    });
}

struct TrustNotice;

/// Says why nothing was sent, with the way to the question about trust.
pub fn ask_for_trust(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let handle = cx.weak_entity();
    workspace.show_toast(
        Toast::new(NotificationId::unique::<TrustNotice>(), NOT_TRUSTED)
            .on_click("Trust…", move |window, cx| {
                open_trust_dialog(&handle, window, cx)
            }),
        cx,
    );
}

pub fn open_trust_dialog(
    workspace: &gpui::WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let workspace = workspace.clone();
    window.defer(cx, move |window, cx| {
        workspace
            .update(cx, |workspace, cx| {
                workspace.show_worktree_trust_security_modal(true, window, cx)
            })
            .log_err();
    });
}

/// Opens a file of the project or of the history.
pub fn open_file(
    workspace: &mut Workspace,
    path: std::path::PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    use workspace::{OpenOptions, OpenVisible, notifications::NotifyTaskExt as _};

    let handle = cx.weak_entity();
    workspace
        .open_abs_path(
            path,
            OpenOptions {
                visible: Some(OpenVisible::None),
                focus: Some(true),
                ..OpenOptions::default()
            },
            window,
            cx,
        )
        .detach_and_notify_err(handle, window, cx);
}

/// The name of a file for a sentence.
pub fn file_name(path: &std::path::Path) -> SharedString {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
        .into()
}
