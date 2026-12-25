//! Feather: a picture behind the code and the tool windows.
//!
//! A region of the window paints its background color, on it the picture with its opacity, and on
//! both what the region holds. While a region is drawn, [`ActiveTheme::theme`] gives a copy of the
//! theme whose backgrounds let the region show through. Everything outside of a region, and every
//! window without a picture, sees the theme as it is.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use collections::HashMap;
use gpui::{
    AnyElement, App, Bounds, ContentMask, Corners, Element, ElementId, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, Pixels, RenderImage, Rgba, Size, Window, WindowId,
    fill, point, px, size,
};

use crate::{ActiveTheme as _, GlobalTheme, Theme};

/// The most of the picture that a background of another color may cover. A color that would need
/// more is only approached.
const MOST_COVERED: f32 = 0.5;

/// A background this close to that of its region needs no layer. It is less than half a step of a
/// color channel.
const LEAST_COVERED: f32 = 0.5 / 255.0;

/// How the picture fills its frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackdropFill {
    /// One copy, as large as it is.
    Once,
    /// One copy that covers the whole frame.
    #[default]
    Scale,
    /// Copies side by side.
    Tile,
}

/// Where along one direction of the frame the picture lies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackdropSide {
    /// At the left or at the top.
    Start,
    /// In the middle.
    #[default]
    Middle,
    /// At the right or at the bottom.
    End,
}

/// One of the nine places of a single copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackdropPlace {
    /// From left to right.
    pub horizontal: BackdropSide,
    /// From top to bottom.
    pub vertical: BackdropSide,
}

/// A picture that is ready to be painted: mirrored, with its opacity in its pixels.
#[derive(Clone, Debug)]
pub struct Backdrop {
    /// The pixels.
    pub picture: Arc<RenderImage>,
    /// How it fills its frame.
    pub fill: BackdropFill,
    /// Where a copy lies that does not have the size of the frame.
    pub place: BackdropPlace,
}

/// The pictures of one window.
#[derive(Clone, Debug, Default)]
pub struct WindowBackdrops {
    /// Behind the editor and the tool windows.
    pub editor_and_tools: Option<Backdrop>,
    /// Where the editor would be while no file is open.
    pub empty_frame: Option<Backdrop>,
}

impl WindowBackdrops {
    fn is_empty(&self) -> bool {
        self.editor_and_tools.is_none() && self.empty_frame.is_none()
    }

    fn get(&self, area: BackdropArea) -> Option<&Backdrop> {
        if area.is_empty_frame() {
            self.empty_frame.as_ref()
        } else {
            self.editor_and_tools.as_ref()
        }
    }
}

/// What a region is, which decides about its picture and its background color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackdropArea {
    /// The code and everything else that has the background of the editor.
    Editor,
    /// A tool window.
    ToolWindow,
    /// The place of the editor while no file is open.
    EmptyFrame,
    /// The screen of a window without a project.
    Welcome,
}

impl BackdropArea {
    const ALL: [Self; 4] = [
        Self::Editor,
        Self::ToolWindow,
        Self::EmptyFrame,
        Self::Welcome,
    ];

    fn is_empty_frame(self) -> bool {
        matches!(self, Self::EmptyFrame | Self::Welcome)
    }

    fn background(self, theme: &Theme) -> Hsla {
        let colors = theme.colors();
        let background = match self {
            Self::Editor | Self::Welcome => colors.editor_background,
            Self::ToolWindow => colors.panel_background,
            Self::EmptyFrame => colors.background,
        };
        opaque(background)
    }
}

#[derive(Clone, Copy)]
struct ActiveRegion {
    area: BackdropArea,
    /// Known once the region is laid out.
    bounds: Bounds<Pixels>,
}

/// Part of [`GlobalTheme`], so that [`ActiveTheme::theme`] costs one check more and not a lookup.
#[derive(Default)]
pub(crate) struct Backdrops {
    windows: HashMap<WindowId, WindowBackdrops>,
    /// The part of each window that its picture fills.
    frames: RefCell<HashMap<WindowId, Bounds<Pixels>>>,
    /// The theme of each area, in the order of [`BackdropArea::ALL`]. `None` while no window has a
    /// picture.
    themes: Option<[Arc<Theme>; 4]>,
    /// The region that is being drawn.
    active: Cell<Option<ActiveRegion>>,
}

