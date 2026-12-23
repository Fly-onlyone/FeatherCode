//! The bar above a request file: its environment, the buttons that run it, and new requests.

use crate::{
    AddAuthConfiguration, AddPrivateVariable, AddPublicVariable, CancelRequests, ConvertCurl,
    ConvertCurlToRequest, CopyAsCurl, CreateRequestFromOpenApi, LoadGrpcServices,
    OpenEnvironmentFile, OpenPrivateEnvironmentFile, RunAllRequests, RunRequest, ShowCookies,
    ShowHistory,
    document::{HttpDocument, attach, document_of},
    new_request::{EXAMPLES, REQUESTS, insert_request},
};
use editor::Editor;
use gpui::{
    Action, Anchor, App, Context, Entity, EventEmitter, Focusable as _, Render, Subscription,
    WeakEntity, Window,
};
use ui::{ContextMenu, Divider, PopoverMenu, ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView, item::ItemHandle};

const NO_ENVIRONMENT: &str = "No Environment";

#[derive(Default)]
pub struct HttpToolbar {
    document: Option<WeakEntity<HttpDocument>>,
    editor: Option<WeakEntity<Editor>>,
    _subscriptions: Vec<Subscription>,
}

impl HttpToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn is_shown(&self) -> bool {
        self.document.is_some()
    }

    fn environments_menu(
        document: &WeakEntity<HttpDocument>,
        editor: &WeakEntity<Editor>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let document = document.upgrade()?;
        let editor = editor.upgrade()?;
        let store = document.read(cx).store()?;
        let path = document.read(cx).path().to_path_buf();
        let names = document.read(cx).environments().to_vec();
        let current = store.update(cx, |store, cx| store.environment(&path, cx));
        let focus_handle = editor.focus_handle(cx);
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let choose = |name: Option<String>| {
                let store = store.clone();
                let path = path.clone();
                move |_: &mut Window, cx: &mut App| {
                    store.update(cx, |store, cx| {
                        store.set_environment(&path, name.clone(), cx)
                    });
                }
            };
            let mut menu = menu.context(focus_handle).toggleable_entry(
                NO_ENVIRONMENT,
                current.is_none(),
                IconPosition::Start,
                None,
                choose(None),
            );
            for name in &names {
                menu = menu.toggleable_entry(
                    name.clone(),
                    current.as_ref() == Some(name),
                    IconPosition::Start,
                    None,
                    choose(Some(name.clone())),
                );
            }
            menu.separator()
                .action("Open Environment File", Box::new(OpenEnvironmentFile))
                .action(
                    "Open Private Environment File",
                    Box::new(OpenPrivateEnvironmentFile),
                )
        }))
    }

    /// "Add Request", in the order of JetBrains IDEs.
    fn requests_menu(
        document: &WeakEntity<HttpDocument>,
        editor: &WeakEntity<Editor>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let document = document.upgrade()?;
        let editor = editor.upgrade()?;
        let focus_handle = editor.focus_handle(cx);
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle);
            for (label, request) in REQUESTS {
                let document = document.downgrade();
                let editor = editor.downgrade();
                menu = menu.entry(*label, None, move |window, cx| {
                    if let (Some(document), Some(editor)) = (document.upgrade(), editor.upgrade()) {
                        insert_request(&document, &editor, request, window, cx);
                    }
                });
            }
            menu.separator()
                .action("Variable in Public File", Box::new(AddPublicVariable))
                .action("Variable in Private File", Box::new(AddPrivateVariable))
                .action("Auth Configuration", Box::new(AddAuthConfiguration))
        }))
    }

    fn examples_menu(
        document: &WeakEntity<HttpDocument>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let store = document.upgrade()?.read(cx).store()?;
        let workspace = store.read(cx).workspace().clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (label, content) in EXAMPLES {
                let workspace = workspace.clone();
                menu = menu.entry(*label, None, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            feather_templates::open_new_scratch(
                                workspace,
                                "http",
                                content.to_string(),
                                window,
                                cx,
                            )
                        })
                        .log_err();
                });
            }
            menu
        }))
    }

    fn more_menu(
        document: &WeakEntity<HttpDocument>,
        editor: &WeakEntity<Editor>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let has_grpc = document.upgrade()?.read(cx).has_grpc();
        let focus_handle = editor.upgrade()?.focus_handle(cx);
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            menu.context(focus_handle)
                .action("Run Request at Cursor", Box::new(RunRequest))
                .action("Stop", Box::new(CancelRequests))
                .separator()
                .action("Copy as cURL", Box::new(CopyAsCurl))
                .action(
                    "Create Request from OpenAPI…",
                    Box::new(CreateRequestFromOpenApi),
                )
                .action("Show Cookies", Box::new(ShowCookies))
                .when(has_grpc, |menu| {
                    menu.action(
                        "Ask the gRPC Server for Its Services",
                        Box::new(LoadGrpcServices),
                    )
                })
        }))
    }

    /// The actions look at the active tab, so the editor gets the focus first.
    fn dispatch(
        editor: &WeakEntity<Editor>,
        action: Box<dyn Action>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(editor) = editor.upgrade() {
            let focus_handle = editor.focus_handle(cx);
            window.focus(&focus_handle, cx);
            window.dispatch_action(action, cx);
        }
    }
}

impl EventEmitter<ToolbarItemEvent> for HttpToolbar {}

