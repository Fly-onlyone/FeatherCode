//! The HTTP client: request files in the editor, and the window with the responses.
//!
//! Addresses, headers and bodies can hold secrets, so they are shown in this window and never go
//! into a log or a notification.

mod completion;
mod curl;
mod curl_dialog;
mod document;
mod env_edit;
mod format;
mod generate;
mod history;
mod http_settings;
mod interaction;
mod new_request;
mod openapi;
mod openapi_marks;
mod prompts;
mod response_panel;
mod response_view;
mod run;
mod semantics;
mod store;
#[cfg(test)]
mod tests;
mod toolbar;

use curl_dialog::CurlDialog;
use document::{HttpDocument, document_of};
use editor::Editor;
use feather_http::{NoInteraction, Selection, curl_to_request};
use gpui::{
    App, AppContext as _, AsyncWindowContext, ClipboardItem, Context, Entity, Menu, MenuItem,
    SharedString, TaskExt as _, WeakEntity, Window, actions,
};
use gpui_tokio::Tokio;
use language::ToOffset as _;
use new_request::EnvironmentAddition;
use std::path::PathBuf;
use workspace::{Toast, Workspace, notifications::NotificationId};

pub use response_panel::HttpClientPanel;
pub use toolbar::HttpToolbar;

use store::HttpStore;

actions!(
    feather_http,
    [
        /// Focuses the HTTP Client tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Sends the request at the cursor.
        RunRequest,
        /// Sends all requests of the file, one after another.
        RunAllRequests,
        /// Stops the requests that are on their way.
        CancelRequests,
        /// Sends the selected request again.
        RunAgain,
        /// Opens a new scratch file with a request.
        NewRequest,
        /// Opens the environment file, and makes one when there is none.
        OpenEnvironmentFile,
        /// Opens the environment file for secrets, and makes one when there is none.
        OpenPrivateEnvironmentFile,
        /// Opens the log of the requests that this project has sent.
        ShowHistory,
        /// Copies the request at the cursor as a cURL command.
        CopyAsCurl,
        /// Puts the cURL command of the clipboard into the file as a request.
        PasteCurl,
        /// Makes a request of the cURL command in the file.
        ConvertCurl,
        /// Asks the server of the gRPC request at the cursor for its services, for the completion.
        LoadGrpcServices,
        /// Writes the body of the response into a file.
        SaveResponse,
        /// Opens the response in an editor tab.
        OpenResponse,
        /// Copies the body of the response.
        CopyResponse,
        /// Goes to the next tab of the response.
        NextResponseTab,
        /// Goes to the previous tab of the response.
        PreviousResponseTab,
        /// Sends the typed message over the open stream.
        SendMessage,
        /// Removes the requests that ended from the list.
        ClearRequests,
        /// Adds a request to the request file, or opens a new scratch file with one.
        CreateRequest,
        /// Asks for a cURL command and makes a request of it.
        ConvertCurlToRequest,
        /// Creates a request for an endpoint of the OpenAPI description in the editor.
        CreateRequestFromOpenApi,
        /// Opens the file with the cookies that servers have set.
        ShowCookies,
        /// Adds a variable to the environment file.
        AddPublicVariable,
        /// Adds a variable to the environment file for secrets.
        AddPrivateVariable,
        /// Adds a sign-in configuration to the environment file.
        AddAuthConfiguration,
        /// Wraps the long lines of responses, or stops doing so.
        ToggleResponseWrap,
    ]
);

/// The entries under Tools in the main menu, in the order of JetBrains IDEs.
pub fn tools_menu() -> MenuItem {
    MenuItem::submenu(Menu::new("HTTP Client").items([
        MenuItem::action("Create Request in HTTP Client", CreateRequest),
        MenuItem::action("Convert cURL to HTTP Request", ConvertCurlToRequest),
        MenuItem::action("Show HTTP Requests History", ShowHistory),
        MenuItem::action("Show Cookies", ShowCookies),
    ]))
}

