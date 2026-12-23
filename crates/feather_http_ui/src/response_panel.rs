//! The HTTP Client window: the requests that were sent, and the response of the chosen one.

use crate::{
    CancelRequests, ClearRequests, NewRequest, RunAgain, ToggleFocus,
    http_settings::{HttpClientSettings, content_position},
    response_view::{ResponseView, describe_time, status_color},
    run,
    store::{EntryId, EntryState, HttpStore, StoreEvent},
};
use anyhow::Result;
use gpui::{
    Action, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Pixels, Render, ScrollStrategy, Subscription, Task, UniformListScrollHandle, WeakEntity,
    Window, uniform_list,
};
use menu::{Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::{ops::Range, time::Duration};
use ui::{Banner, Divider, Metrics, ToolWindowHeader, Tooltip, WithScrollbar as _, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

const PANEL_KEY: &str = "HttpClientPanel";
/// How often the time of a request that is on its way is drawn.
const CLOCK_INTERVAL: Duration = Duration::from_millis(200);

pub struct HttpClientPanel {
    focus_handle: FocusHandle,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    store: Entity<HttpStore>,
    selected: Option<EntryId>,
    view: Option<Entity<ResponseView>>,
    scroll_handle: UniformListScrollHandle,
    /// Draws the panel while something is on its way.
    clock: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl HttpClientPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: gpui::AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let store = HttpStore::of_project(&project, cx);
        let workspace = workspace.weak_handle();
        cx.new(|cx| {
            let subscriptions = vec![
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
                cx.subscribe_in(&store, window, Self::on_store_event),
            ];
            Self {
                focus_handle: cx.focus_handle(),
                project,
                workspace,
                store,
                selected: None,
                view: None,
                scroll_handle: UniformListScrollHandle::new(),
                clock: None,
                _subscriptions: subscriptions,
            }
        })
    }

    fn on_store_event(
        &mut self,
        store: &Entity<HttpStore>,
        event: &StoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            StoreEvent::EntryAdded(id) => {
                let is_first_of_run = {
                    let entries = store.read(cx).entries();
                    let run = entries
                        .iter()
                        .find(|entry| entry.id == *id)
                        .map(|entry| entry.run);
                    entries
                        .iter()
                        .find(|entry| Some(entry.run) == run)
                        .map(|entry| entry.id)
                        == Some(*id)
                };
                // The others of a run come below it, and the user stays where they are.
                if is_first_of_run {
                    self.select(*id, window, cx);
                }
                self.start_clock(cx);
            }
            StoreEvent::EntriesRemoved => {
                let is_gone = self
                    .selected
                    .is_some_and(|selected| store.read(cx).entry(selected).is_none());
                if is_gone {
                    self.selected = None;
                    self.view = None;
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn start_clock(&mut self, cx: &mut Context<Self>) {
        if self.clock.is_some() {
            return;
        }
        self.clock = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK_INTERVAL).await;
                let goes_on = this.update(cx, |this, cx| {
                    cx.notify();
                    if let Some(view) = &this.view {
                        view.update(cx, |_, cx| cx.notify());
                    }
                    let is_running = this.store.read(cx).is_running();
                    if !is_running {
                        this.clock = None;
                    }
                    is_running
                });
                if !goes_on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    fn select(&mut self, id: EntryId, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == Some(id) && self.view.is_some() {
            return;
        }
        self.selected = Some(id);
        let store = self.store.clone();
        self.view = Some(cx.new(|cx| ResponseView::new(id, store, window, cx)));
        if let Some(row) = self.selected_row(cx) {
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn selected_row(&self, cx: &App) -> Option<usize> {
        let selected = self.selected?;
        self.store
            .read(cx)
            .entries()
            .iter()
            .position(|entry| entry.id == selected)
    }

    fn select_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.store.read(cx).entries().get(row).map(|entry| entry.id);
        if let Some(id) = id {
            self.select(id, window, cx);
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.selected_row(cx).map_or(0, |row| row + 1);
        self.select_row(row, window, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.selected_row(cx).unwrap_or(1).saturating_sub(1);
        self.select_row(row, window, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.select_row(0, window, cx);
    }

    fn select_last(&mut self, _: &SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.store.read(cx).entries().len();
        self.select_row(count.saturating_sub(1), window, cx);
    }

    fn focus_response(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            window.focus(&view.focus_handle(cx), cx);
        }
    }

    pub fn run_again(&mut self, _: &RunAgain, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self
            .selected
            .and_then(|selected| self.store.read(cx).again(selected, cx))
        else {
            return;
        };
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        // Opening the panel looks at this panel, which is being updated right now.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    run::send(workspace, &store, request, window, cx)
                })
                .log_err();
        });
    }

    // Drawing

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let store = self.store.read(cx);
        let rows: Vec<_> = range
            .filter_map(|row| {
                let entry = store.entries().get(row)?;
                let (icon, color) = match entry.state {
                    EntryState::Running => (IconName::LoadCircle, Color::Accent),
                    EntryState::Cancelled => (IconName::Stop, Color::Muted),
                    EntryState::Finished if entry.has_failed() => (IconName::XCircle, Color::Error),
                    EntryState::Finished => (IconName::Check, Color::Success),
                };
                let name = if entry.iteration > 0 {
                    format!("{} ({})", entry.name, entry.iteration + 1).into()
                } else {
                    entry.name.clone()
                };
                Some((
                    entry.id,
                    icon,
                    color,
                    name,
                    entry.method.clone(),
                    entry.address.clone(),
                    entry.status,
                    entry.elapsed(),
                ))
            })
            .collect();
        rows.into_iter()
            .map(
                |(id, icon, color, name, method, address, status, elapsed)| {
                    let is_selected = self.selected == Some(id);
                    h_flex()
                        .id(("http-request", id))
                        .w_full()
                        .min_h(Metrics::get(cx).row_height.rems())
                        .px(Metrics::get(cx).tree_inset.rems())
                        .gap_2()
                        .when(is_selected, |this| {
                            this.bg(cx.theme().colors().ghost_element_selected)
                        })
                        .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
                        .child(Icon::new(icon).size(IconSize::Small).color(color))
                        .child(
                            Label::new(name)
                                .size(LabelSize::Small)
                                .single_line()
                                .truncate(),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(format!("{method} {address}"))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .single_line()
                                    .truncate(),
                            ),
                        )
                        .children(status.map(|status| {
                            Label::new(status.as_u16().to_string())
                                .size(LabelSize::Small)
                                .color(status_color(status))
                                .flex_none()
                        }))
                        .child(
                            Label::new(describe_time(elapsed))
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .flex_none(),
                        )
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            this.select(id, window, cx);
                            if event.click_count() > 1 {
                                this.focus_response(&Confirm, window, cx);
                            }
                        }))
                        .into_any_element()
                },
            )
            .collect()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let store = self.store.read(cx);
        let is_running = store.is_running();
        let is_empty = store.entries().is_empty();
        let focus_handle = self.focus_handle.clone();
        let button = |id: &'static str,
                      icon: IconName,
                      color: Color,
                      label: &'static str,
                      action: Box<dyn Action>,
                      is_disabled: bool| {
            let shown_action = action.boxed_clone();
            let focus_handle = focus_handle.clone();
            ToolWindowHeader::button(id, icon)
                .icon_color(color)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(is_disabled)
                .tooltip(move |_, cx| Tooltip::for_action(label, shown_action.as_ref(), cx))
                .on_click(move |_, window, cx| {
                    window.focus(&focus_handle, cx);
                    window.dispatch_action(action.boxed_clone(), cx)
                })
        };
        ToolWindowHeader::new("http-client-header")
            .title("HTTP Client")
            .action(button(
                "again",
                IconName::Rerun,
                Color::Success,
                "Send Again",
                RunAgain.boxed_clone(),
                self.selected.is_none(),
            ))
            .action(button(
                "cancel",
                IconName::Stop,
                Color::Error,
                "Cancel",
                CancelRequests.boxed_clone(),
                !is_running,
            ))
            .action(button(
                "clear",
                IconName::Trash,
                Color::Default,
                "Clear List",
                ClearRequests.boxed_clone(),
                is_empty,
            ))
            .action(button(
                "new",
                IconName::Plus,
                Color::Default,
                "New HTTP Request",
                NewRequest.boxed_clone(),
                false,
            ))
            // Feather: Options and Hide, as every tool window has them.
            .action(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn render_trust_question(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.store.read(cx).has_restricted_folders(cx) {
            return None;
        }
        Some(
            Banner::new()
                .severity(Severity::Warning)
                .wrap_content(true)
                .child(Label::new(run::NOT_TRUSTED).size(LabelSize::Small))
                .action_slot(
                    Button::new("trust-project", "Trust…")
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, window, cx| {
                            run::open_trust_dialog(&this.workspace, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }

    pub fn view(&self) -> Option<&Entity<ResponseView>> {
        self.view.as_ref()
    }
}

impl EventEmitter<PanelEvent> for HttpClientPanel {}

impl Focusable for HttpClientPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for HttpClientPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.store.read(cx).entries().len();
        let is_wide = self.position(window, cx) == DockPosition::Bottom;
        // The arrows and Enter belong to the lists only when neither a text nor a button has the
        // focus.
        let is_editing = !self.focus_handle.is_focused(window)
            && !self
                .view
                .as_ref()
                .is_some_and(|view| view.focus_handle(cx).is_focused(window));
        let content = if count == 0 {
            feather_shell::empty_state(
                "Send a request from a .http file. Its response appears here.",
            )
            .into_any_element()
        } else {
            let list = uniform_list(
                "http-requests",
                count,
                cx.processor(|this, range: Range<usize>, _, cx| this.render_rows(range, cx)),
            )
            .size_full()
            .track_scroll(&self.scroll_handle);
            let list = div()
                .id("http-request-list")
                .size_full()
                .child(list)
                .vertical_scrollbar_for(&self.scroll_handle, window, cx);
            let view = self.view.clone();
            div()
                .flex()
                .size_full()
                .map(|this| {
                    if is_wide {
                        this.flex_row()
                    } else {
                        this.flex_col()
                    }
                })
                .child(
                    div()
                        .flex_none()
                        .map(|this| {
                            if is_wide {
                                this.w(relative(0.32)).h_full()
                            } else {
                                this.h(relative(0.3)).w_full()
                            }
                        })
                        .child(list),
                )
                .child(if is_wide {
                    Divider::vertical()
                } else {
                    Divider::horizontal()
                })
                .child(div().flex_1().min_w_0().min_h_0().children(view))
                .into_any_element()
        };
        v_flex()
            .id("http-client-panel")
            .key_context(if is_editing {
                PANEL_KEY
            } else {
                "HttpClientPanel not_editing"
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::focus_response))
            .on_action(cx.listener(Self::run_again))
            .on_action(cx.listener(|this, _: &CancelRequests, _, cx| {
                this.store.update(cx, |store, cx| store.cancel_all(cx));
            }))
            .on_action(cx.listener(|this, _: &ClearRequests, _, cx| {
                this.store.update(cx, |store, cx| store.clear(cx));
            }))
            .child(self.render_toolbar(cx))
            .children(self.render_trust_question(cx))
            .child(div().flex_1().min_h_0().w_full().child(content))
    }
}

impl Panel for HttpClientPanel {
    fn persistent_name() -> &'static str {
        "HTTP Client Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        HttpClientSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings.http_client.get_or_insert_default().dock = Some(content_position(position));
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = HttpClientSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        HttpClientSettings::get_global(cx)
            .button
            .then_some(IconName::ToolWeb)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("HTTP Client")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        13
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.http_client.get_or_insert_default().button = Some(false);
        }))
    }
}
