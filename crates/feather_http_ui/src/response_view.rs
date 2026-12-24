//! One request with its response: the body, the headers, the tests, the messages of a stream and
//! what happened on the way.

use crate::{
    CopyResponse, NextResponseTab, OpenResponse, PreviousResponseTab, SaveResponse, SendMessage,
    ToggleResponseWrap,
    format::{BodyKind, break_long_lines, describe_size, status_line},
    history::{EarlierResponse, earlier_responses},
    http_settings::HttpClientSettings,
    run::{file_name, open_file},
    store::{EntryId, EntryState, HttpStore, RequestEntry, StoreEvent},
    update_in,
};
use anyhow::{Context as _, Result};
use editor::Editor;
use feather_http::{
    CertificateCheck, Exchange, Place, Response, StreamContent, StreamDirection, StreamMessage,
};
use feather_templates::scratch::create_scratch;
use git_ui_core::file_diff_view::FileDiffView;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, Image, ObjectFit, Render, ScrollHandle, ScrollStrategy, SharedString,
    StyledImage as _, Subscription, Task, TaskExt as _, UniformListScrollHandle, WeakEntity,
    Window, img, uniform_list,
};
use gpui_tokio::Tokio;
use language::{Bias, LanguageRegistry, language_settings::SoftWrap};
use menu::{SelectNext, SelectPrevious};
use search::{BufferSearchBar, buffer_search::Deploy};
use settings::Settings as _;
use std::{ops::Range, path::Path, sync::Arc, time::Duration};
use ui::{
    Banner, Chip, ContextMenu, Metrics, PopoverMenu, Tab, TabBar, ToolWindowHeader, Tooltip,
    WithScrollbar as _, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    ToolbarItemView as _, Workspace, item::ItemHandle, notifications::NotifyTaskExt as _,
};

const PROBE_LENGTH: u64 = 4096;
/// The part of a large body that the editor gets.
const SHOWN_LIMIT: u64 = 4 * 1024 * 1024;
const IMAGE_LIMIT: u64 = 32 * 1024 * 1024;
const COPY_LIMIT: u64 = 64 * 1024 * 1024;
const SHOWN_LINE: usize = 300;
/// How much of one message the editor gets.
const SHOWN_MESSAGE: usize = 1024 * 1024;
const MOST_NOTES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseTab {
    Response,
    Messages,
    Headers,
    Tests,
    Log,
    Details,
}

impl ResponseTab {
    const ALL: [Self; 6] = [
        Self::Messages,
        Self::Response,
        Self::Headers,
        Self::Tests,
        Self::Log,
        Self::Details,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Response => "Response",
            Self::Messages => "Messages",
            Self::Headers => "Headers",
            Self::Tests => "Tests",
            Self::Log => "Log",
            Self::Details => "Details",
        }
    }
}

/// What the tab with the body shows.
enum Content {
    Text,
    Image(Arc<Image>),
    /// A sentence in the place of a body.
    Sentence(SharedString),
}

/// The body as it was read for the view.
struct ShownBody {
    kind: BodyKind,
    text: String,
    image: Option<Arc<Image>>,
    note: Option<String>,
    is_formatted: bool,
    is_highlighted: bool,
}