impl ToolbarItemView for HttpToolbar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        let editor = active_pane_item.and_then(|item| item.act_as::<Editor>(cx));
        // A new editor is shown before `observe_new` runs, and nothing asks for the place of the
        // bar again afterwards.
        if let Some(editor) = &editor {
            editor.update(cx, attach);
        }
        let document = editor
            .as_ref()
            .and_then(|editor| document_of(editor.read(cx)));
        self.editor = editor.map(|editor| editor.downgrade());
        self.document = document.as_ref().map(Entity::downgrade);
        self._subscriptions.clear();
        cx.notify();
        let Some(document) = document else {
            return ToolbarItemLocation::Hidden;
        };
        self._subscriptions
            .push(cx.observe(&document, |_, _, cx| cx.notify()));
        if let Some(store) = document.read(cx).store() {
            self._subscriptions
                .push(cx.observe(&store, |_, _, cx| cx.notify()));
        }
        ToolbarItemLocation::Secondary
    }
}

impl Render for HttpToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(weak_document), Some(editor)) = (self.document.clone(), self.editor.clone())
        else {
            return h_flex();
        };
        let Some(document) = weak_document.upgrade() else {
            return h_flex();
        };
        let Some(store) = document.read(cx).store() else {
            return h_flex();
        };
        let path = document.read(cx).path().to_path_buf();
        let environment = store.update(cx, |store, cx| store.environment(&path, cx));
        let document = document.read(cx);
        let is_running = store.read(cx).is_running();
        let has_requests = document.has_requests();
        let has_curl = document.curl().is_some();
        let error = document.environment_error().cloned();
        let is_missing = environment
            .as_ref()
            .is_some_and(|name| !document.environments().contains(name));

        let button = |id: &'static str,
                      icon: IconName,
                      color: Color,
                      label: &'static str,
                      action: Box<dyn Action>,
                      is_disabled: bool| {
            let editor = editor.clone();
            let shown_action = action.boxed_clone();
            ToolWindowHeader::button(id, icon)
                .icon_color(color)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(is_disabled)
                .tooltip(move |_, cx| Tooltip::for_action(label, shown_action.as_ref(), cx))
                .on_click(move |_, window, cx| {
                    Self::dispatch(&editor, action.boxed_clone(), window, cx)
                })
        };
        let environments = (weak_document.clone(), editor.clone());
        let requests = environments.clone();
        let more = environments.clone();
        let examples = weak_document;
        let text_button = |id: &'static str,
                           label: &'static str,
                           tooltip: &'static str,
                           action: Box<dyn Action>| {
            let editor = editor.clone();
            Button::new(id, label)
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .tooltip(Tooltip::text(tooltip))
                .on_click(move |_, window, cx| {
                    Self::dispatch(&editor, action.boxed_clone(), window, cx)
                })
        };
        h_flex()
            .w_full()
            .gap_1()
            .flex_wrap()
            .child(
                PopoverMenu::new("http-add-request")
                    .trigger_with_tooltip(
                        ToolWindowHeader::button("add-request", IconName::Plus)
                            .aria_label("Add Request")
                            .tab_index(0isize),
                        Tooltip::text("Add Request"),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        Self::requests_menu(&requests.0, &requests.1, window, cx)
                    }),
            )
            .child(button(
                "request-history",
                IconName::HistoryRerun,
                Color::Default,
                "Show HTTP Requests History",
                ShowHistory.boxed_clone(),
                false,
            ))
            .child(
                PopoverMenu::new("http-examples")
                    .trigger_with_tooltip(
                        Button::new("http-examples-button", "Examples")
                            .label_size(LabelSize::Small)
                            .tab_index(0isize),
                        Tooltip::text("Open Examples in a Scratch File"),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| Self::examples_menu(&examples, window, cx)),
            )
            .child(text_button(
                "convert-curl",
                "Convert cURL",
                "Convert cURL to HTTP Request",
                if has_curl {
                    ConvertCurl.boxed_clone()
                } else {
                    ConvertCurlToRequest.boxed_clone()
                },
            ))
            .child(button(
                "run-all-requests",
                IconName::FastForward,
                Color::Success,
                "Run All Requests in File",
                RunAllRequests.boxed_clone(),
                !has_requests,
            ))
            .when(is_running, |this| {
                this.child(button(
                    "cancel-requests",
                    IconName::Stop,
                    Color::Error,
                    "Cancel",
                    CancelRequests.boxed_clone(),
                    false,
                ))
            })
            .child(Divider::vertical())
            .child(
                Label::new("Run with:")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                PopoverMenu::new("http-environments")
                    .trigger_with_tooltip(
                        Button::new(
                            "http-environment",
                            environment.map_or_else(|| NO_ENVIRONMENT.into(), SharedString::from),
                        )
                        .style(ButtonStyle::Outlined)
                        .label_size(LabelSize::Small)
                        .color(if is_missing || error.is_some() {
                            Color::Warning
                        } else {
                            Color::Default
                        })
                        .end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .tab_index(0isize),
                        Tooltip::text(match error {
                            Some(error) => error,
                            None if is_missing => {
                                "The environment files of this request do not have this environment"
                                    .into()
                            }
                            None => "The environment with the values of the variables".into(),
                        }),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        Self::environments_menu(&environments.0, &environments.1, window, cx)
                    }),
            )
            .child(
                PopoverMenu::new("http-more")
                    .trigger_with_tooltip(
                        ToolWindowHeader::button("more-http-actions", IconName::Ellipsis)
                            .aria_label("More")
                            .tab_index(0isize),
                        Tooltip::text("More"),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| Self::more_menu(&more.0, &more.1, window, cx)),
            )
    }
}