impl Backdrops {
    pub(crate) fn active_theme(&self) -> Option<&Arc<Theme>> {
        let active = self.active.get()?;
        let [editor, tool_window, empty_frame, welcome] = self.themes.as_ref()?;
        Some(match active.area {
            BackdropArea::Editor => editor,
            BackdropArea::ToolWindow => tool_window,
            BackdropArea::EmptyFrame => empty_frame,
            BackdropArea::Welcome => welcome,
        })
    }

    pub(crate) fn update_themes(&mut self, theme: &Theme) {
        self.themes = (!self.windows.is_empty())
            .then(|| BackdropArea::ALL.map(|area| Arc::new(see_through_theme(theme, area))));
    }
}

/// Sets or removes the pictures of a window.
pub fn set_window_backdrops(window_id: WindowId, backdrops: WindowBackdrops, cx: &mut App) {
    if backdrops.is_empty()
        && !cx
            .global::<GlobalTheme>()
            .backdrops
            .windows
            .contains_key(&window_id)
    {
        return;
    }
    GlobalTheme::update_backdrops(cx, |state| {
        if backdrops.is_empty() {
            state.windows.remove(&window_id);
            state.frames.borrow_mut().remove(&window_id);
        } else {
            state.windows.insert(window_id, backdrops);
        }
    });
    cx.refresh_windows();
}

/// The pictures of a window.
pub fn window_backdrops(window_id: WindowId, cx: &App) -> Option<&WindowBackdrops> {
    cx.try_global::<GlobalTheme>()?
        .backdrops
        .windows
        .get(&window_id)
}

/// Says which part of the window its picture fills. Called while the window is laid out, before
/// the regions in it are.
pub fn set_backdrop_frame(bounds: Bounds<Pixels>, window: &Window, cx: &App) {
    let window_id = window.window_handle().window_id();
    if window_backdrops(window_id, cx).is_some() {
        cx.global::<GlobalTheme>()
            .backdrops
            .frames
            .borrow_mut()
            .insert(window_id, bounds);
    }
}

fn active_region(cx: &App) -> Option<ActiveRegion> {
    cx.try_global::<GlobalTheme>()?.backdrops.active.get()
}

/// The region that is being drawn, when a picture lies behind it.
pub fn backdrop_area(cx: &App) -> Option<BackdropArea> {
    active_region(cx).map(|active| active.area)
}

/// What to paint for a background color that does not come from [`ActiveTheme::theme`], so that
/// the picture shows through it. The color itself where no picture is.
pub fn see_through(color: Hsla, cx: &App) -> Hsla {
    match backdrop_area(cx) {
        Some(area) => layer_over(area.background(cx.solid_theme()), color),
        None => color,
    }
}

/// Paints the background color of the region and its picture over whatever lies there, for lines
/// that stay in place while text moves under them. Paints nothing where no picture is.
///
/// Not inside of [`Window::paint_layer`]: a layer draws its pictures above its text.
pub fn paint_backdrop(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let Some(active) = active_region(cx) else {
        return;
    };
    let window_id = window.window_handle().window_id();
    let Some(backdrop) = window_backdrops(window_id, cx)
        .and_then(|backdrops| backdrops.get(active.area))
        .cloned()
    else {
        return;
    };
    let background = active.area.background(cx.solid_theme());
    let frame = if active.area.is_empty_frame() {
        active.bounds
    } else {
        cx.global::<GlobalTheme>()
            .backdrops
            .frames
            .borrow()
            .get(&window_id)
            .copied()
            .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), window.viewport_size()))
    };
    // A pixel of the picture is a pixel of the screen, as sharp as it can be.
    let scale_factor = window.scale_factor();
    let picture_size = backdrop
        .picture
        .size(0)
        .map(|length| px(length.0 as f32 / scale_factor));
    let copies = picture_copies(
        backdrop.fill,
        backdrop.place,
        frame,
        picture_size,
        bounds.intersect(&window.content_mask().bounds),
    );

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        window.paint_quad(fill(bounds, background));
        for copy in copies {
            // The whole copy behind a mask, not a part of it: a part is cut at full pixels of the
            // picture, and two regions beside each other would not meet.
            if let Err(error) = window.paint_image(
                copy,
                copy,
                Corners::default(),
                backdrop.picture.clone(),
                0,
                false,
            ) {
                log::error!("The background image cannot be painted: {error:#}");
                break;
            }
        }
    });
}

