//! What of the title bar fits into the window. A large zoom makes a window narrow in rems, and
//! then the names are cut first and the buttons that are used less give way.

use std::ops::Range;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Rems, Style, Window, px, size,
};

const LONGEST_NAME: usize = 40;
const SHORTEST_NAME: usize = 6;
/// The characters of each of the three names that one more rem of the window has room for.
const CHARACTERS_PER_REM: f32 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleBarRoom {
    /// Settings, and what the user added to the toolbar.
    pub shows_settings: bool,
    pub shows_new_session: bool,
    pub shows_search: bool,
    /// The most characters of the name of the project, the branch and the run configuration.
    pub name_length: usize,
}

impl TitleBarRoom {
    pub fn of(window: &Window) -> Self {
        Self::for_width(window.viewport_size().width / window.rem_size())
    }

    /// For a window that is `width` rems wide.
    pub fn for_width(width: f32) -> Self {
        let shows_settings = width >= 46.;
        let shows_new_session = width >= 44.;
        let shows_search = width >= 36.;
        // What the buttons shown and the buttons of the window take, without the names.
        let taken = if shows_settings {
            38.
        } else if shows_new_session {
            35.5
        } else if shows_search {
            27.
        } else {
            24.5
        };
        let name_length = ((width - taken) * CHARACTERS_PER_REM) as usize;
        Self {
            shows_settings,
            shows_new_session,
            shows_search,
            name_length: name_length.clamp(SHORTEST_NAME, LONGEST_NAME),
        }
    }
}

/// Draws its parts in a row, at the width that the row around it has left for them. Where that is
/// too little for all of them as they are, the longer ones get shorter, down to `least_width`
/// each. Where even that has no room, whole parts are left out, from the start first and the one
/// to keep last. So no name is cut in the middle of a letter. A part has to fill the width that it
/// gets, and what of it can get shorter does so by itself.
pub struct FittingParts {
    parts: Vec<AnyElement>,
    least_width: Rems,
    /// The part that is left out last. The last one without it.
    kept_part: Option<usize>,
    /// The parts that are drawn.
    shown: Range<usize>,
}

impl FittingParts {
    pub fn new(parts: impl IntoIterator<Item = impl IntoElement>, least_width: Rems) -> Self {
        Self {
            parts: parts
                .into_iter()
                .map(IntoElement::into_any_element)
                .collect(),
            least_width,
            kept_part: None,
            shown: 0..0,
        }
    }

    /// Keeps this part longest, such as the one that has the focus.
    pub fn keeping(mut self, part: Option<usize>) -> Self {
        self.kept_part = part;
        self
    }
}

/// Which parts are drawn in `room` and how wide each of them is, from their widths where there is
/// room enough.
fn fitting_parts(
    room: Pixels,
    natural_widths: &[Pixels],
    least_width: Pixels,
    kept_part: usize,
) -> (Range<usize>, Vec<Pixels>) {
    // Half a pixel for the rounding of the layout.
    let room = room + px(0.5);
    let least_widths = natural_widths
        .iter()
        .map(|width| (*width).min(least_width))
        .collect::<Vec<_>>();
    let total = |widths: &[Pixels], shown: &Range<usize>| -> Pixels {
        widths.iter().take(shown.end).skip(shown.start).sum()
    };

    let mut shown = 0..natural_widths.len();
    while !shown.is_empty() && total(&least_widths, &shown) > room {
        if shown.start < kept_part {
            shown.start += 1;
        } else if shown.end > kept_part + 1 {
            shown.end -= 1;
        } else {
            shown.end = shown.start;
        }
    }

    let natural_total = total(natural_widths, &shown);
    let least_total = total(&least_widths, &shown);
    let widths = if natural_total <= room {
        natural_widths.to_vec()
    } else {
        // All give up the same share of what they have over the least width.
        let share = ((room - px(0.5) - least_total) / (natural_total - least_total)).max(0.);
        natural_widths
            .iter()
            .zip(&least_widths)
            .map(|(natural, least)| *least + (*natural - *least) * share)
            .collect()
    };
    (shown, widths)
}

impl IntoElement for FittingParts {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FittingParts {
    /// The width of each part where there is room enough.
    type RequestLayoutState = Vec<Pixels>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let natural = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let sizes = self
            .parts
            .iter_mut()
            .map(|part| part.layout_as_root(natural, window, cx))
            .collect::<Vec<_>>();
        let natural_widths = sizes.iter().map(|size| size.width).collect::<Vec<_>>();

        let mut style = Style::default();
        style.size.width = natural_widths.iter().sum::<Pixels>().into();
        style.size.height = sizes
            .iter()
            .fold(Pixels::ZERO, |height, size| height.max(size.height))
            .into();
        style.min_size.width = px(0.).into();
        (window.request_layout(style, [], cx), natural_widths)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        natural_widths: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (shown, widths) = fitting_parts(
            bounds.size.width,
            natural_widths,
            self.least_width.to_pixels(window.rem_size()),
            self.kept_part
                .unwrap_or(natural_widths.len().saturating_sub(1)),
        );
        let mut origin = bounds.origin;
        for (part, width) in self
            .parts
            .iter_mut()
            .zip(widths)
            .take(shown.end)
            .skip(shown.start)
        {
            part.prepaint_as_root(
                origin,
                size(width, bounds.size.height).map(AvailableSpace::Definite),
                window,
                cx,
            );
            origin.x += width;
        }
        self.shown = shown;
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for part in self
            .parts
            .iter_mut()
            .take(self.shown.end)
            .skip(self.shown.start)
        {
            part.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_names_are_cut_first_and_then_buttons_give_way() {
        // 1920 pixels at the usual size: everything is as it was.
        let usual = TitleBarRoom::for_width(120.);
        assert!(usual.shows_settings && usual.shows_new_session && usual.shows_search);
        assert_eq!(usual.name_length, LONGEST_NAME);

        // 1024 pixels at 125 percent: only the names are shorter.
        let narrow = TitleBarRoom::for_width(51.);
        assert!(narrow.shows_settings && narrow.shows_new_session && narrow.shows_search);
        assert!(narrow.name_length < 20);

        // 1024 pixels at 150 percent.
        let narrower = TitleBarRoom::for_width(42.6);
        assert!(!narrower.shows_settings && !narrower.shows_new_session);
        assert!(narrower.shows_search);

        // 1024 pixels at 200 percent.
        let narrowest = TitleBarRoom::for_width(32.);
        assert!(!narrowest.shows_search);
        assert_eq!(narrowest.name_length, SHORTEST_NAME);
    }

    #[test]
    fn test_parts_are_shortened_and_then_left_out_from_the_start() {
        let widths = [px(100.), px(40.), px(160.)];
        let fit = |room: f32, kept: usize| {
            let (shown, widths) = fitting_parts(px(room), &widths, px(60.), kept);
            let widths = widths
                .into_iter()
                .take(shown.end)
                .skip(shown.start)
                .collect::<Vec<_>>();
            (shown, widths)
        };
        assert_eq!(fit(300., 2), (0..3, vec![px(100.), px(40.), px(160.)]));
        // Half of what is over 60 pixels each, and the short part stays as it is.
        assert_eq!(fit(230., 2), (0..3, vec![px(80.), px(40.), px(110.)]));
        assert_eq!(fit(100., 2), (1..3, vec![px(40.), px(60.)]));
        assert_eq!(fit(80., 2), (2..3, vec![px(80.)]));
        assert_eq!(fit(50., 2).0, 2..2);
        // The part with the focus stays, and the end gives way to it.
        assert_eq!(fit(100., 0), (0..2, vec![px(60.), px(40.)]));
    }
}
