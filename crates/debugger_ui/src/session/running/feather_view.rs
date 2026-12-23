//! Feather: the body of the Debug window as in JetBrains IDEs. Each session has the tabs
//! "Threads & Variables", with the threads and frames at the left and the variables and watches at
//! the right, and "Console". The panes of upstream stay behind a setting.

use dap::debugger_settings::DebuggerSettings;
use editor::Editor;
use feather_debug::{AddExpressionToWatches, ValueTree};
use gpui::{
    Anchor, App, Context, DragMoveEvent, Empty, Entity, Focusable as _, SharedString, Task,
    TaskExt as _, Window, relative,
};
use project::debugger::session::{Session, ThreadId, ThreadStatus};
use settings::Settings as _;
use ui::{
    ContextMenu, DropdownMenu, PopoverMenuHandle, ToolWindowHeader, ToolWindowTab, Tooltip,
    prelude::*,
};

use super::{RunningState, variable_list::remember_watch_of};
use crate::persistence::DebuggerPaneItem;

/// The share of the width that the frames take at first.
const FRAMES_SHARE: f32 = 0.34;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DebugTab {
    ThreadsAndVariables,
    Console,
    /// A view that only some adapters fill, opened from the More menu.
    Other(DebuggerPaneItem),
}

/// The divider between the frames and the variables while it is dragged.
struct SplitDrag;

pub(crate) struct FeatherView {
    pub(crate) tab: DebugTab,
    opened_extras: Vec<DebuggerPaneItem>,
    frames_share: f32,
    pub(crate) thread_menu: PopoverMenuHandle<ContextMenu>,
    expression: Entity<Editor>,
    expression_result: Entity<ValueTree>,
    /// The expression whose result is shown below the field.
    shown_expression: Option<SharedString>,
    _evaluation: Task<()>,
}

impl FeatherView {
    pub(crate) fn new(
        session: &Entity<Session>,
        window: &mut Window,
        cx: &mut Context<RunningState>,
    ) -> Self {
        let expression = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Evaluate an expression or add a watch", window, cx);
            editor
        });
        let expression_result = cx.new(|cx| ValueTree::new(session.clone(), cx));
        Self {
            // What the program writes is shown until it stops.
            tab: DebugTab::Console,
            opened_extras: Vec::new(),
            frames_share: FRAMES_SHARE,
            thread_menu: PopoverMenuHandle::default(),
            expression,
            expression_result,
            shown_expression: None,
            _evaluation: Task::ready(()),
        }
    }
}

/// Whether the Debug window has the two tabs and not the panes of upstream.
pub(crate) fn uses_tabs(cx: &App) -> bool {
    !DebuggerSettings::get_global(cx).pane_layout
}

impl RunningState {
    pub(crate) fn show_feather_tab(&mut self, tab: DebugTab, cx: &mut Context<Self>) {
        if let DebugTab::Other(item) = tab
            && !self.feather.opened_extras.contains(&item)
        {
            self.feather.opened_extras.push(item);
        }
        self.feather.tab = tab;
        cx.notify();
    }

    /// Switches to the tab that holds a view of the panes.
    pub(crate) fn show_feather_tab_of(&mut self, item: DebuggerPaneItem, cx: &mut Context<Self>) {
        let tab = match item {
            DebuggerPaneItem::Frames | DebuggerPaneItem::Variables => DebugTab::ThreadsAndVariables,
            DebuggerPaneItem::Console | DebuggerPaneItem::Terminal => DebugTab::Console,
            // The list of breakpoints is a dialog here.
            DebuggerPaneItem::BreakpointList => return,
            item => DebugTab::Other(item),
        };
        self.show_feather_tab(tab, cx);
    }

