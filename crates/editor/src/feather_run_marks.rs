//! Feather: run marks in the gutter for things that are not tasks, such as the requests of an
//! `.http` file.

use crate::{
    Anchor, Editor, EditorSnapshot,
    display_map::{DisplayPoint, DisplayRow, ToDisplayPoint as _},
};
use gpui::{App, ClickEvent, Context, Focusable as _, SharedString, Window};
use multi_buffer::{MultiBufferRow, ToPoint as _};
use std::{ops::Range, rc::Rc};
use text::Point;
use ui::{
    ButtonCommon as _, Clickable as _, Color, IconButton, IconButtonShape, IconName, IconSize,
    Tooltip,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMarkState {
    Ready,
    Running,
    Passed,
    Failed,
}

/// A button in the gutter. An [`Addon`](crate::Addon) gives them.
#[derive(Clone)]
pub struct RunMark {
    pub position: Anchor,
    pub state: RunMarkState,
    pub label: SharedString,
    /// Called while the editor is updated, so it must not read the editor at once.
    pub on_click: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl Editor {
    /// The rows that get a mark. A mark inside a fold is hidden, one on its first line is not.
    pub(crate) fn run_mark_rows(
        &self,
        range: &Range<Point>,
        snapshot: &EditorSnapshot,
        cx: &App,
    ) -> Vec<DisplayRow> {
        self.addons
            .values()
            .flat_map(|addon| addon.run_marks(cx))
            .filter_map(|mark| {
                let point = mark.position.to_point(snapshot.buffer_snapshot());
                // A large file has many marks, and few of them can be seen.
                if point < range.start || range.end < point {
                    return None;
                }
                let is_hidden = snapshot.is_line_folded(MultiBufferRow(point.row))
                    && point
                        .row
                        .checked_sub(1)
                        .is_some_and(|row| snapshot.is_line_folded(MultiBufferRow(row)));
                (!is_hidden).then(|| point.to_display_point(snapshot).row())
            })
            .collect()
    }

    pub(crate) fn render_run_mark(
        &self,
        row: DisplayRow,
        cx: &mut Context<Self>,
    ) -> Option<IconButton> {
        let marks: Vec<RunMark> = self
            .addons
            .values()
            .flat_map(|addon| addon.run_marks(cx))
            .collect();
        if marks.is_empty() {
            return None;
        }
        let snapshot = self.display_snapshot(cx);
        let buffer_row = DisplayPoint::new(row, 0).to_point(&snapshot).row;
        let mark = marks.into_iter().find(|mark| {
            mark.position.to_point(snapshot.buffer_snapshot()).row == buffer_row
                && mark.position.to_display_point(&snapshot).row() == row
        })?;
        let (icon, color) = match mark.state {
            RunMarkState::Ready => (IconName::PlayOutlined, Color::Success),
            RunMarkState::Running => (IconName::PlayOutlined, Color::Accent),
            RunMarkState::Passed => (IconName::Check, Color::Success),
            RunMarkState::Failed => (IconName::XCircle, Color::Error),
        };
        let on_click = mark.on_click;
        Some(
            IconButton::new(("run_mark", row.0 as usize), icon)
                .shape(IconButtonShape::Square)
                .icon_size(IconSize::XSmall)
                .icon_color(color)
                .aria_label(mark.label.clone())
                .tooltip(Tooltip::text(mark.label))
                .on_click(cx.listener(move |editor, _: &ClickEvent, window, cx| {
                    window.focus(&editor.focus_handle(cx), cx);
                    on_click(window, cx);
                })),
        )
    }
}