pub fn init(cx: &mut App) {
    document::init(cx);
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        let store = HttpStore::of_project(workspace.project(), cx);
        // The tool window is in the main window.
        if !workspace.is_side_window() {
            store.update(cx, |store, _| store.set_workspace(workspace.weak_handle()));
        }
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<HttpClientPanel>(window, cx) {
                workspace.close_panel::<HttpClientPanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &NewRequest, window, cx| {
            new_request::new_request(workspace, window, cx);
        });
        register_project_actions(workspace, &store);
        workspace.register_action({
            let store = store.clone();
            move |_, _: &CancelRequests, _, cx| {
                store.update(cx, |store, cx| store.cancel_all(cx));
            }
        });
        register_document_actions(workspace, &store);
    })
    .detach();
}

fn active_document(
    workspace: &Workspace,
    cx: &App,
) -> Option<(Entity<HttpDocument>, Entity<Editor>)> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    let document = document_of(editor.read(cx))?;
    Some((document, editor))
}

fn selection_at_cursor(
    document: &Entity<HttpDocument>,
    editor: &Entity<Editor>,
    cx: &mut App,
) -> Option<Selection> {
    let offset = new_request::cursor_offset(editor, cx);
    let text = document.read(cx).current_text(cx)?;
    HttpDocument::selection_at(&text, offset)
}

/// The folder whose history and cookies count: that of the file in the editor, or the first one
/// of the window. A window without a folder has the history of its scratch files.
fn history_root(workspace: &Workspace, store: &Entity<HttpStore>, cx: &App) -> PathBuf {
    let path = active_document(workspace, cx)
        .map(|(document, _)| document.read(cx).path().to_path_buf())
        .unwrap_or_else(|| paths::scratches_dir().join("generated-requests.http"));
    store.read(cx).root_of(&path, cx)
}

