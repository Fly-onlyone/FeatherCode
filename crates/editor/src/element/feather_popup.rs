//! Feather: the floating popup of the editor, and what the mouse does for the debugger in the
//! gutter and in the text.

use collections::HashMap;
use dap::debugger_settings::DebuggerSettings;
use gpui::{
    AnyElement, App, AvailableSpace, Context, IntoElement as _, MouseDownEvent, ParentElement as _,
    Pixels, Window, anchored, deferred, point, px, size,
};
use multi_buffer::MultiBufferRow;
use settings::Settings as _;
use text::Bias;
use util::ResultExt as _;

use super::{EditorElement, Gutter, LineNumberLayout, PositionMap, SplitSide};
use crate::{
    Editor, EditorSnapshot, RowExt as _, SelectionEffects, ToPoint as _, display_map::DisplayRow,
};

impl EditorElement {
    /// The popup of [`Editor::show_popup_at_caret`] and of a breakpoint.
    pub(super) fn layout_feather_popup(
        &self,
        editor_snapshot: &EditorSnapshot,
        content_origin: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let (view, position) = self.editor.update(cx, |editor, cx| {
            let popup = editor.feather_popup.as_ref()?;
            let (view, source, offset) = (popup.view.clone(), popup.source, popup.offset);
            let source_point = editor.to_pixel_point(source, editor_snapshot, window, cx)?;
            Some((view, content_origin + source_point + offset))
        })?;
        let mut element = deferred(
            anchored()
                .position(position)
                .child(view)
                .anchor(gpui::Anchor::TopLeft)
                .snap_to_window_with_margin(px(8.)),
        )
        .with_priority(1)
        .into_any_element();
        element.prepaint_as_root(position, AvailableSpace::min_size(), window, cx);
        Some(element)
    }

    /// The button that runs the paused program up to the line under the pointer. It stands before
    /// the line numbers, after the mark of a breakpoint.
    pub(super) fn layout_run_to_cursor(
        &self,
        gutter: &Gutter<'_>,
        row: DisplayRow,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if self.split_side == Some(SplitSide::Left)
            || !gutter.range.contains(&row)
            || gutter.dimensions.left_padding == Pixels::ZERO
        {
            return None;
        }
        let mut button = self.editor.update(cx, |editor, cx| {
            editor.render_run_to_cursor(row, cx).into_any_element()
        });
        let available_space = size(
            AvailableSpace::MinContent,
            AvailableSpace::Definite(gutter.line_height),
        );
        let button_size = button.layout_as_root(available_space, window, cx);
        // A click must reach either this button or the mark of a breakpoint, which starts where
        // `Gutter::prepaint_button` puts it.
        let mark_end = Self::gutter_strip_width(gutter.line_height, cx)
            + gutter
                .dimensions
                .git_blame_entries_width
                .unwrap_or_default()
            + px(2.)
            + button_size.width;
        let x = (gutter.dimensions.left_padding - button_size.width).max(mark_end);
        let y =
            Pixels::from((row.as_f64() - gutter.scroll_position.y) * f64::from(gutter.line_height))
                + (gutter.line_height - button_size.height) / 2.;
        button.prepaint_as_root(
            gutter.hitbox.origin + point(x, y),
            available_space,
            window,
            cx,
        );
        Some(button)
    }

    /// The row where "Run to Cursor" is offered, after the pointer has moved.
    pub(super) fn update_run_to_cursor_row(
        editor: &mut Editor,
        row: Option<DisplayRow>,
        cx: &mut Context<Editor>,
    ) {
        let row = row.filter(|_| editor.debugger_is_paused(cx));
        if editor.run_to_cursor_row != row {
            editor.run_to_cursor_row = row;
            cx.notify();
        }
    }

    /// A click that belongs to the debugger. `true` when it was one.
    pub(super) fn debugger_mouse_down(
        editor: &mut Editor,
        event: &MouseDownEvent,
        position_map: &PositionMap,
        line_numbers: &HashMap<MultiBufferRow, LineNumberLayout>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> bool {
        if !editor.debugger_is_paused(cx) || event.click_count != 1 {
            return false;
        }
        let modifiers = event.modifiers;
        if position_map.gutter_hitbox.is_hovered(window) {
            if modifiers.modified()
                || !DebuggerSettings::get_global(cx).run_to_cursor_on_line_number_click
            {
                return false;
            }
            let row = line_numbers.iter().find_map(|(row, layout)| {
                layout
                    .segments
                    .iter()
                    .any(|segment| {
                        segment
                            .hitbox
                            .as_ref()
                            .is_some_and(|hitbox| hitbox.is_hovered(window))
                    })
                    .then_some(row.0)
            });
            let Some(row) = row else {
                return false;
            };
            editor.run_to_line(row, window, cx);
            return true;
        }
        // Alt and a click evaluate what is there.
        if !position_map.text_hitbox.is_hovered(window)
            || !modifiers.alt
            || modifiers.shift
            || modifiers.control
            || modifiers.platform
        {
            return false;
        }
        let display_point = position_map
            .point_for_position(event.position)
            .nearest_valid;
        let anchor = position_map
            .snapshot
            .display_point_to_anchor(display_point, Bias::Left);
        let snapshot = position_map.snapshot.buffer_snapshot();
        let clicked = anchor.to_point(snapshot);
        let is_in_selection = {
            let selection = editor.selections.newest_anchor();
            let start = selection.start.to_point(snapshot);
            let end = selection.end.to_point(snapshot);
            start != end && start <= clicked && clicked <= end
        };
        let Some(action) = cx
            .build_action("feather_debug::QuickEvaluate", None)
            .log_err()
        else {
            return false;
        };
        window.focus(&gpui::Focusable::focus_handle(editor, cx), cx);
        if !is_in_selection {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
                selections.select_ranges([anchor..anchor])
            });
        }
        window.dispatch_action(action, cx);
        true
    }
}
