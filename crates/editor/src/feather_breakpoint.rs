//! Feather: breakpoints as in JetBrains IDEs. The small editor of a mark in the gutter, temporary
//! and logging breakpoints, and running to a line from the gutter.

use crate::{
    Anchor, DisplayPoint, DisplayRow, Editor, EditorSettings, SelectionEffects,
    actions::RunToCursor,
};
use dap::Capabilities;
use gpui::{
    AnyView, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ManagedView,
    Modifiers, Pixels, Point as WindowPoint, Subscription, WeakEntity, Window, actions, point,
};
use language::{Point, language_settings::LanguageSettings};
use project::debugger::breakpoint_store::{Breakpoint, BreakpointEditAction, BreakpointState};
use settings::{BaseKeymap, Settings as _};
use text::Bias;
use ui::{Checkbox, ToggleState, Tooltip, prelude::*};
use util::ResultExt as _;

actions!(
    editor,
    [
        /// Sets a breakpoint that is removed once the program has stopped at it, or removes the
        /// breakpoint of the line.
        ToggleTemporaryBreakpoint
    ]
);

/// A press on a line number, which is a click on the breakpoint of the line when the button goes up
/// there, and the start of a selection when the pointer leaves the line first.
#[derive(Clone, Copy)]
pub(crate) struct LineNumberPress {
    pub(crate) row: DisplayRow,
    pub(crate) modifiers: Modifiers,
}

/// With the JetBrains keymap the line numbers are for breakpoints, as in those IDEs.
pub(crate) fn line_numbers_set_breakpoints(cx: &App) -> bool {
    *BaseKeymap::get_global(cx) == BaseKeymap::JetBrains
}

/// A view that floats at a place of the text until it is dismissed.
pub(crate) struct FeatherPopup {
    pub(crate) view: AnyView,
    pub(crate) source: Anchor,
    /// From the place of `source` in the window.
    pub(crate) offset: WindowPoint<Pixels>,
    breakpoint: Option<Entity<BreakpointPopup>>,
    _dismiss_subscription: Subscription,
}

impl Editor {
    /// Whether the program that is debugged stands still.
    pub fn debugger_is_paused(&self, cx: &App) -> bool {
        self.breakpoint_store
            .as_ref()
            .is_some_and(|store| store.read(cx).active_position().is_some())
    }

    pub fn has_feather_popup(&self) -> bool {
        self.feather_popup.is_some()
    }

    /// Shows a view below the newest caret. It goes when it emits [`DismissEvent`].
    pub fn show_popup_at_caret<V: ManagedView>(
        &mut self,
        view: Entity<V>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = self.selections.newest_anchor().head();
        let line_height = window.line_height();
        self.show_popup(
            view,
            source,
            point(Pixels::ZERO, line_height),
            None,
            window,
            cx,
        );
    }