/// The actions that work whatever the active tab shows.
fn register_project_actions(workspace: &mut Workspace, store: &Entity<HttpStore>) {
    workspace.register_action({
        let store = store.clone();
        move |workspace, _: &ShowHistory, window, cx| {
            let root = history_root(workspace, &store, cx);
            new_request::show_history(workspace, root, window, cx);
        }
    });
    workspace.register_action({
        let store = store.clone();
        move |workspace, _: &ShowCookies, window, cx| {
            let root = history_root(workspace, &store, cx);
            new_request::show_cookies(workspace, root, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ConvertCurlToRequest, window, cx| {
        CurlDialog::open(workspace, window, cx);
    });
    workspace.register_action(|workspace, _: &CreateRequest, window, cx| {
        let target =
            active_document(workspace, cx).filter(|(_, editor)| !editor.read(cx).read_only(cx));
        match (target, new_request::REQUESTS.first()) {
            (Some((document, editor)), Some((_, request))) => {
                new_request::insert_request(&document, &editor, request, window, cx);
            }
            _ => new_request::new_request(workspace, window, cx),
        }
    });
    workspace.register_action(|workspace, _: &CreateRequestFromOpenApi, window, cx| {
        let editor = workspace
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx));
        let file = editor.as_ref().and_then(|editor| {
            let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
            Some(buffer.read(cx).text_snapshot())
        });
        let (Some(editor), Some(file)) = (editor, file) else {
            show_notice(workspace, "Open an OpenAPI description first.", cx);
            return;
        };
        let row = new_request::cursor_row(&editor, cx);
        openapi::choose_endpoint(workspace, file, row, window, cx);
    });
}

/// The actions that need a request file. Another tab leaves them to somebody else.
fn register_document_actions(workspace: &mut Workspace, store: &Entity<HttpStore>) {
    fn on_document<A: gpui::Action>(
        workspace: &mut Workspace,
        handler: impl Fn(
            &mut Workspace,
            Entity<HttpDocument>,
            Entity<Editor>,
            &mut Window,
            &mut Context<Workspace>,
        ) + 'static,
    ) {
        workspace.register_action(move |workspace, _: &A, window, cx| {
            match active_document(workspace, cx) {
                Some((document, editor)) => handler(workspace, document, editor, window, cx),
                None => cx.propagate(),
            }
        });
    }

    let run_store = store.clone();
    on_document::<RunRequest>(workspace, move |workspace, document, editor, window, cx| {
        let selection = selection_at_cursor(&document, &editor, cx);
        run_in(workspace, &run_store, &document, selection, window, cx);
    });
    let run_store = store.clone();
    on_document::<RunAllRequests>(workspace, move |workspace, document, _, window, cx| {
        let selection = document.read(cx).has_requests().then_some(Selection::All);
        run_in(workspace, &run_store, &document, selection, window, cx);
    });
    for is_private in [false, true] {
        let store = store.clone();
        let open = move |workspace: &mut Workspace,
                         document: Entity<HttpDocument>,
                         _: Entity<Editor>,
                         window: &mut Window,
                         cx: &mut Context<Workspace>| {
            let path = document.read(cx).path().to_path_buf();
            let root = store.read(cx).root_of(&path, cx);
            new_request::open_environment_file(workspace, path, root, is_private, window, cx);
        };
        if is_private {
            on_document::<OpenPrivateEnvironmentFile>(workspace, open);
        } else {
            on_document::<OpenEnvironmentFile>(workspace, open);
        }
    }
    let adding = |addition: EnvironmentAddition| {
        let store = store.clone();
        move |workspace: &mut Workspace,
              document: Entity<HttpDocument>,
              _: Entity<Editor>,
              window: &mut Window,
              cx: &mut Context<Workspace>| {
            let path = document.read(cx).path().to_path_buf();
            let root = store.read(cx).root_of(&path, cx);
            let chosen = store.update(cx, |store, cx| store.environment(&path, cx));
            let environment = chosen
                .or_else(|| document.read(cx).environments().first().cloned())
                .unwrap_or_else(|| "dev".to_string());
            new_request::add_to_environment(
                workspace,
                path,
                root,
                environment,
                addition,
                window,
                cx,
            );
        }
    };
    on_document::<AddPublicVariable>(workspace, adding(EnvironmentAddition::PublicVariable));
    on_document::<AddPrivateVariable>(workspace, adding(EnvironmentAddition::PrivateVariable));
    on_document::<AddAuthConfiguration>(workspace, adding(EnvironmentAddition::Authorization));
    on_document::<CopyAsCurl>(workspace, copy_as_curl);
    on_document::<PasteCurl>(workspace, paste_curl);
    on_document::<ConvertCurl>(workspace, convert_curl);
    on_document::<LoadGrpcServices>(workspace, load_grpc_services);
}

fn run_in(
    workspace: &mut Workspace,
    store: &Entity<HttpStore>,
    document: &Entity<HttpDocument>,
    selection: Option<Selection>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let request = selection.and_then(|selection| document.read(cx).send_request(selection, cx));
    match request {
        Some(request) => run::send(workspace, store, request, window, cx),
        None => show_notice(workspace, "This file has no request yet.", cx),
    }
}

fn copy_as_curl(
    workspace: &mut Workspace,
    document: Entity<HttpDocument>,
    editor: Entity<Editor>,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let selection = selection_at_cursor(&document, &editor, cx);
    let run = selection.and_then(|selection| {
        document.update(cx, |document, cx| document.run_request(selection, cx))
    });
    let (Some(run), Some(store)) = (run, document.read(cx).store()) else {
        show_notice(workspace, "There is no request at the cursor.", cx);
        return;
    };
    if !run.is_trusted {
        run::ask_for_trust(workspace, cx);
        return;
    }
    let session = store.update(cx, |store, cx| store.session(&run.file, cx));
    let command = cx.background_spawn(async move { session.to_curl(run) });
    cx.spawn(async move |workspace, cx| {
        let command = command.await;
        workspace.update(cx, |workspace, cx| match command {
            Ok(command) => {
                cx.write_to_clipboard(ClipboardItem::new_string(command));
                show_notice(
                    workspace,
                    "The request is on the clipboard as a cURL command, with the values of its variables.",
                    cx,
                );
            }
            Err(error) => show_notice(workspace, error.to_string(), cx),
        })
    })
    .detach_and_log_err(cx);
}

fn paste_curl(
    workspace: &mut Workspace,
    document: Entity<HttpDocument>,
    editor: Entity<Editor>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let command = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    if !curl::is_command(&command) {
        show_notice(workspace, "There is no cURL command on the clipboard.", cx);
        return;
    }
    match curl_to_request(command.trim()) {
        Ok(converted) => {
            new_request::insert_request(&document, &editor, &converted.request, window, cx);
            show_lost_options(workspace, &converted.notes, cx);
        }
        Err(error) => show_notice(workspace, error.to_string(), cx),
    }
}

fn convert_curl(
    workspace: &mut Workspace,
    document: Entity<HttpDocument>,
    editor: Entity<Editor>,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (Some(range), Some(buffer)) = (document.read(cx).curl(), document.read(cx).buffer()) else {
        show_notice(workspace, "There is no cURL command in this file.", cx);
        return;
    };
    if editor.read(cx).read_only(cx) {
        return;
    }
    let range = {
        let buffer = buffer.read(cx);
        range.start.to_offset(buffer)..range.end.to_offset(buffer)
    };
    let command: String = buffer.read(cx).text_for_range(range.clone()).collect();
    match curl_to_request(command.trim()) {
        Ok(converted) => {
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(range, converted.request.trim_end())], None, cx);
            });
            show_lost_options(workspace, &converted.notes, cx);
        }
        Err(error) => show_notice(workspace, error.to_string(), cx),
    }
}

