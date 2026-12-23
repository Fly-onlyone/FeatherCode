//! Feather: checkboxes at the left of the gutter, with which the Commit window lets the user choose
//! chunks and lines of a diff.

use crate::{
    Editor, EditorSnapshot, GutterDimensions, RowExt as _, RowInfo, display_map::DisplayRow,
};
use gpui::{AnyElement, App, AvailableSpace, Entity, Hitbox, Pixels, Window, point, px, size};
use std::rc::Rc;

/// What an [`Addon`](crate::Addon) shows for the rows of its editor.
pub trait GutterChecks {
    fn width(&self, cx: &App) -> Pixels;

    /// Called while the editor is drawn. `previous` is the visible row above this one.
    fn render(
        &self,
        row: &RowInfo,
        previous: Option<&RowInfo>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement>;
}

impl Editor {
    fn gutter_checks(&self) -> Option<Rc<dyn GutterChecks>> {
        self.addons.values().find_map(|addon| addon.gutter_checks())
    }

    pub(crate) fn gutter_checks_width(&self, cx: &App) -> Pixels {
        self.gutter_checks()
            .map_or(px(0.), |checks| checks.width(cx))
    }
}

impl EditorSnapshot {
    /// The checkboxes share the column of the blame entries, so that everything else in the gutter
    /// moves out of their way.
    pub(crate) fn blame_column_width(&self, blame_entries_width: Option<Pixels>) -> Option<Pixels> {
        if self.gutter_checks_width > px(0.) {
            Some(blame_entries_width.unwrap_or_default() + self.gutter_checks_width)
        } else {
            blame_entries_width
        }
    }
}

/// Adds the checkboxes to the elements that are drawn like blame entries.
pub(crate) fn layout_gutter_checks(
    editor: &Entity<Editor>,
    blame_entries: Option<Vec<AnyElement>>,
    row_infos: &[RowInfo],
    start_row: DisplayRow,
    scroll_top: f64,
    line_height: Pixels,
    gutter_hitbox: &Hitbox,
    gutter_dimensions: &GutterDimensions,
    window: &mut Window,
    cx: &mut App,
) -> Option<Vec<AnyElement>> {
    let Some(checks) = editor.read(cx).gutter_checks() else {
        return blame_entries;
    };
    let width = checks.width(cx);
    let left = gutter_dimensions
        .git_blame_entries_width
        .unwrap_or_default()
        - width
        + px(4.);
    let mut elements = blame_entries.unwrap_or_default();
    for (index, row) in row_infos.iter().enumerate() {
        let previous = index
            .checked_sub(1)
            .and_then(|previous| row_infos.get(previous));
        let Some(mut element) = checks.render(row, previous, window, cx) else {
            continue;
        };
        let top =
            line_height * (DisplayRow(start_row.0 + index as u32).as_f64() - scroll_top) as f32;
        element.prepaint_as_root(
            gutter_hitbox.origin + point(left, top),
            size(
                AvailableSpace::Definite(width),
                AvailableSpace::Definite(line_height),
            ),
            window,
            cx,
        );
        elements.push(element);
    }
    Some(elements)
}