    fn show_popup<V: ManagedView>(
        &mut self,
        view: Entity<V>,
        source: Anchor,
        offset: WindowPoint<Pixels>,
        breakpoint: Option<Entity<BreakpointPopup>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What was typed into the popup that gives way is kept.
        if let Some(previous) = self.feather_popup.take()
            && let Some(previous) = previous.breakpoint
        {
            let (anchor, properties) = previous.update(cx, |popup, cx| popup.take_result(cx));
            if let Some(properties) = properties {
                self.edit_breakpoint_at_anchor(
                    anchor,
                    properties.clone(),
                    BreakpointEditAction::Set(properties),
                    cx,
                );
            }
        }
        let focus_handle = view.focus_handle(cx);
        let dismiss_subscription = cx.subscribe_in(&view, window, {
            let focus_handle = focus_handle.clone();
            move |editor, _, _: &DismissEvent, window, cx| {
                editor.feather_popup = None;
                if focus_handle.contains_focused(window, cx) {
                    window.focus(&editor.focus_handle(cx), cx);
                }
                cx.notify();
            }
        });
        // The popup is drawn after the editor, so it can take the focus only two frames later.
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |_, window, cx| {
                window.focus(&focus_handle, cx);
            });
        });
        self.feather_popup = Some(FeatherPopup {
            view: view.into(),
            source,
            offset,
            breakpoint,
            _dismiss_subscription: dismiss_subscription,
        });
        cx.notify();
    }

    /// The breakpoint of a row of the display, with its anchor.
    fn breakpoint_of_display_row(
        &self,
        row: DisplayRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Anchor, Breakpoint)> {
        let snapshot = self.snapshot(window, cx);
        let buffer_row = DisplayPoint::new(row, 0).to_point(&snapshot).row;
        self.breakpoint_at_row(buffer_row, &snapshot, cx)
    }

    /// Whether a click on the number of a row is about its breakpoint.
    pub(crate) fn line_number_is_for_breakpoints(
        &mut self,
        row: DisplayRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let gutter = EditorSettings::get_global(cx).gutter;
        if !line_numbers_set_breakpoints(cx)
            || self.breakpoint_store.is_none()
            || !self.mode.is_full()
            || !self.buffer.read(cx).is_singleton()
            || !self.show_breakpoints.unwrap_or(gutter.breakpoints)
            || !self.show_line_numbers.unwrap_or(gutter.line_numbers)
        {
            return false;
        }
        // What is there can be removed, whatever the file is.
        if self.breakpoint_of_display_row(row, window, cx).is_some() {
            return true;
        }

        let snapshot = self.snapshot(window, cx);
        let anchor = snapshot.display_point_to_anchor(DisplayPoint::new(row, 0), Bias::Right);
        let multibuffer = self.buffer.read(cx);
        let Some(buffer) = multibuffer
            .snapshot(cx)
            .anchor_to_buffer_anchor(anchor)
            .and_then(|(position, _)| multibuffer.buffer(position.buffer_id))
        else {
            return false;
        };
        let buffer = buffer.read(cx);
        let Some(language) = buffer.language() else {
            return false;
        };
        // Breakpoints are kept by path. The debugger that JSON names is for the run
        // configurations written in it: no program stops in such a file.
        project::File::from_dyn(buffer.file()).is_some()
            && !matches!(language.name().as_ref(), "JSON" | "JSONC")
            && (!language.config().debuggers.is_empty()
                || !LanguageSettings::for_buffer(buffer, cx)
                    .debuggers
                    .is_empty())
    }

    /// Sets or removes the breakpoint of a row, as a click on its mark does.
    pub(crate) fn click_line_number(
        &mut self,
        press: LineNumberPress,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let LineNumberPress { row, modifiers } = press;
        if let Some((anchor, breakpoint)) = self.breakpoint_of_display_row(row, window, cx) {
            self.click_breakpoint_mark(anchor, breakpoint, modifiers, window, cx);
            return;
        }
        let snapshot = self.snapshot(window, cx);
        let anchor = snapshot.display_point_to_anchor(DisplayPoint::new(row, 0), Bias::Right);
        self.edit_breakpoint_at_anchor(
            anchor,
            breakpoint_for_click(modifiers),
            BreakpointEditAction::Toggle,
            cx,
        );
    }

    /// Opens the small editor of the breakpoint in a row. `false` when the row has none.
    pub(crate) fn open_breakpoint_popup(
        &mut self,
        row: DisplayRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((anchor, breakpoint)) = self.breakpoint_of_display_row(row, window, cx) else {
            return false;
        };
        self.open_breakpoint_popup_for(anchor, breakpoint, window, cx);
        true
    }

    fn open_breakpoint_popup_for(
        &mut self,
        anchor: Anchor,
        breakpoint: Breakpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let capabilities = self.debug_capabilities(cx);
        let title = self.breakpoint_title(anchor, cx);
        let editor = cx.weak_entity();
        let popup = cx.new(|cx| {
            BreakpointPopup::new(
                editor,
                anchor,
                title,
                breakpoint,
                capabilities.as_ref(),
                window,
                cx,
            )
        });
        let line_height = window.line_height();
        self.show_popup(
            popup.clone(),
            anchor,
            point(Pixels::ZERO, line_height),
            Some(popup),
            window,
            cx,
        );
    }

    /// `name.rs:12` for the line of an anchor.
    fn breakpoint_title(&self, anchor: Anchor, cx: &App) -> SharedString {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let Some((position, buffer_snapshot)) = snapshot.anchor_to_buffer_anchor(anchor) else {
            return "Breakpoint".into();
        };
        let line = buffer_snapshot
            .summary_for_anchor::<text::PointUtf16>(&position)
            .row
            + 1;
        match buffer_snapshot.file() {
            Some(file) => format!("{}:{line}", file.file_name(cx)).into(),
            None => format!("Line {line}").into(),
        }
    }

    /// What the adapter of the paused session can do. `None` while nothing is debugged.
    fn debug_capabilities(&self, cx: &App) -> Option<Capabilities> {
        let project = self.project.as_ref()?.read(cx);
        let session_id = project
            .breakpoint_store()
            .read(cx)
            .active_position()?
            .session_id;
        let session = project.dap_store().read(cx).session_by_id(session_id)?;
        Some(session.read(cx).capabilities().clone())
    }

    pub fn toggle_temporary_breakpoint(
        &mut self,
        _: &ToggleTemporaryBreakpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.breakpoint_store.is_none() {
            return;
        }
        for (anchor, breakpoint) in self.breakpoints_at_cursors(window, cx) {
            let breakpoint = breakpoint.unwrap_or_else(temporary_breakpoint);
            self.edit_breakpoint_at_anchor(anchor, breakpoint, BreakpointEditAction::Toggle, cx);
        }
    }

    /// A click with Shift: a breakpoint that logs and lets the program go on.
    pub(crate) fn toggle_log_breakpoint(
        &mut self,
        anchor: Anchor,
        existing: Option<Breakpoint>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match existing {
            Some(breakpoint) if breakpoint.message.is_some() => {
                self.edit_breakpoint_at_anchor(
                    anchor,
                    breakpoint,
                    BreakpointEditAction::Toggle,
                    cx,
                );
            }
            existing => {
                let mut breakpoint = existing.unwrap_or_else(Breakpoint::new_standard);
                let title = self.breakpoint_title(anchor, cx);
                breakpoint.message = Some(format!("Breakpoint reached at {title}").into());
                self.edit_breakpoint_at_anchor(
                    anchor,
                    breakpoint.clone(),
                    BreakpointEditAction::Set(breakpoint.clone()),
                    cx,
                );
                self.open_breakpoint_popup_for(anchor, breakpoint, window, cx);
            }
        }
    }

    /// What a click on a mark in the gutter does, by the keys that are held.
    pub(crate) fn click_breakpoint_mark(
        &mut self,
        anchor: Anchor,
        breakpoint: Breakpoint,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.shift {
            self.toggle_log_breakpoint(anchor, Some(breakpoint), window, cx);
            return;
        }
        let action = if modifiers.alt || modifiers.platform || breakpoint.is_disabled() {
            BreakpointEditAction::InvertState
        } else {
            BreakpointEditAction::Toggle
        };
        self.edit_breakpoint_at_anchor(anchor, breakpoint, action, cx);
    }

    /// Runs the paused program up to a line.
    pub fn run_to_line(&mut self, row: u32, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle(cx), cx);
        self.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.select_ranges([Point::new(row, 0)..Point::new(row, 0)])
        });
        window.dispatch_action(Box::new(RunToCursor), cx);
    }

    pub(crate) fn render_run_to_cursor(
        &self,
        row: DisplayRow,
        cx: &mut Context<Self>,
    ) -> IconButton {
        let focus_handle = self.focus_handle.clone();
        IconButton::new(("run_to_cursor", row.0 as usize), IconName::PlayFilled)
            .icon_size(IconSize::XSmall)
            .size(ui::ButtonSize::None)
            .icon_color(Color::Info)
            .style(ButtonStyle::Transparent)
            .aria_label("Run to Cursor")
            .tooltip(move |_, cx| {
                Tooltip::for_action_in("Run to Cursor", &RunToCursor, &focus_handle, cx)
            })
            .on_click(cx.listener(move |editor, _, window, cx| {
                let snapshot = editor.display_snapshot(cx);
                let line = DisplayPoint::new(row, 0).to_point(&snapshot).row;
                editor.run_to_line(line, window, cx);
            }))
    }
}