/// Where the copies of a picture lie that can be seen in `visible`.
pub fn picture_copies(
    fill: BackdropFill,
    place: BackdropPlace,
    frame: Bounds<Pixels>,
    picture_size: Size<Pixels>,
    visible: Bounds<Pixels>,
) -> Vec<Bounds<Pixels>> {
    if picture_size.width <= px(0.)
        || picture_size.height <= px(0.)
        || frame.size.width <= px(0.)
        || frame.size.height <= px(0.)
        || visible.size.width <= px(0.)
        || visible.size.height <= px(0.)
    {
        return Vec::new();
    }
    let placed = |copy_size: Size<Pixels>| {
        let offset = |side: BackdropSide, frame: Pixels, copy: Pixels| match side {
            BackdropSide::Start => px(0.),
            BackdropSide::Middle => (frame - copy) / 2.,
            BackdropSide::End => frame - copy,
        };
        Bounds::new(
            frame.origin
                + point(
                    offset(place.horizontal, frame.size.width, copy_size.width),
                    offset(place.vertical, frame.size.height, copy_size.height),
                ),
            copy_size,
        )
    };
    match fill {
        BackdropFill::Once => vec![placed(picture_size)],
        BackdropFill::Scale => {
            let scale = (frame.size.width / picture_size.width)
                .max(frame.size.height / picture_size.height);
            vec![placed(size(
                picture_size.width * scale,
                picture_size.height * scale,
            ))]
        }
        BackdropFill::Tile => {
            let first = |visible: Pixels, frame: Pixels, length: Pixels| {
                ((visible - frame) / length).floor().max(0.) as usize
            };
            let end = |visible: Pixels, frame: Pixels, length: Pixels| {
                ((visible - frame) / length).ceil().max(0.) as usize
            };
            let columns = first(visible.left(), frame.left(), picture_size.width)
                ..end(visible.right(), frame.left(), picture_size.width);
            let rows = first(visible.top(), frame.top(), picture_size.height)
                ..end(visible.bottom(), frame.top(), picture_size.height);
            rows.flat_map(|row| {
                columns.clone().map(move |column| {
                    Bounds::new(
                        frame.origin
                            + point(
                                picture_size.width * column as f32,
                                picture_size.height * row as f32,
                            ),
                        picture_size,
                    )
                })
            })
            .collect()
        }
    }
}

fn opaque(color: Hsla) -> Hsla {
    Hsla { a: 1.0, ..color }
}

/// The layer that turns `background` into `color` and hides as little as possible of what is
/// between the two. It has no alpha when both are the same, so that it does not matter how many
/// such backgrounds lie on each other.
fn layer_over(background: Hsla, color: Hsla) -> Hsla {
    let from = Rgba::from(opaque(background));
    let to = Rgba::from(opaque(color));
    let channels = [(from.r, to.r), (from.g, to.g), (from.b, to.b)];
    let covered = channels
        .iter()
        .map(|(from, to)| {
            if to > from {
                (to - from) / (1.0 - from)
            } else if to < from {
                (from - to) / from
            } else {
                0.0
            }
        })
        .fold(0.0, f32::max);
    if covered <= LEAST_COVERED {
        // The color stays, for those who only read its lightness.
        return Hsla { a: 0.0, ..color };
    }
    let covered = covered.min(MOST_COVERED);
    let [r, g, b] = channels.map(|(from, to)| (from + (to - from) / covered).clamp(0.0, 1.0));
    let layer = Hsla::from(Rgba {
        r,
        g,
        b,
        a: covered,
    });
    // A theme that lets the desktop through has such colors too.
    Hsla {
        a: covered * color.a,
        ..layer
    }
}

fn see_through_theme(theme: &Theme, area: BackdropArea) -> Theme {
    let background = area.background(theme);
    let mut theme = theme.clone();
    let colors = &mut theme.styles.colors;
    // Not `elevated_surface_background`, which menus and dialogs have, nor the backgrounds of rows
    // that stay in place while others move under them.
    for color in [
        &mut colors.background,
        &mut colors.surface_background,
        &mut colors.panel_background,
        &mut colors.editor_background,
        &mut colors.editor_gutter_background,
        &mut colors.editor_active_line_background,
        &mut colors.terminal_background,
        &mut colors.toolbar_background,
        &mut colors.tab_bar_background,
        &mut colors.tab_inactive_background,
        &mut colors.tab_active_background,
        &mut colors.scrollbar_track_background,
    ] {
        *color = layer_over(background, *color);
    }
    theme
}