fn show_lost_options(workspace: &mut Workspace, notes: &[String], cx: &mut Context<Workspace>) {
    if !notes.is_empty() {
        show_notice(workspace, notes.join("\n"), cx);
    }
}

fn load_grpc_services(
    workspace: &mut Workspace,
    document: Entity<HttpDocument>,
    editor: Entity<Editor>,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let selection = selection_at_cursor(&document, &editor, cx);
    let run = selection.and_then(|selection| {
        document.update(cx, |document, cx| document.run_request(selection, cx))
    });
    let (Some(run), Some(store)) = (run, document.read(cx).store()) else {
        show_notice(workspace, "There is no request at the cursor.", cx);
        return;
    };
    if !run.is_trusted {
        run::ask_for_trust(workspace, cx);
        return;
    }
    let session = store.update(cx, |store, cx| store.session(&run.file, cx));
    let loading = Tokio::spawn(cx, async move {
        session.server_services(run, &NoInteraction).await
    });
    let document = document.downgrade();
    cx.spawn(async move |workspace, cx| {
        let message = match loading.await {
            Ok(Ok(services)) => {
                let count = services.len();
                // The file was closed when this fails.
                document
                    .update(cx, |document, cx| {
                        document.set_server_services(services, cx)
                    })
                    .ok();
                format!("The server names {count} services. The completion knows them now.")
            }
            Ok(Err(error)) => error.to_string(),
            Err(error) => {
                log::warn!("asking a server for its services stopped: {error}");
                "The server was not asked for its services.".to_string()
            }
        };
        workspace.update(cx, |workspace, cx| show_notice(workspace, message, cx))
    })
    .detach_and_log_err(cx);
}

/// `Entity::update_in` also for an entity that no window has drawn yet. `None` when the window or
/// the entity is gone.
fn update_in<T: 'static, R>(
    entity: &WeakEntity<T>,
    cx: &mut AsyncWindowContext,
    update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
) -> Option<R> {
    let entity = entity.upgrade()?;
    cx.update(|window, cx| entity.update(cx, |this, cx| update(this, window, cx)))
        .ok()
}

struct HttpNotice;

/// For sentences without anything from a request or a response, because notifications are kept.
fn show_notice(
    workspace: &mut Workspace,
    message: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let message: SharedString = message.into();
    workspace.show_toast(
        Toast::new(NotificationId::unique::<HttpNotice>(), message.to_string()),
        cx,
    );
}