fn temporary_breakpoint() -> Breakpoint {
    Breakpoint {
        state: BreakpointState::Temporary,
        ..Breakpoint::new_standard()
    }
}

/// The breakpoint that a click on an empty line of the gutter sets, by the keys that are held.
pub(crate) fn breakpoint_for_click(modifiers: Modifiers) -> Breakpoint {
    if modifiers.alt {
        temporary_breakpoint()
    } else {
        Breakpoint::new_standard()
    }
}

/// The small editor of one breakpoint.
pub(crate) struct BreakpointPopup {
    editor: WeakEntity<Editor>,
    anchor: Anchor,
    title: SharedString,
    original: Breakpoint,
    enabled: bool,
    temporary: bool,
    condition: Entity<Editor>,
    log_message: Entity<Editor>,
    condition_is_supported: bool,
    log_is_supported: bool,
    is_done: bool,
    focus_handle: FocusHandle,
    _focus_out: Subscription,
}

impl BreakpointPopup {
    fn new(
        editor: WeakEntity<Editor>,
        anchor: Anchor,
        title: SharedString,
        breakpoint: Breakpoint,
        capabilities: Option<&Capabilities>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let condition_is_supported = capabilities
            .is_none_or(|capabilities| capabilities.supports_conditional_breakpoints == Some(true));
        let log_is_supported =
            capabilities.is_none_or(|capabilities| capabilities.supports_log_points == Some(true));
        let field = |text: Option<&str>,
                     placeholder: &str,
                     is_supported: bool,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            let text = text.unwrap_or_default().to_string();
            let placeholder = placeholder.to_string();
            cx.new(|cx| {
                let mut field = Editor::single_line(window, cx);
                field.set_text(text, window, cx);
                field.set_placeholder_text(&placeholder, window, cx);
                field.set_read_only(!is_supported);
                field
            })
        };
        let condition = field(
            breakpoint.condition.as_deref(),
            "Stop only when this is true",
            condition_is_supported,
            window,
            cx,
        );
        let log_message = field(
            breakpoint.message.as_deref(),
            "Log without stopping, {expression} is evaluated",
            log_is_supported,
            window,
            cx,
        );
        let focus_handle = cx.focus_handle();
        let focus_out = cx.on_focus_out(&focus_handle, window, |this, _, _, cx| {
            this.close(true, cx);
        });
        Self {
            editor,
            anchor,
            title,
            enabled: breakpoint.is_enabled(),
            temporary: breakpoint.state.is_temporary(),
            original: breakpoint,
            condition,
            log_message,
            condition_is_supported,
            log_is_supported,
            is_done: false,
            focus_handle,
            _focus_out: focus_out,
        }
    }

    fn properties(&self, cx: &App) -> Breakpoint {
        let text = |field: &Entity<Editor>| {
            let text = field.read(cx).text(cx);
            (!text.trim().is_empty()).then(|| text.into())
        };
        Breakpoint {
            message: text(&self.log_message),
            condition: text(&self.condition),
            hit_condition: self.original.hit_condition.clone(),
            state: BreakpointState::new(self.enabled, self.temporary),
        }
    }

    /// The breakpoint as it was edited, once. `None` when there is nothing to change.
    fn take_result(&mut self, cx: &mut Context<Self>) -> (Anchor, Option<Breakpoint>) {
        let was_done = std::mem::replace(&mut self.is_done, true);
        let properties = self.properties(cx);
        (
            self.anchor,
            (!was_done && properties != self.original).then_some(properties),
        )
    }

    fn close(&mut self, keeps: bool, cx: &mut Context<Self>) {
        if self.is_done {
            return;
        }
        let (anchor, properties) = self.take_result(cx);
        if keeps && let Some(properties) = properties {
            self.editor
                .update(cx, |editor, cx| {
                    editor.edit_breakpoint_at_anchor(
                        anchor,
                        properties.clone(),
                        BreakpointEditAction::Set(properties),
                        cx,
                    );
                })
                .log_err();
        }
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        self.close(true, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        self.close(false, cx);
    }

    /// Opens the Breakpoints dialog with this breakpoint selected.
    fn show_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(true, cx);
        let anchor = self.anchor;
        let editor = self.editor.clone();
        // The popup is gone by then, so that the action starts at the editor.
        window.defer(cx, move |window, cx| {
            editor
                .update(cx, |editor, cx| {
                    window.focus(&editor.focus_handle(cx), cx);
                    editor.change_selections(
                        SelectionEffects::no_scroll(),
                        window,
                        cx,
                        |selections| selections.select_ranges([anchor..anchor]),
                    );
                    if let Some(action) = cx
                        .build_action("feather_debug::ViewBreakpoints", None)
                        .log_err()
                    {
                        window.dispatch_action(action, cx);
                    }
                })
                .log_err();
        });
    }

    fn render_field(
        &self,
        label: &'static str,
        field: &Entity<Editor>,
        is_supported: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_1()
            .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().editor_background)
                    .child(field.clone()),
            )
            .when(!is_supported, |this| {
                this.child(
                    Label::new("The debug adapter of this session cannot do this.")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
    }
}

impl EventEmitter<DismissEvent> for BreakpointPopup {}

impl Focusable for BreakpointPopup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BreakpointPopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("breakpoint-popup")
            .key_context("FeatherBreakpointPopup")
            .track_focus(&self.focus_handle)
            .occlude()
            .elevation_2(cx)
            .w(rems(24.))
            .p_3()
            .gap_2()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .child(Label::new(self.title.clone()))
            .child(
                Checkbox::new("breakpoint-enabled", ToggleState::from(self.enabled))
                    .label("Enabled")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.enabled = state.selected();
                        cx.notify();
                    })),
            )
            .child(self.render_field(
                "Condition",
                &self.condition,
                self.condition_is_supported,
                cx,
            ))
            .child(self.render_field("Log message", &self.log_message, self.log_is_supported, cx))
            .child(
                Checkbox::new("breakpoint-temporary", ToggleState::from(self.temporary))
                    .label("Remove once hit")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.temporary = state.selected();
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("breakpoint-more", "More")
                            .tooltip(Tooltip::text("All Breakpoints (Ctrl+Shift+F8)"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.show_more(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("breakpoint-done", "Done")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.close(true, cx))),
                    ),
            )
    }
}