#[derive(Clone, Copy)]
enum RegionKind {
    Outer(BackdropArea),
    Inner(BackdropArea),
    Solid,
}

/// An element that changes nothing about the layout of its child, and paints the picture of the
/// window behind it.
pub struct BackdropRegion {
    child: AnyElement,
    kind: RegionKind,
}

/// A part of the window with a picture behind it, when there is one.
pub fn backdrop_region(area: BackdropArea, child: impl IntoElement) -> BackdropRegion {
    BackdropRegion {
        child: child.into_any_element(),
        kind: RegionKind::Outer(area),
    }
}

/// A part of a region that has another background color, such as the console of a tool window. It
/// is nothing special outside of a region, for example in a dialog.
pub fn inner_backdrop_region(area: BackdropArea, child: impl IntoElement) -> BackdropRegion {
    BackdropRegion {
        child: child.into_any_element(),
        kind: RegionKind::Inner(area),
    }
}

/// Something that lies over a region, such as a menu. No picture shows through it.
pub fn solid_region(child: impl IntoElement) -> BackdropRegion {
    BackdropRegion {
        child: child.into_any_element(),
        kind: RegionKind::Solid,
    }
}

/// What a region does in the frame that is being drawn.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum RegionState {
    /// The child is drawn as if the region was not there.
    Unchanged,
    /// The child is drawn with the colors of the theme.
    Solid,
    /// The picture is painted, and the child is drawn on it.
    Painted(BackdropArea),
}

impl BackdropRegion {
    fn state(&self, window: &Window, cx: &App) -> RegionState {
        let current = backdrop_area(cx);
        let has_picture = |area| {
            window_backdrops(window.window_handle().window_id(), cx)
                .is_some_and(|backdrops| backdrops.get(area).is_some())
        };
        match self.kind {
            RegionKind::Outer(area) if has_picture(area) => RegionState::Painted(area),
            RegionKind::Inner(area)
                if current.is_some_and(|current| current != area && !current.is_empty_frame())
                    && has_picture(area) =>
            {
                RegionState::Painted(area)
            }
            RegionKind::Solid if current.is_some() => RegionState::Solid,
            _ => RegionState::Unchanged,
        }
    }

    fn draw<R>(
        &mut self,
        state: RegionState,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
        draw: impl FnOnce(&mut AnyElement, &mut Window, &mut App) -> R,
    ) -> R {
        let active = match state {
            RegionState::Unchanged => return draw(&mut self.child, window, cx),
            RegionState::Solid => None,
            RegionState::Painted(area) => Some(ActiveRegion { area, bounds }),
        };
        let previous = cx.global::<GlobalTheme>().backdrops.active.replace(active);
        let result = draw(&mut self.child, window, cx);
        cx.global::<GlobalTheme>().backdrops.active.set(previous);
        result
    }
}