pub struct ResponseView {
    entry: EntryId,
    store: Entity<HttpStore>,
    workspace: WeakEntity<Workspace>,
    languages: Arc<LanguageRegistry>,
    focus_handle: FocusHandle,
    tab: ResponseTab,
    is_raw: bool,
    /// Every tab with text uses it, so that all of them can be searched and copied.
    editor: Entity<Editor>,
    search_bar: Entity<BufferSearchBar>,
    content: Content,
    body: Option<ShownBody>,
    /// How much of a body that is still arriving the editor has.
    shown_preview: usize,
    /// What happened to the last button.
    message: Option<(Severity, SharedString)>,
    messages_scroll: UniformListScrollHandle,
    tests_scroll: ScrollHandle,
    selected_message: Option<usize>,
    message_input: Entity<Editor>,
    earlier: Vec<EarlierResponse>,
    load: Task<()>,
    language_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ResponseView {
    pub fn new(
        entry: EntryId,
        store: Entity<HttpStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let wraps = store.read(cx).wraps_responses;
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_show_git_diff_gutter(false, cx);
            editor.set_show_breakpoints(false, cx);
            editor.set_show_bookmarks(false, cx);
            editor.set_show_runnables(false, cx);
            editor.set_show_code_actions(false, cx);
            editor.set_soft_wrap_mode(wrap_mode(wraps), cx);
            editor.set_read_only(true);
            editor
        });
        let message_input = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 6, window, cx);
            editor.set_placeholder_text("Message", window, cx);
            editor
        });
        let search_bar = cx.new(|cx| BufferSearchBar::new(None, window, cx));
        let project = store.read(cx).project().clone();
        let subscriptions = vec![
            cx.subscribe_in(&store, window, move |this, _, event, window, cx| {
                if matches!(event, StoreEvent::EntryChanged(id) if *id == entry) {
                    this.follow_entry(window, cx);
                }
            }),
            cx.observe(&search_bar, |_, _, cx| cx.notify()),
        ];
        cx.on_release(|this, cx| {
            if let Content::Image(image) = &this.content {
                image.clone().remove_asset(cx);
            }
        })
        .detach();
        let mut this = Self {
            entry,
            workspace: store.read(cx).workspace().clone(),
            languages: project.read(cx).languages().clone(),
            store,
            focus_handle: cx.focus_handle(),
            tab: ResponseTab::Response,
            is_raw: false,
            editor,
            search_bar,
            content: Content::Sentence("Waiting for the server…".into()),
            body: None,
            shown_preview: 0,
            message: None,
            messages_scroll: UniformListScrollHandle::new(),
            tests_scroll: ScrollHandle::new(),
            selected_message: None,
            message_input,
            earlier: Vec::new(),
            load: Task::ready(()),
            language_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.follow_entry(window, cx);
        this
    }

    fn toggle_wrap(&mut self, _: &ToggleResponseWrap, _: &mut Window, cx: &mut Context<Self>) {
        let wraps = self.store.update(cx, |store, _| {
            store.wraps_responses = !store.wraps_responses;
            store.wraps_responses
        });
        self.editor.update(cx, |editor, cx| {
            editor.set_soft_wrap_mode(wrap_mode(wraps), cx)
        });
        cx.notify();
    }

    fn with_entry<R>(&self, cx: &App, read: impl FnOnce(&RequestEntry) -> R) -> Option<R> {
        self.store.read(cx).entry(self.entry).map(read)
    }

    fn response(&self, cx: &App) -> Option<Arc<Response>> {
        self.with_entry(cx, |entry| {
            entry.result.as_ref()?.response.as_ref().ok().cloned()
        })
        .flatten()
    }

    fn tabs(&self, cx: &App) -> Vec<ResponseTab> {
        let (is_stream, has_tests, has_log, has_head) = self
            .with_entry(cx, |entry| {
                let scripts = entry.result.as_ref().map(|result| &result.scripts);
                (
                    entry.is_stream()
                        || entry.result.as_ref().is_some_and(|result| {
                            result
                                .response
                                .as_ref()
                                .is_ok_and(|response| response.conversation().is_some())
                        }),
                    scripts.is_some_and(|scripts| !scripts.tests.is_empty()),
                    scripts.is_some_and(|scripts| !scripts.log.is_empty()),
                    entry
                        .result
                        .as_ref()
                        .is_some_and(|result| result.response.is_ok()),
                )
            })
            .unwrap_or_default();
        ResponseTab::ALL
            .into_iter()
            .filter(|tab| match tab {
                ResponseTab::Messages => is_stream,
                ResponseTab::Response => true,
                ResponseTab::Headers | ResponseTab::Details => has_head,
                ResponseTab::Tests => has_tests,
                ResponseTab::Log => has_log,
            })
            .collect()
    }

    #[cfg(test)]
    pub fn tab(&self) -> ResponseTab {
        self.tab
    }

    pub fn show_tab(&mut self, tab: ResponseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.selected_message = None;
        self.show_text_of_tab(window, cx);
        cx.notify();
    }

    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.tabs(cx);
        let Some(current) = tabs.iter().position(|tab| *tab == self.tab) else {
            return;
        };
        let step = if forward { 1 } else { tabs.len() - 1 };
        if let Some(tab) = tabs.get((current + step) % tabs.len()) {
            self.show_tab(*tab, window, cx);
        }
    }

    /// Takes over what changed in the entry.
    fn follow_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((state, is_stream, message_count)) = self.with_entry(cx, |entry| {
            (entry.state, entry.is_stream(), entry.messages.len())
        }) else {
            return;
        };
        match state {
            EntryState::Running => {
                if is_stream && self.tab == ResponseTab::Response && self.body.is_none() {
                    self.tab = ResponseTab::Messages;
                }
                if is_stream && self.selected_message.is_none() && message_count > 0 {
                    self.messages_scroll
                        .scroll_to_item(message_count - 1, ScrollStrategy::Bottom);
                }
                self.show_preview(window, cx);
            }
            EntryState::Cancelled => {
                if self.shown_preview == 0 {
                    self.content = Content::Sentence("The request was cancelled.".into());
                }
            }
            EntryState::Finished => {
                if self.body.is_none() {
                    self.load_body(window, cx);
                    self.find_earlier(cx);
                }
            }
        }
        cx.notify();
    }

    /// The start of a body that is still arriving, such as the output of a job.
    fn show_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != ResponseTab::Response {
            return;
        }
        let shown = self.shown_preview;
        let added = self
            .with_entry(cx, |entry| {
                let rest = entry.preview.get(shown..)?;
                let is_text = BodyKind::of(entry.mime_type.as_deref(), &entry.preview).is_text();
                if rest.is_empty() || !is_text {
                    return None;
                }
                // The last character can be on its way still.
                let end = match std::str::from_utf8(rest) {
                    Ok(_) => rest.len(),
                    Err(error) if error.error_len().is_none() => error.valid_up_to(),
                    Err(_) => rest.len(),
                };
                let text = String::from_utf8_lossy(&rest[..end]).replace("\r\n", "\n");
                Some((end, text))
            })
            .flatten();
        let Some((length, text)) = added else {
            return;
        };
        if shown == 0 {
            self.set_text(String::new(), window, cx);
        }
        self.shown_preview += length;
        self.content = Content::Text;
        let buffer = self.editor.read(cx).buffer().read(cx).as_singleton();
        if let Some(buffer) = buffer {
            buffer.update(cx, |buffer, cx| {
                let end = buffer.len();
                buffer.edit([(end..end, text)], None, cx);
                // The next text that the editor sets must not join this edit, which the editor
                // did not make.
                buffer.finalize_last_transaction();
            });
        }
    }

    fn set_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_read_only(false);
            editor.set_text(text, window, cx);
            editor.set_read_only(true);
            editor.move_to_beginning(&editor::actions::MoveToBeginning, window, cx);
        });
        self.set_language(None, cx);
    }

    fn set_language(&mut self, name: Option<&'static str>, cx: &mut Context<Self>) {
        let Some(buffer) = self.editor.read(cx).buffer().read(cx).as_singleton() else {
            return;
        };
        // Another text can be there before a language is.
        self.language_task = Task::ready(());
        let Some(name) = name else {
            buffer.update(cx, |buffer, cx| buffer.set_language(None, cx));
            return;
        };
        let languages = self.languages.clone();
        let buffer = buffer.downgrade();
        self.language_task = cx.spawn(async move |_, cx| {
            // XML and HTML come from extensions, and without them the text has no colours.
            if let Ok(language) = languages.language_for_name_or_extension(name).await {
                buffer
                    .update(cx, |buffer, cx| buffer.set_language(Some(language), cx))
                    .ok();
            }
        });
    }

    fn show_text_of_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab {
            ResponseTab::Response => {
                let shown = self
                    .body
                    .as_ref()
                    .map(|body| (body.text.clone(), body.kind, body.is_highlighted));
                if let Some((text, kind, is_highlighted)) = shown {
                    self.set_text(text, window, cx);
                    if is_highlighted {
                        self.set_language(kind.language(), cx);
                    }
                } else {
                    self.shown_preview = 0;
                    self.show_preview(window, cx);
                }
            }
            ResponseTab::Headers => {
                let text = self.response(cx).map(|response| headers_text(&response));
                self.set_text(text.unwrap_or_default(), window, cx);
            }
            ResponseTab::Details => {
                let text = self.response(cx).map(|response| details_text(&response));
                self.set_text(text.unwrap_or_default(), window, cx);
            }
            ResponseTab::Log => {
                let text = self.with_entry(cx, |entry| {
                    entry
                        .result
                        .as_ref()
                        .map(|result| result.scripts.log.join("\n"))
                });
                self.set_text(text.flatten().unwrap_or_default(), window, cx);
            }
            ResponseTab::Messages => {
                let message = self.selected_message.and_then(|index| {
                    self.with_entry(cx, |entry| entry.messages.get(index).map(message_text))
                        .flatten()
                });
                let text = message.unwrap_or_default();
                let is_json = matches!(text.trim_start().chars().next(), Some('{' | '['));
                let formatted = if is_json && text.len() <= SHOWN_MESSAGE {
                    BodyKind::Json.formatted(&text)
                } else {
                    None
                };
                let is_highlighted = formatted.is_some();
                let mut text = formatted.unwrap_or(text);
                if text.len() > SHOWN_MESSAGE {
                    let end = text.floor_char_boundary(SHOWN_MESSAGE);
                    text.truncate(end);
                }
                let text = break_long_lines(&text).unwrap_or(text);
                self.set_text(text, window, cx);
                if is_highlighted {
                    self.set_language(Some("json"), cx);
                }
            }
            ResponseTab::Tests => {}
        }
    }

    /// Reads and lays out the body away from the window.
    fn load_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(response) = self.response(cx) else {
            self.content = Content::Sentence("There is no response.".into());
            return;
        };
        if response.body.is_empty() {
            self.content = Content::Sentence("The response has no body.".into());
            return;
        }
        let formatting_limit = HttpClientSettings::get_global(cx).formatting_limit;
        let is_raw = self.is_raw;
        let reading = Tokio::spawn(cx, async move {
            read_body(&response, formatting_limit, is_raw).await
        });
        self.load = cx.spawn_in(window, async move |this, cx| {
            let body = match reading.await {
                Ok(Ok(body)) => Ok(body),
                Ok(Err(error)) => Err(format!("The body can't be read ({error}).")),
                Err(error) => {
                    log::warn!("reading a response stopped: {error}");
                    Err("The body can't be read.".to_string())
                }
            };
            update_in(&this, cx, |this, window, cx| {
                match body {
                    Ok(body) => this.show_body(body, window, cx),
                    Err(error) => this.content = Content::Sentence(error.into()),
                }
                cx.notify();
            });
        });
    }

    fn show_body(&mut self, body: ShownBody, window: &mut Window, cx: &mut Context<Self>) {
        self.content = match (&body.image, body.kind.is_text()) {
            (Some(image), _) => Content::Image(image.clone()),
            (None, true) => Content::Text,
            (None, false) => Content::Sentence(body.text.clone().into()),
        };
        self.body = Some(body);
        if self.tab == ResponseTab::Response {
            self.show_text_of_tab(window, cx);
        }
    }

    fn toggle_raw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_raw = !self.is_raw;
        self.load_body(window, cx);
        cx.notify();
    }

    fn find_earlier(&mut self, cx: &mut Context<Self>) {
        let found = self.with_entry(cx, |entry| {
            let file = entry.result.as_ref()?.history_file.clone()?;
            Some((entry.file.clone(), file))
        });
        let Some((request_file, current)) = found.flatten() else {
            return;
        };
        let root = self.store.read(cx).root_of(&request_file, cx);
        let looking = cx.background_spawn(async move { earlier_responses(&root, &current) });
        cx.spawn(async move |this, cx| {
            let earlier = looking.await;
            // The view shows another request now when this fails.
            this.update(cx, |this, cx| {
                this.earlier = earlier;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // The buttons

    fn show_message(&mut self, severity: Severity, text: impl Into<SharedString>) {
        self.message = Some((severity, text.into()));
    }

    fn suggested_name(&self) -> String {
        let extension = self
            .body
            .as_ref()
            .map_or("txt", |body| body.kind.extension());
        format!("response.{extension}")
    }

    fn save(&mut self, _: &SaveResponse, window: &mut Window, cx: &mut Context<Self>) {
        let Some(response) = self.response(cx) else {
            return;
        };
        let directory = self
            .with_entry(cx, |entry| entry.file.clone())
            .and_then(|file| file.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let path = cx.prompt_for_new_path(&directory, Some(&self.suggested_name()));
        cx.spawn_in(window, async move |this, cx| {
            let path = match path.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(error)) => {
                    update_in(&this, cx, |this, _, cx| {
                        this.show_message(
                            Severity::Error,
                            format!("The file dialog did not open: {error:#}"),
                        );
                        cx.notify();
                    });
                    return;
                }
                // Nothing was chosen.
                Ok(Ok(None)) | Err(_) => return,
            };
            let name = file_name(&path);
            let written = cx
                .background_spawn(async move { write_body(&response, &path) })
                .await;
            update_in(&this, cx, |this, _, cx| {
                match written {
                    Ok(()) => this.show_message(Severity::Success, format!("Written to {name}.")),
                    Err(error) => this.show_message(
                        Severity::Error,
                        format!("{name} can't be written ({error})."),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The file of the history, where secrets are masked. A request without one gets a scratch
    /// file.
    fn open(&mut self, _: &OpenResponse, window: &mut Window, cx: &mut Context<Self>) {
        let Some(response) = self.response(cx) else {
            return;
        };
        let history_file = self
            .with_entry(cx, |entry| entry.result.as_ref()?.history_file.clone())
            .flatten();
        let workspace = self.workspace.clone();
        if let Some(path) = history_file {
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| open_file(workspace, path, window, cx))
                    .log_err();
            });
            return;
        }
        let extension = self
            .body
            .as_ref()
            .map_or("txt", |body| body.kind.extension());
        let fs = self.store.read(cx).project().read(cx).fs().clone();
        let reading = Tokio::spawn(cx, async move { response.text(SHOWN_LIMIT).await });
        let handle = workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let text = reading.await?.context("The body can't be read")?;
            let path = create_scratch(&fs, paths::scratches_dir(), extension, &text).await?;
            update_in(&workspace, cx, |workspace, window, cx| {
                open_file(workspace, path, window, cx)
            });
            anyhow::Ok(())
        })
        .detach_and_notify_err(handle, window, cx);
    }

    fn copy(&mut self, _: &CopyResponse, _: &mut Window, cx: &mut Context<Self>) {
        let Some(response) = self.response(cx) else {
            return;
        };
        if response.body.len() > COPY_LIMIT || !matches!(self.content, Content::Text) {
            self.show_message(
                Severity::Warning,
                "This body can't be copied as text. Save it as a file.",
            );
            cx.notify();
            return;
        }
        let reading = Tokio::spawn(cx, async move { response.text(COPY_LIMIT).await });
        cx.spawn(async move |this, cx| {
            let text = reading.await;
            // The view shows another request now when this fails.
            this.update(cx, |this, cx| {
                match text {
                    Ok(Ok(text)) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.show_message(Severity::Success, "The body is on the clipboard.");
                    }
                    Ok(Err(_)) | Err(_) => {
                        this.show_message(Severity::Error, "The body can't be read.")
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn send_message(&mut self, _: &SendMessage, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.message_input.read(cx).text(cx);
        let sent = self
            .with_entry(cx, |entry| {
                let handle = entry.handle.as_ref()?;
                Some(handle.send(text).map_err(|error| error.to_string()))
            })
            .flatten();
        match sent {
            Some(Ok(())) => {
                self.message = None;
                self.message_input
                    .update(cx, |editor, cx| editor.clear(window, cx));
            }
            Some(Err(error)) => self.show_message(Severity::Error, error),
            None => self.show_message(Severity::Warning, "The stream has ended."),
        }
        cx.notify();
    }

    fn deploy_search(&mut self, deploy: &Deploy, window: &mut Window, cx: &mut Context<Self>) {
        let has_text = match self.tab {
            ResponseTab::Response => matches!(self.content, Content::Text),
            ResponseTab::Messages => self.selected_message.is_some(),
            ResponseTab::Tests => false,
            ResponseTab::Headers | ResponseTab::Log | ResponseTab::Details => true,
        };
        if !has_text {
            return;
        }
        let editor = self.editor.clone();
        self.search_bar.update(cx, |search_bar, cx| {
            let item: &dyn ItemHandle = &editor;
            search_bar.set_active_pane_item(Some(item), window, cx);
            search_bar.deploy(deploy, None, window, cx);
        });
        cx.notify();
    }

    fn select_message(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_message = Some(index);
        self.messages_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        self.show_text_of_tab(window, cx);
        cx.notify();
    }

    fn step_message(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self
            .with_entry(cx, |entry| entry.messages.len())
            .unwrap_or(0);
        if self.tab != ResponseTab::Messages || count == 0 {
            cx.propagate();
            return;
        }
        let index = match (self.selected_message, forward) {
            (Some(index), true) => (index + 1).min(count - 1),
            (Some(index), false) => index.saturating_sub(1),
            (None, true) => 0,
            (None, false) => count - 1,
        };
        self.select_message(index, window, cx);
    }

    fn go_to(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let opened = workspace.update(cx, |workspace, cx| {
                workspace.open_abs_path(place.path, Default::default(), window, cx)
            });
            let Some(opened) = opened.log_err() else {
                return;
            };
            window
                .spawn(cx, async move |cx| {
                    let item = opened.await?;
                    cx.update(|window, cx| {
                        let Some(editor) = item.act_as::<Editor>(cx) else {
                            return;
                        };
                        editor.update(cx, |editor, cx| {
                            let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
                                return;
                            };
                            let point = {
                                let buffer = buffer.read(cx);
                                buffer.offset_to_point(
                                    buffer.clip_offset(place.range.start, Bias::Left),
                                )
                            };
                            editor.go_to_singleton_buffer_point(point, window, cx);
                        });
                    })
                })
                .detach_and_log_err(cx);
        });
    }

    fn compare(&self, earlier: &EarlierResponse, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self
            .with_entry(cx, |entry| entry.result.as_ref()?.history_file.clone())
            .flatten()
        else {
            return;
        };
        let workspace = self.workspace.clone();
        FileDiffView::open(
            earlier.path.clone(),
            current,
            None,
            workspace.clone(),
            window,
            cx,
        )
        .detach_and_notify_err(workspace, window, cx);
    }

    // Drawing

    fn render_head(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some((name, method, address, status, state, elapsed, size, certificate, has_result)) =
            self.with_entry(cx, |entry| {
                let response = entry
                    .result
                    .as_ref()
                    .and_then(|result| result.response.as_ref().ok());
                (
                    entry.name.clone(),
                    entry.method.clone(),
                    entry.address.clone(),
                    entry.status,
                    entry.state,
                    entry.elapsed(),
                    entry.received(),
                    response.map(|response| response.certificate()),
                    response.is_some(),
                )
            })
        else {
            return div().into_any_element();
        };
        let id = self.entry;
        let is_running = state == EntryState::Running;
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            ToolWindowHeader::button(id, icon)
                .aria_label(label)
                .tab_index(0isize)
        };
        let earlier = self.earlier.clone();
        let view = cx.weak_entity();
        h_flex()
            .w_full()
            .px(Metrics::get(cx).header_inset.rems())
            .py(Metrics::get(cx).panel_toolbar_inset_y.rems())
            .gap_2()
            .flex_wrap()
            .children(status.map(|status| {
                Chip::new(status_text(status))
                    .label_color(status_color(status))
                    .label_size(LabelSize::Small)
            }))
            .when(state == EntryState::Cancelled, |this| {
                this.child(Chip::new("Cancelled").label_size(LabelSize::Small))
            })
            .when(
                certificate == Some(CertificateCheck::Skipped),
                |this| {
                    this.child(
                        Chip::new("Certificate Not Checked")
                            .icon(IconName::LockOff)
                            .label_color(Color::Warning)
                            .label_size(LabelSize::Small)
                            .tooltip(Tooltip::text(
                                "The private environment file says \"verifyHostCertificate\": false, so somebody else could have answered.",
                            )),
                    )
                },
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_40()
                    .gap_2()
                    .child(Label::new(method).size(LabelSize::Small).flex_none())
                    .child(
                        Label::new(if address.is_empty() { name } else { address })
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    ),
            )
            .when(is_running, |this| {
                this.child(
                    Label::new(format!("{}, {}", describe_time(elapsed), describe_size(size)))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .flex_none(),
                )
            })
            .child(if is_running {
                button("cancel-request", IconName::Stop, "Cancel")
                    .icon_color(Color::Error)
                    .tooltip(|_, cx| Tooltip::for_action("Cancel", &crate::CancelRequests, cx))
                    .on_click({
                        let store = self.store.clone();
                        move |_, _, cx| {
                            store.update(cx, |store, cx| {
                                if let Some(run) = store.entry(id).map(|entry| entry.run) {
                                    store.cancel(run, cx);
                                }
                            })
                        }
                    })
            } else {
                button("run-request-again", IconName::Rerun, "Send Again")
                    .tooltip(|_, cx| Tooltip::for_action("Send Again", &crate::RunAgain, cx))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::RunAgain), cx)
                    })
            })
            .when(has_result, |this| {
                this.child(
                    button("copy-response", IconName::Copy, "Copy Body")
                        .tooltip(|_, cx| Tooltip::for_action("Copy Body", &CopyResponse, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.copy(&CopyResponse, window, cx)
                        })),
                )
                .child(
                    button("open-response", IconName::FileCode, "Open as File")
                        .tooltip(|_, cx| Tooltip::for_action("Open as File", &OpenResponse, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open(&OpenResponse, window, cx)
                        })),
                )
                .child(
                    button("save-response", IconName::Download, "Save As…")
                        .tooltip(|_, cx| Tooltip::for_action("Save As…", &SaveResponse, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save(&SaveResponse, window, cx)
                        })),
                )
            })
            .when(!earlier.is_empty(), |this| {
                this.child(
                    PopoverMenu::new("compare-response")
                        .trigger_with_tooltip(
                            button("compare-response-button", IconName::Diff, "Compare With…"),
                            Tooltip::text("Compare With an Earlier Response"),
                        )
                        .menu(move |window, cx| {
                            let earlier = earlier.clone();
                            let view = view.clone();
                            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                for response in earlier {
                                    let view = view.clone();
                                    menu = menu.entry(
                                        response.label.clone(),
                                        None,
                                        move |window, cx| {
                                            view.update(cx, |view, cx| {
                                                view.compare(&response, window, cx)
                                            })
                                            .log_err();
                                        },
                                    );
                                }
                                menu
                            }))
                        }),
                )
            })
            .into_any_element()
    }

    fn banner(severity: Severity, text: SharedString) -> Banner {
        Banner::new()
            .severity(severity)
            .wrap_content(true)
            .child(Label::new(text).size(LabelSize::Small))
    }

    fn render_banners(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut banners = Vec::new();
        let mut add = |severity, text: String, place: Option<Place>, cx: &mut Context<Self>| {
            let index = banners.len();
            let banner = Self::banner(severity, text.into()).when_some(place, |this, place| {
                this.action_slot(
                    Button::new(("go-to-problem", index), "Go to Line")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go_to(place.clone(), window, cx)
                        })),
                )
            });
            banners.push(banner.into_any_element());
        };
        let device_code = self
            .with_entry(cx, |entry| entry.device_code.clone())
            .flatten();
        type Problems = Vec<(Severity, String, Option<Place>)>;
        let problems: Problems = self
            .with_entry(cx, |entry| {
                let mut problems = Vec::new();
                let Some(result) = &entry.result else {
                    return problems;
                };
                match &result.response {
                    Err(failure) => problems.push((
                        Severity::Error,
                        failure.message.clone(),
                        failure.place.clone(),
                    )),
                    Ok(response) => {
                        if let Some(error) = &response.body_error {
                            problems.push((
                                Severity::Error,
                                format!("The body is not complete: {error}"),
                                None,
                            ));
                        }
                        if let Some(status) = response
                            .conversation()
                            .and_then(|conversation| conversation.grpc_status.as_ref())
                            .filter(|status| !status.is_ok())
                        {
                            problems.push((
                                Severity::Error,
                                format!("{}: {}", status.name(), status.message),
                                None,
                            ));
                        }
                    }
                }
                if let Some(error) = &result.scripts.error {
                    problems.push((
                        Severity::Error,
                        format!("The script failed: {error}"),
                        result.scripts.error_place.clone(),
                    ));
                }
                for note in result.notes.iter().take(MOST_NOTES) {
                    problems.push((Severity::Info, note.clone(), None));
                }
                if let Some(file) = &result.output_file {
                    problems.push((
                        Severity::Info,
                        format!("The response was written to {}.", file.display()),
                        None,
                    ));
                }
                problems
            })
            .unwrap_or_default();
        for (severity, text, place) in problems {
            add(severity, text, place, cx);
        }
        if let Some(code) = device_code {
            let url = code.verification_url.clone();
            let user_code = code.user_code.clone();
            banners.push(
                Self::banner(
                    Severity::Info,
                    format!(
                        "To sign in, open {} and enter the code {}.",
                        code.verification_url, code.user_code
                    )
                    .into(),
                )
                .action_slot(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("copy-device-code", "Copy Code")
                                .label_size(LabelSize::Small)
                                .tab_index(0isize)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        user_code.clone(),
                                    ))
                                }),
                        )
                        .child(
                            Button::new("open-device-page", "Open Page")
                                .label_size(LabelSize::Small)
                                .tab_index(0isize)
                                .on_click(move |_, window, cx| {
                                    let url = url.clone();
                                    window
                                        .spawn(cx, async move |cx| {
                                            if let Err(error) =
                                                crate::prompts::open_browser(&url, cx)
                                            {
                                                log::warn!("no page for the sign-in: {error}");
                                            }
                                        })
                                        .detach();
                                }),
                        ),
                )
                .into_any_element(),
            );
        }
        if let Some((severity, message)) = &self.message {
            banners.push(
                Self::banner(*severity, message.clone())
                    .action_slot(
                        IconButton::new("close-message", IconName::Close)
                            .icon_size(IconSize::Small)
                            .aria_label("Close")
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.message = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        banners
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let failed_tests = self
            .with_entry(cx, |entry| {
                let result = entry.result.as_ref()?;
                let tests = &result.scripts.tests;
                Some((
                    tests.iter().filter(|test| test.failure.is_some()).count(),
                    tests.len(),
                ))
            })
            .flatten();
        let can_format = self
            .body
            .as_ref()
            .is_some_and(|body| self.is_raw || body.is_formatted);
        let mut bar = TabBar::new("http-response-tabs");
        for tab in self.tabs(cx) {
            let label = match (tab, failed_tests) {
                (ResponseTab::Tests, Some((failed, _))) if failed > 0 => {
                    Label::new(format!("Tests ({failed} failed)")).color(Color::Error)
                }
                (ResponseTab::Tests, Some((_, count))) => {
                    Label::new(format!("Tests ({count} passed)")).color(Color::Success)
                }
                _ => Label::new(tab.name()),
            };
            bar = bar.child(
                Tab::new(tab.name())
                    .toggle_state(self.tab == tab)
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.show_tab(tab, window, cx)
                    })),
            );
        }
        let wraps = self.store.read(cx).wraps_responses;
        if !matches!(self.tab, ResponseTab::Tests) {
            bar = bar.end_child(
                ToolWindowHeader::button("wrap-response", IconName::TextWrap)
                    .aria_label("Wrap Lines")
                    .tab_index(0isize)
                    .toggle_state(wraps)
                    .tooltip(|_, cx| Tooltip::for_action("Wrap Lines", &ToggleResponseWrap, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_wrap(&ToggleResponseWrap, window, cx)
                    })),
            );
        }
        bar.when(can_format && self.tab == ResponseTab::Response, |this| {
            this.end_child(
                Button::new("raw-response", "Raw")
                    .label_size(LabelSize::Small)
                    .toggle_state(self.is_raw)
                    .tab_index(0isize)
                    .tooltip(Tooltip::text("Show the body as the server sent it"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_raw(window, cx))),
            )
        })
        .end_child(
            ToolWindowHeader::button("search-response", IconName::MagnifyingGlass)
                .aria_label("Find")
                .tab_index(0isize)
                .tooltip(|_, cx| Tooltip::for_action("Find", &Deploy::find(), cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.deploy_search(&Deploy::find(), window, cx)
                })),
        )
    }

    /// The line under a response that JetBrains IDEs write.
    pub fn status_line(&self, cx: &App) -> Option<String> {
        self.with_entry(cx, |entry| {
            (entry.state == EntryState::Finished).then(|| {
                entry
                    .status
                    .map(|status| status_line(status, entry.elapsed(), entry.received()))
            })
        })
        .flatten()
        .flatten()
    }

    fn render_editor(&self, cx: &App) -> AnyElement {
        let is_searching = !self.search_bar.read(cx).is_dismissed();
        v_flex()
            .size_full()
            .when(is_searching, |this| {
                this.child(
                    div()
                        .flex_none()
                        .w_full()
                        .px(Metrics::get(cx).panel_toolbar_inset_x.rems())
                        .py(Metrics::get(cx).panel_toolbar_inset_y.rems())
                        .border_b_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(self.search_bar.clone()),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(self.editor.clone()))
            .into_any_element()
    }

    fn render_content(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.tab {
            ResponseTab::Tests => self.render_tests(window, cx),
            ResponseTab::Messages => self.render_messages(window, cx),
            ResponseTab::Headers | ResponseTab::Details | ResponseTab::Log => {
                self.render_editor(cx)
            }
            ResponseTab::Response => {
                match &self.content {
                    Content::Text => v_flex()
                        .size_full()
                        .children(self.body.as_ref().and_then(|body| body.note.clone()).map(
                            |note| {
                                div()
                                    .px(Metrics::get(cx).header_inset.rems())
                                    .py_1p5()
                                    .flex_none()
                                    .child(
                                        Label::new(note)
                                            .size(LabelSize::Small)
                                            .color(Color::Warning),
                                    )
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(self.render_editor(cx)),
                        )
                        .into_any_element(),
                    Content::Image(image) => div()
                        .size_full()
                        .p_2()
                        .child(
                            img(image.clone())
                                .size_full()
                                .object_fit(ObjectFit::ScaleDown)
                                .with_fallback(|| {
                                    Label::new("The image can't be shown. Save it as a file.")
                                        .color(Color::Muted)
                                        .into_any_element()
                                }),
                        )
                        .into_any_element(),
                    Content::Sentence(sentence) => {
                        feather_shell::empty_state(sentence.clone()).into_any_element()
                    }
                }
            }
        }
    }

    fn render_tests(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tests = self
            .with_entry(cx, |entry| {
                entry
                    .result
                    .as_ref()
                    .map(|result| result.scripts.tests.clone())
            })
            .flatten()
            .unwrap_or_default();
        let rows =
            tests.into_iter().map(|test| {
                let (icon, color) = match &test.failure {
                    None => (IconName::Check, Color::Success),
                    Some(_) => (IconName::XCircle, Color::Error),
                };
                h_flex()
                    .flex_none()
                    .items_start()
                    .gap_2()
                    .child(Icon::new(icon).size(IconSize::Small).color(color))
                    .child(v_flex().min_w_0().child(Label::new(test.name)).children(
                        test.failure.map(|failure| {
                            Label::new(failure)
                                .size(LabelSize::Small)
                                .color(Color::Error)
                        }),
                    ))
            });
        div()
            .size_full()
            .child(
                v_flex()
                    .id("http-tests")
                    .size_full()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_2()
                    .gap(Metrics::get(cx).dialog_row_gap.rems())
                    .overflow_y_scroll()
                    .track_scroll(&self.tests_scroll)
                    .children(rows),
            )
            .vertical_scrollbar_for(&self.tests_scroll, window, cx)
            .into_any_element()
    }

    fn render_message_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let rows: Vec<(usize, StreamDirection, String, String)> = self
            .with_entry(cx, |entry| {
                range
                    .filter_map(|index| {
                        let message = entry.messages.get(index)?;
                        Some((
                            index,
                            message.direction,
                            message_time(message),
                            message_line(message),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.into_iter()
            .map(|(index, direction, time, line)| {
                let (icon, color, label) = match direction {
                    StreamDirection::Sent => (IconName::ArrowUp, Color::Accent, "Sent"),
                    StreamDirection::Received => (IconName::ArrowDown, Color::Success, "Received"),
                };
                let is_selected = self.selected_message == Some(index);
                h_flex()
                    .id(("http-message", index))
                    .w_full()
                    .min_h(Metrics::get(cx).row_height.rems())
                    .px(Metrics::get(cx).header_inset.rems())
                    .gap_2()
                    .when(is_selected, |this| {
                        this.bg(cx.theme().colors().ghost_element_selected)
                    })
                    .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
                    .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                    .child(
                        Label::new(time)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .flex_none(),
                    )
                    .child(
                        Label::new(line)
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    )
                    .aria_label(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_message(index, window, cx)
                    }))
                    .into_any_element()
            })
            .collect()
    }

    fn render_messages(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (count, left_out, is_open, can_send, is_grpc) = self
            .with_entry(cx, |entry| {
                let handle = entry.handle.as_ref();
                (
                    entry.messages.len(),
                    entry.messages_left_out,
                    handle.is_some_and(|handle| handle.is_open()),
                    handle.is_some_and(|handle| handle.can_send()),
                    entry.method == "GRPC",
                )
            })
            .unwrap_or_default();
        let list = uniform_list(
            "http-messages",
            count,
            cx.processor(|this, range: Range<usize>, _, cx| this.render_message_rows(range, cx)),
        )
        .size_full()
        .track_scroll(&self.messages_scroll);
        v_flex()
            .size_full()
            .when(left_out > 0, |this| {
                this.child(
                    div()
                        .px(Metrics::get(cx).header_inset.rems())
                        .py_1p5()
                        .flex_none()
                        .child(
                            Label::new(format!("{left_out} older messages are not shown."))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(list)
                            .vertical_scrollbar_for(&self.messages_scroll, window, cx),
                    )
                    .when(self.selected_message.is_some(), |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .border_l_1()
                                .border_color(cx.theme().colors().border_variant)
                                .child(self.render_editor(cx)),
                        )
                    }),
            )
            .when(is_open, |this| {
                let is_focused = self.message_input.focus_handle(cx).is_focused(window);
                let metrics = Metrics::get(cx);
                this.child(
                    h_flex()
                        .flex_none()
                        .w_full()
                        .px(metrics.panel_toolbar_inset_x.rems())
                        .py(metrics.panel_toolbar_inset_y.rems())
                        .gap(metrics.dialog_label_gap.rems())
                        .items_end()
                        .key_context("HttpMessage")
                        .when(can_send, |this| {
                            this.child(
                                ui::field_shape(v_flex().justify_center(), is_focused, cx)
                                    .flex_1()
                                    .min_w_0()
                                    .min_h(metrics.control_height.rems())
                                    .px(metrics.control_inset.rems())
                                    .py_1()
                                    .child(self.message_input.clone()),
                            )
                            .child(
                                ToolWindowHeader::button("send-message", IconName::Send)
                                    .aria_label("Send Message")
                                    .tab_index(0isize)
                                    .tooltip(|_, cx| {
                                        Tooltip::for_action("Send Message", &SendMessage, cx)
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send_message(&SendMessage, window, cx)
                                    })),
                            )
                        })
                        .when(can_send && is_grpc, |this| {
                            this.child(
                                Button::new("finish-stream", "Finish")
                                    .label_size(LabelSize::Small)
                                    .tab_index(0isize)
                                    .tooltip(Tooltip::text(
                                        "No more messages. The answers still arrive.",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.with_entry(cx, |entry| {
                                            if let Some(handle) = &entry.handle {
                                                handle.finish();
                                            }
                                        });
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            Button::new("close-stream", "Close")
                                .label_size(LabelSize::Small)
                                .tab_index(0isize)
                                .tooltip(Tooltip::text("Ends the stream"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_stream(cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    pub fn close_stream(&mut self, cx: &mut Context<Self>) {
        self.with_entry(cx, |entry| {
            if let Some(handle) = &entry.handle {
                handle.close();
            }
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn shown_text(&self, cx: &App) -> String {
        match (&self.content, self.tab) {
            (Content::Sentence(sentence), ResponseTab::Response) => sentence.to_string(),
            _ => self.editor.read(cx).text(cx),
        }
    }

    /// The text as it is shown after everything that can be folded was folded.
    #[cfg(test)]
    pub fn folded_text(&mut self, window: &mut Window, cx: &mut Context<Self>) -> String {
        self.editor.update(cx, |editor, cx| {
            editor.fold_all(&editor::actions::FoldAll, window, cx);
            editor.display_text(cx)
        })
    }

    #[cfg(test)]
    pub fn body_note(&self) -> Option<&str> {
        self.body.as_ref()?.note.as_deref()
    }

    #[cfg(test)]
    pub fn has_body(&self) -> bool {
        self.body.is_some()
    }

    #[cfg(test)]
    pub fn type_message(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.message_input
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
        self.send_message(&SendMessage, window, cx);
    }
}

impl Focusable for ResponseView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ResponseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        v_flex()
            .id("http-response")
            .key_context("HttpResponse")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::toggle_wrap))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::send_message))
            .on_action(cx.listener(Self::deploy_search))
            .on_action(
                cx.listener(|this, _: &NextResponseTab, window, cx| {
                    this.step_tab(true, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &PreviousResponseTab, window, cx| {
                this.step_tab(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectNext, window, cx| this.step_message(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.step_message(false, window, cx)
            }))
            .child(self.render_head(cx))
            .children(self.render_banners(cx))
            .child(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().w_full().child(content))
            .children(self.status_line(cx).map(|line| {
                div()
                    .flex_none()
                    .w_full()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_1()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Label::new(line).size(LabelSize::Small).color(Color::Muted))
            }))
    }
}

fn wrap_mode(wraps: bool) -> SoftWrap {
    if wraps {
        SoftWrap::EditorWidth
    } else {
        SoftWrap::None
    }
}

async fn read_body(
    response: &Response,
    formatting_limit: u64,
    is_raw: bool,
) -> std::io::Result<ShownBody> {
    let size = response.body.len();
    let start = response.body.read(PROBE_LENGTH).await?;
    let kind = BodyKind::of(response.mime_type().as_deref(), &start);
    let mut body = ShownBody {
        kind,
        text: String::new(),
        image: None,
        note: None,
        is_formatted: false,
        is_highlighted: false,
    };
    match kind {
        BodyKind::Image(format) if size <= IMAGE_LIMIT => {
            let bytes = response.body.read(IMAGE_LIMIT).await?;
            body.image = Some(Arc::new(Image::from_bytes(format, bytes.to_vec())));
        }
        BodyKind::Image(_) | BodyKind::Binary => {
            let mime_type = response.mime_type();
            body.text = format!(
                "This body is no text: {}, {}. Save it as a file to use it.",
                mime_type.as_deref().unwrap_or("unknown type"),
                describe_size(size)
            );
        }
        _ => {
            // The editor has no use for the other line ends.
            let text = response.text(SHOWN_LIMIT).await?.replace("\r\n", "\n");
            let mut note = None;
            if size > SHOWN_LIMIT {
                note = Some(format!(
                    "This response has {}. The first {} are shown, without formatting and highlighting.",
                    describe_size(size),
                    describe_size(SHOWN_LIMIT)
                ));
            } else if size > formatting_limit {
                note = Some(format!(
                    "This response has {}, so it is shown without formatting and highlighting.",
                    describe_size(size)
                ));
            } else {
                body.is_highlighted = true;
            }
            let formatted = if body.is_highlighted && !is_raw {
                kind.formatted(&text)
            } else {
                None
            };
            body.is_formatted = formatted.is_some();
            let text = formatted.unwrap_or(text);
            body.text = match break_long_lines(&text) {
                Some(broken) => {
                    let sentence =
                        "Long lines are broken here. A copy or a saved file has them whole.";
                    note = Some(match note {
                        Some(note) => format!("{note} {sentence}"),
                        None => sentence.to_string(),
                    });
                    // Broken inside a text, the lines have wrong colours.
                    body.is_highlighted = false;
                    broken
                }
                None => text,
            };
            body.note = note;
        }
    }
    Ok(body)
}

fn write_body(response: &Response, path: &Path) -> Result<()> {
    match (response.body.in_memory(), response.body.file()) {
        (Some(bytes), _) => std::fs::write(path, bytes)?,
        (None, Some(file)) => {
            std::fs::copy(file, path)?;
        }
        (None, None) => {}
    }
    Ok(())
}

pub fn status_text(status: http::StatusCode) -> String {
    match status.canonical_reason() {
        Some(reason) => format!("{} {reason}", status.as_u16()),
        None => status.as_u16().to_string(),
    }
}

pub fn status_color(status: http::StatusCode) -> Color {
    match status.as_u16() {
        100..=299 => Color::Success,
        300..=399 => Color::Info,
        _ => Color::Error,
    }
}

pub fn describe_time(time: Duration) -> String {
    if time < Duration::from_secs(1) {
        format!("{} ms", time.as_millis())
    } else if time < Duration::from_secs(60) {
        format!("{:.1} s", time.as_secs_f64())
    } else {
        format!("{} min {} s", time.as_secs() / 60, time.as_secs() % 60)
    }
}

fn header_lines<'a>(
    text: &mut String,
    headers: impl Iterator<Item = (&'a http::HeaderName, &'a http::HeaderValue)>,
) {
    for (name, value) in headers {
        let value = if value.is_sensitive() {
            "••••••".into()
        } else {
            String::from_utf8_lossy(value.as_bytes())
        };
        text.push_str(&format!("{name}: {value}\n"));
    }
}

fn headers_text(response: &Response) -> String {
    let mut text = format!("{:?} {}\n", response.version, status_text(response.status));
    header_lines(&mut text, response.headers.iter());
    let trailers = response
        .conversation()
        .map(|conversation| &conversation.trailers)
        .filter(|trailers| !trailers.is_empty());
    if let Some(trailers) = trailers {
        text.push_str("\nAt the end:\n");
        header_lines(&mut text, trailers.iter());
    }
    text
}

fn details_text(response: &Response) -> String {
    let mut text = String::new();
    let count = response.exchanges.len();
    for (index, exchange) in response.exchanges.iter().enumerate() {
        if count > 1 {
            let kind = if index + 1 == count {
                "Response"
            } else {
                "On the way"
            };
            text.push_str(&format!("{kind} {} of {count}\n", index + 1));
        }
        describe_exchange(&mut text, exchange);
        text.push('\n');
    }
    text
}

fn describe_exchange(text: &mut String, exchange: &Exchange) {
    text.push_str(&format!("{} {}\n", exchange.method, exchange.url));
    header_lines(
        text,
        exchange
            .request_headers
            .iter()
            .map(|(name, value)| (name, value)),
    );
    text.push_str(&format!(
        "\nStatus: {} ({:?})\n",
        status_text(exchange.status),
        exchange.version
    ));
    if let Some(location) = exchange.headers.get(http::header::LOCATION) {
        text.push_str(&format!(
            "Leads to: {}\n",
            String::from_utf8_lossy(location.as_bytes())
        ));
    }
    if let Some(address) = exchange.remote_address {
        text.push_str(&format!("Server: {address}\n"));
    }
    text.push_str(match exchange.certificate {
        CertificateCheck::NoCertificate => "Certificate: none, the connection is not encrypted\n",
        CertificateCheck::Accepted => "Certificate: checked and accepted\n",
        CertificateCheck::Skipped => {
            "Certificate: NOT CHECKED, as the private environment file says\n"
        }
    });
    let timing = &exchange.timing;
    for (name, time) in [
        ("Finding the address", timing.lookup),
        ("Connecting", timing.connect),
        ("Securing the connection", timing.tls),
        ("Sending", timing.send),
        ("Waiting for the server", timing.wait),
        ("Receiving", timing.download),
        ("All together", Some(timing.total)),
    ] {
        if let Some(time) = time {
            text.push_str(&format!("{name}: {:.1} ms\n", time.as_secs_f64() * 1000.));
        }
    }
}

fn message_text(message: &StreamMessage) -> String {
    match &message.content {
        StreamContent::Text(text) => text.clone(),
        StreamContent::Event(event) => event.data.clone(),
        StreamContent::Binary(bytes) | StreamContent::Ping(bytes) | StreamContent::Pong(bytes) => {
            hexadecimal(bytes)
        }
        StreamContent::Closed { code, reason } => match code {
            Some(code) => format!("{code} {reason}"),
            None => reason.clone(),
        },
    }
}

/// The first bytes in rows of sixteen.
fn hexadecimal(bytes: &[u8]) -> String {
    const SHOWN_BYTES: usize = 4096;
    let mut text = String::new();
    for row in bytes[..bytes.len().min(SHOWN_BYTES)].chunks(16) {
        for byte in row {
            text.push_str(&format!("{byte:02x} "));
        }
        text.push('\n');
    }
    if bytes.len() > SHOWN_BYTES {
        text.push_str(&format!("{} in all\n", describe_size(bytes.len() as u64)));
    }
    text
}

fn message_line(message: &StreamMessage) -> String {
    let line = |text: &str| -> String {
        let characters = text.chars().map(|character| match character {
            '\n' | '\r' | '\t' => ' ',
            character => character,
        });
        characters.take(SHOWN_LINE).collect()
    };
    let bytes = |name: &str, bytes: &[u8]| format!("{name}, {}", describe_size(bytes.len() as u64));
    match &message.content {
        StreamContent::Text(text) => line(text),
        StreamContent::Event(event) => match &event.name {
            Some(name) => format!("{name}: {}", line(&event.data)),
            None => line(&event.data),
        },
        StreamContent::Binary(content) => bytes("Binary", content),
        StreamContent::Ping(content) => bytes("Ping", content),
        StreamContent::Pong(content) => bytes("Pong", content),
        StreamContent::Closed { code, reason } => match code {
            Some(code) => format!("Closed with {code} {}", line(reason)),
            None => format!("Closed {}", line(reason)),
        },
    }
}

fn message_time(message: &StreamMessage) -> String {
    let time: chrono::DateTime<chrono::Local> = message.time.into();
    time.format("%H:%M:%S%.3f").to_string()
}