    /// Gives the keyboard to the tab that is shown.
    pub(crate) fn focus_feather_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match self.feather.tab {
            DebugTab::ThreadsAndVariables => self.stack_frame_list.focus_handle(cx),
            DebugTab::Console => self.console.focus_handle(cx),
            DebugTab::Other(DebuggerPaneItem::MemoryView) => self.memory_view.focus_handle(cx),
            DebugTab::Other(DebuggerPaneItem::Modules) => self.module_list.focus_handle(cx),
            DebugTab::Other(_) => self.loaded_sources_list.focus_handle(cx),
        };
        handle.focus(window, cx);
    }

    fn evaluate_in_field(&mut self, cx: &mut Context<Self>) {
        let expression = self.feather.expression.read(cx).text(cx).trim().to_string();
        if expression.is_empty() {
            return;
        }
        self.feather.shown_expression = Some(expression.clone().into());
        let result = self.feather.expression_result.clone();
        let frame_id = self
            .selected_stack_frame_id(cx)
            .filter(|_| self.thread_status(cx) == Some(ThreadStatus::Stopped));
        let Some(frame_id) = frame_id else {
            result.update(cx, |result, cx| {
                result.set_error(
                    "Expressions are evaluated while the program is paused.".into(),
                    cx,
                )
            });
            cx.notify();
            return;
        };
        result.update(cx, |result, cx| result.set_waiting(cx));
        let response = self.session.update(cx, |session, cx| {
            session.evaluate_for_result(
                expression.clone(),
                dap::EvaluateArgumentsContext::Repl,
                Some(frame_id),
                cx,
            )
        });
        let result = result.downgrade();
        self.feather._evaluation = cx.spawn(async move |_, cx| {
            let response = response.await;
            // The session may have ended meanwhile.
            result
                .update(cx, |result, cx| match response {
                    Ok(response) => result.set_value(expression, response, cx),
                    Err(error) => result.set_error(format!("{error:#}"), cx),
                })
                .ok();
        });
        cx.notify();
    }

    fn watch_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.feather.expression.read(cx).text(cx).trim().to_string();
        let expression: SharedString = if typed.is_empty() {
            let Some(shown) = self.feather.shown_expression.clone() else {
                return;
            };
            shown
        } else {
            typed.into()
        };
        // Kept for the next session, also when this one cannot evaluate it now.
        remember_watch_of(window.window_handle().window_id(), expression.clone(), cx);
        if let Some(frame_id) = self.selected_stack_frame_id(cx) {
            self.session
                .update(cx, |session, cx| {
                    session.add_watcher(expression, frame_id, cx)
                })
                .detach_and_log_err(cx);
        }
        self.feather
            .expression
            .update(cx, |editor, cx| editor.clear(window, cx));
        self.feather.shown_expression = None;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn expression_field(&self) -> &Entity<Editor> {
        &self.feather.expression
    }

    #[cfg(test)]
    pub(crate) fn expression_result(&self) -> &Entity<ValueTree> {
        &self.feather.expression_result
    }

    #[cfg(test)]
    pub(crate) fn feather_tab(&self) -> DebugTab {
        self.feather.tab
    }

    pub(crate) fn render_feather_body(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The console takes in the output also while another tab is shown, so that it is whole
        // when it is looked at.
        self.console
            .update(cx, |console, cx| console.update_output(window, cx));
        let tab = self.feather.tab;
        let tab_button =
            |id: &'static str, label: SharedString, target: DebugTab, cx: &mut Context<Self>| {
                ToolWindowTab::new(id, label)
                    .toggle_state(tab == target)
                    .tab_index(0isize)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_feather_tab(target, cx);
                        this.focus_feather_tab(window, cx);
                    }))
            };
        let mut header = ToolWindowHeader::new("debug-session-tabs")
            .tab(tab_button(
                "threads-and-variables",
                "Threads & Variables".into(),
                DebugTab::ThreadsAndVariables,
                cx,
            ))
            .tab(tab_button(
                "debug-console",
                "Console".into(),
                DebugTab::Console,
                cx,
            ));
        for item in self.feather.opened_extras.clone() {
            let id = match item {
                DebuggerPaneItem::MemoryView => "debug-memory",
                DebuggerPaneItem::Modules => "debug-modules",
                _ => "debug-loaded-sources",
            };
            header = header.tab(tab_button(
                id,
                item.to_shared_string(),
                DebugTab::Other(item),
                cx,
            ));
        }
        let body = match tab {
            DebugTab::ThreadsAndVariables => self.render_threads_and_variables(window, cx),
            DebugTab::Console => self.render_console_tab(cx),
            DebugTab::Other(DebuggerPaneItem::MemoryView) => {
                self.memory_view.clone().into_any_element()
            }
            DebugTab::Other(DebuggerPaneItem::Modules) => {
                self.module_list.clone().into_any_element()
            }
            DebugTab::Other(_) => self.loaded_sources_list.clone().into_any_element(),
        };
        v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().w_full().child(body))
            .into_any_element()
    }

    fn render_console_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        // A program that the adapter runs in a terminal writes there and not to the console.
        let has_terminal = self.debug_terminal.read(cx).terminal.is_some();
        h_flex()
            .size_full()
            .when(has_terminal, |this| {
                this.child(
                    div()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .border_r_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(self.debug_terminal.clone()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(self.console.clone()),
            )
            .into_any_element()
    }

    fn render_thread_selector(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<DropdownMenu> {
        if !self.session.read(cx).is_started() {
            return None;
        }
        let threads = self.session.update(cx, |session, cx| session.threads(cx));
        let name_of = |thread: &dap::Thread| -> SharedString {
            if thread.name.is_empty() {
                format!("Thread {}", thread.id).into()
            } else {
                thread.name.clone().into()
            }
        };
        let selected = self.thread_id.map(|thread_id| thread_id.0);
        let label = threads
            .iter()
            .find(|(thread, _)| Some(thread.id) == selected)
            .map(|(thread, _)| name_of(thread))?;
        let entries = threads
            .iter()
            .map(|(thread, _)| (thread.id, name_of(thread)))
            .collect::<Vec<_>>();
        let running = cx.entity();
        let is_terminated = self.session.read(cx).is_terminated();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (thread_id, name) in entries {
                let running = running.clone();
                menu = menu.entry(name, None, move |window, cx| {
                    running.update(cx, |running, cx| {
                        running.select_thread(ThreadId(thread_id), window, cx);
                    });
                });
            }
            menu
        });
        Some(
            DropdownMenu::new_with_element(
                "debug-thread-selector",
                Label::new(label)
                    .size(LabelSize::Small)
                    .single_line()
                    .into_any_element(),
                menu,
            )
            .attach(Anchor::BottomLeft)
            .disabled(is_terminated)
            .handle(self.feather.thread_menu.clone()),
        )
    }

    fn render_threads_and_variables(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thread_selector = self.render_thread_selector(window, cx);
        let frame_actions = self.stack_frame_list.read(cx).render_control_strip();
        let border = cx.theme().colors().border_variant;
        let frames = v_flex()
            .h_full()
            .w(relative(self.feather.frames_share))
            .min_w_0()
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .px_1()
                    .py_0p5()
                    .border_b_1()
                    .border_color(border)
                    .child(h_flex().min_w_0().children(thread_selector))
                    .child(frame_actions),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(self.stack_frame_list.clone()),
            );

        let result = self.feather.shown_expression.clone().map(|expression| {
            v_flex()
                .flex_none()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .px_2()
                        .justify_between()
                        .child(
                            Label::new(expression)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .single_line()
                                .truncate(),
                        )
                        .child(
                            IconButton::new("close-expression-result", IconName::Close)
                                .icon_size(IconSize::Small)
                                .aria_label("Close Result")
                                .tooltip(Tooltip::text("Close Result"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.feather.shown_expression = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(self.feather.expression_result.clone())
        });

        let variables = v_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .key_context("FeatherDebugExpression")
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .gap_1()
                    .border_b_1()
                    .border_color(border)
                    .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| {
                        this.evaluate_in_field(cx);
                    }))
                    .on_action(cx.listener(|this, _: &AddExpressionToWatches, window, cx| {
                        this.watch_field(window, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.feather.expression.clone()),
                    )
                    .child(
                        IconButton::new("add-expression-to-watches", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .aria_label("Add to Watches")
                            .tooltip(Tooltip::text("Add to Watches (Ctrl+Shift+Enter)"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.watch_field(window, cx);
                            })),
                    ),
            )
            .children(result)
            .child(div().flex_1().min_h_0().child(self.variable_list.clone()));

        h_flex()
            .id("debug-threads-and-variables")
            .size_full()
            .on_drag_move::<SplitDrag>(cx.listener(
                |this, event: &DragMoveEvent<SplitDrag>, _, cx| {
                    let width = event.bounds.size.width;
                    if width > px(0.) {
                        let share = (event.event.position.x - event.bounds.origin.x) / width;
                        this.feather.frames_share = share.clamp(0.15, 0.7);
                        cx.notify();
                    }
                },
            ))
            .child(frames)
            .child(
                div()
                    .id("debug-split")
                    .flex_none()
                    .h_full()
                    .w(px(4.))
                    .cursor_col_resize()
                    .border_l_1()
                    .border_color(border)
                    .on_drag(SplitDrag, |_, _, _, cx| cx.new(|_| Empty)),
            )
            .child(variables)
            .into_any_element()
    }
}