impl IntoElement for BackdropRegion {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for BackdropRegion {
    type RequestLayoutState = RegionState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = self.state(window, cx);
        let layout_id = self.draw(state, Bounds::default(), window, cx, |child, window, cx| {
            child.request_layout(window, cx)
        });
        (layout_id, state)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.draw(*state, bounds, window, cx, |child, window, cx| {
            child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.draw(*state, bounds, window, cx, |child, window, cx| {
            if matches!(*state, RegionState::Painted(_)) {
                paint_backdrop(bounds, window, cx);
            }
            child.paint(window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{Context, Render, TestAppContext, div, prelude::*, rgb};

    use super::*;
    use crate::{LoadThemes, ThemeColorField};

    fn frame() -> Bounds<Pixels> {
        Bounds::new(point(px(10.), px(20.)), size(px(400.), px(200.)))
    }

    fn place(horizontal: BackdropSide, vertical: BackdropSide) -> BackdropPlace {
        BackdropPlace {
            horizontal,
            vertical,
        }
    }

    fn one_copy(
        fill: BackdropFill,
        place: BackdropPlace,
        picture_size: Size<Pixels>,
    ) -> Bounds<Pixels> {
        let copies = picture_copies(fill, place, frame(), picture_size, frame());
        assert_eq!(copies.len(), 1);
        copies[0]
    }

    #[test]
    fn a_single_copy_lies_in_each_of_the_nine_places() {
        use BackdropSide::{End, Middle, Start};
        let picture_size = size(px(100.), px(40.));
        for (horizontal, x) in [(Start, 10.), (Middle, 160.), (End, 310.)] {
            for (vertical, y) in [(Start, 20.), (Middle, 100.), (End, 180.)] {
                assert_eq!(
                    one_copy(
                        BackdropFill::Once,
                        place(horizontal, vertical),
                        picture_size
                    ),
                    Bounds::new(point(px(x), px(y)), picture_size),
                );
            }
        }
    }

    #[test]
    fn a_large_picture_is_cut_at_the_sides_away_from_its_place() {
        let picture_size = size(px(1000.), px(600.));
        let at_the_end = one_copy(
            BackdropFill::Once,
            place(BackdropSide::End, BackdropSide::End),
            picture_size,
        );
        assert_eq!(at_the_end.right(), frame().right());
        assert_eq!(at_the_end.bottom(), frame().bottom());
    }

    #[test]
    fn a_scaled_picture_covers_the_frame_and_keeps_its_shape() {
        for picture_size in [size(px(50.), px(50.)), size(px(900.), px(100.))] {
            let copy = one_copy(BackdropFill::Scale, BackdropPlace::default(), picture_size);
            assert!(copy.left() <= frame().left() && copy.right() >= frame().right());
            assert!(copy.top() <= frame().top() && copy.bottom() >= frame().bottom());
            let shape = picture_size.width / picture_size.height;
            assert!((copy.size.width / copy.size.height - shape).abs() < 1e-3);
        }
        let square = one_copy(
            BackdropFill::Scale,
            place(BackdropSide::Middle, BackdropSide::Start),
            size(px(50.), px(50.)),
        );
        assert_eq!(square.top(), frame().top());
        assert_eq!(square.size, size(px(400.), px(400.)));
    }

    #[test]
    fn only_the_visible_tiles_are_painted_and_they_start_at_the_frame() {
        let tile = size(px(100.), px(100.));
        let whole = picture_copies(
            BackdropFill::Tile,
            BackdropPlace::default(),
            frame(),
            tile,
            frame(),
        );
        assert_eq!(whole.len(), 8);
        assert_eq!(whole[0].origin, frame().origin);

        let part = Bounds::new(point(px(120.), px(130.)), size(px(20.), px(10.)));
        assert_eq!(
            picture_copies(
                BackdropFill::Tile,
                BackdropPlace::default(),
                frame(),
                tile,
                part
            ),
            [Bounds::new(point(px(110.), px(120.)), tile)],
        );
    }

    #[test]
    fn a_picture_or_frame_without_a_size_paints_nothing() {
        let picture_size = size(px(100.), px(40.));
        let nothing = Bounds::new(frame().origin, size(px(0.), px(0.)));
        for fill in [BackdropFill::Once, BackdropFill::Scale, BackdropFill::Tile] {
            let copies = |frame, picture_size, visible| {
                picture_copies(fill, BackdropPlace::default(), frame, picture_size, visible)
            };
            assert!(copies(nothing, picture_size, frame()).is_empty());
            assert!(copies(frame(), size(px(0.), px(9.)), frame()).is_empty());
            assert!(copies(frame(), picture_size, nothing).is_empty());
        }
    }

    fn blended(background: Hsla, layer: Hsla) -> Rgba {
        Rgba::from(background).blend(Rgba::from(layer))
    }

    fn assert_close(left: Rgba, right: Rgba) {
        for (left, right) in [(left.r, right.r), (left.g, right.g), (left.b, right.b)] {
            assert!((left - right).abs() < 0.005, "{left} is not {right}");
        }
    }

    #[test]
    fn a_layer_gives_the_color_that_it_stands_for() {
        // The editor and the tab bar of a dark and of a light theme.
        for (background, color) in [
            (0x263238, 0x1e272c),
            (0x1e272c, 0x263238),
            (0xfafafa, 0xeeeeee),
        ] {
            let (background, color) = (Hsla::from(rgb(background)), Hsla::from(rgb(color)));
            let layer = layer_over(background, color);
            assert!(layer.a > 0.0 && layer.a < 0.3, "{layer:?}");
            assert_close(blended(background, layer), Rgba::from(color));
        }
    }

    #[test]
    fn a_layer_of_the_same_color_is_not_there() {
        let color = Hsla::from(rgb(0x263238));
        assert_eq!(layer_over(color, color), Hsla { a: 0.0, ..color });
        // A color that lets the desktop through is the same color.
        assert_eq!(layer_over(color, color.opacity(0.4)).a, 0.0);
    }

    #[test]
    fn no_layer_covers_more_than_half_of_the_picture() {
        let layer = layer_over(Hsla::from(rgb(0xeeeeee)), Hsla::from(rgb(0xffffff)));
        assert_eq!(layer.a, MOST_COVERED);
        let result = blended(Hsla::from(rgb(0xeeeeee)), layer);
        assert!(result.r > 0.94 && result.r < 1.0);
    }

    #[test]
    fn text_and_popups_keep_their_colors() {
        let theme = crate::fallback_themes::zed_default_themes()
            .themes
            .remove(0);
        for area in BackdropArea::ALL {
            let changed = see_through_theme(&theme, area);
            for (field, color) in theme.colors().iter() {
                if matches!(
                    field,
                    ThemeColorField::Text
                        | ThemeColorField::EditorForeground
                        | ThemeColorField::ElevatedSurfaceBackground
                        | ThemeColorField::EditorSubheaderBackground
                        | ThemeColorField::PanelOverlayBackground
                        | ThemeColorField::StatusBarBackground
                        | ThemeColorField::TitleBarBackground
                ) {
                    assert_eq!(changed.colors().color(field), color, "{field:?}");
                }
            }
            assert_eq!(changed.syntax(), theme.syntax());
            assert_eq!(changed.status(), theme.status());
        }
    }

    /// Keeps the backgrounds that its parts see while they are drawn.
    struct Probe {
        seen: Rc<RefCell<Vec<Hsla>>>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let probe = || {
                let seen = self.seen.clone();
                gpui::canvas(
                    |_, _, _| {},
                    move |_, _, _, cx| {
                        seen.borrow_mut()
                            .push(cx.theme().colors().editor_background)
                    },
                )
                .size_4()
            };
            div()
                .child(probe())
                .child(backdrop_region(BackdropArea::Editor, probe()))
                .child(backdrop_region(
                    BackdropArea::ToolWindow,
                    div()
                        .child(solid_region(probe()))
                        .child(inner_backdrop_region(BackdropArea::Editor, probe())),
                ))
                .child(inner_backdrop_region(BackdropArea::Editor, probe()))
                .child(probe())
        }
    }

    #[gpui::test]
    fn only_a_region_with_a_picture_sees_other_colors(cx: &mut TestAppContext) {
        cx.update(|cx| crate::init(LoadThemes::JustBase, cx));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view(|_, _| Probe { seen: seen.clone() });
        cx.run_until_parked();
        let solid = cx.update(|_, cx| cx.theme().clone());
        let own = solid.colors().editor_background;
        assert!(!seen.borrow().is_empty());
        assert!(seen.borrow().iter().all(|color| *color == own));

        let set = |picture: Option<Backdrop>, cx: &mut gpui::VisualTestContext| {
            seen.borrow_mut().clear();
            cx.update(|window, cx| {
                set_window_backdrops(
                    window.window_handle().window_id(),
                    WindowBackdrops {
                        editor_and_tools: picture,
                        empty_frame: None,
                    },
                    cx,
                )
            });
            cx.run_until_parked();
            seen.borrow().clone()
        };
        let backdrop = Backdrop {
            picture: Arc::new(RenderImage::new(Vec::new())),
            fill: BackdropFill::Scale,
            place: BackdropPlace::default(),
        };
        let through = Hsla { a: 0.0, ..own };
        let with_picture = set(Some(backdrop), cx);
        assert_eq!(
            with_picture.get(..6),
            Some([own, through, own, through, own, own].as_slice())
        );
        cx.update(|_, cx| {
            // Outside of a frame it is the same theme, and not a copy.
            assert!(Arc::ptr_eq(cx.theme(), &solid));
        });

        assert!(set(None, cx).iter().all(|color| *color == own));
        cx.update(|_, cx| {
            assert!(Arc::ptr_eq(cx.theme(), &solid));
            assert!(cx.global::<GlobalTheme>().backdrops.themes.is_none());
        });
    }
}
