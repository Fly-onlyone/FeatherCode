use gpui::{
    AnyElement, AnyView, AvailableSpace, Bounds, ClickEvent, FontWeight, GlobalElementId,
    InspectorElementId, LayoutId, Point, Role, Size, Style, point, size,
};
use smallvec::SmallVec;

use crate::{Metrics, focus_ring, hover_state_layer, prelude::*};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>;

/// What the start of a header keeps before an action gives way, enough for a few letters of a
/// title.
const LEAST_START_WIDTH: Rems = rems(3.5);

/// The row at the top of a tool window: its title, its tabs, a field for a filter and, at the
/// right end, its actions. All tool windows share the height and the insets.
///
/// In a narrow tool window the minor actions give way first, then the title is cut short, and then
/// the other actions give way, the last one first. An action is drawn whole or not at all. The
/// action that was added last always stays.
#[derive(IntoElement, RegisterComponent)]
pub struct ToolWindowHeader {
    id: ElementId,
    title: Option<SharedString>,
    tabs: SmallVec<[ToolWindowTab; 2]>,
    children: SmallVec<[AnyElement; 2]>,
    actions: SmallVec<[AnyElement; 4]>,
    /// The actions that give way in a narrow tool window. They stand after the first
    /// `minor_position` of `actions`.
    minor_actions: SmallVec<[AnyElement; 4]>,
    minor_position: usize,
    has_divider: bool,
}

impl ToolWindowHeader {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            title: None,
            tabs: SmallVec::new(),
            children: SmallVec::new(),
            actions: SmallVec::new(),
            minor_actions: SmallVec::new(),
            minor_position: 0,
            has_divider: true,
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn tab(mut self, tab: ToolWindowTab) -> Self {
        self.tabs.push(tab);
        self
    }

    pub fn tabs(mut self, tabs: impl IntoIterator<Item = ToolWindowTab>) -> Self {
        self.tabs.extend(tabs);
        self
    }

    /// Adds an element at the right end. The one that is added last stays in view in a tool
    /// window of any width, so Options and Hide go there, as one element.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    pub fn actions(mut self, actions: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.actions
            .extend(actions.into_iter().map(IntoElement::into_any_element));
        self
    }

    /// Like [`Self::action`], for a button that gives way before the title is cut short. What it
    /// does has to be in a menu too. The minor actions of a header stand together, where the first
    /// of them was added.
    pub fn minor_action(mut self, action: impl IntoElement) -> Self {
        if self.minor_actions.is_empty() {
            self.minor_position = self.actions.len();
        }
        self.minor_actions.push(action.into_any_element());
        self
    }

    /// For a header directly over a bar that has a line of its own.
    pub fn without_divider(mut self) -> Self {
        self.has_divider = false;
        self
    }

    /// The height of the header, with its line.
    pub fn height(cx: &App) -> Rems {
        Metrics::get(cx).header_height.rems()
    }

    /// A button for [`Self::action`].
    pub fn button(id: impl Into<ElementId>, icon: IconName) -> IconButton {
        IconButton::new(id, icon)
            .size(ButtonSize::Default)
            .width(ButtonSize::Default.rems())
            .icon_size(IconSize::Medium)
    }
}

impl ParentElement for ToolWindowHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for ToolWindowHeader {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        // A tab brings its own inset.
        let starts_with_tab = self.title.is_none() && !self.tabs.is_empty();
        let has_minor_actions = !self.minor_actions.is_empty();
        let has_start = self.title.is_some() || !self.tabs.is_empty() || !self.children.is_empty();

        let mut actions = self.actions;
        let end_action = actions.pop();
        let minor_position = self.minor_position.min(actions.len());
        let mut actions = actions
            .into_iter()
            .map(|action| (action, false))
            .collect::<SmallVec<[(AnyElement, bool); 8]>>();
        actions.insert_many(
            minor_position,
            self.minor_actions.into_iter().map(|action| (action, true)),
        );

        let start = h_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .gap(metrics.action_gap.rems())
            .when_some(self.title, |this, title| {
                this.child(
                    div()
                        .min_w_0()
                        .debug_selector(|| "tool-window-title".into())
                        .child(
                            Label::new(title)
                                .size(metrics.bar_label_size())
                                .weight(FontWeight::SEMIBOLD)
                                .truncate(),
                        ),
                )
            })
            .when(!self.tabs.is_empty(), |this| {
                this.child(
                    h_flex()
                        .id("tool-window-tabs")
                        .h_full()
                        .min_w_0()
                        .overflow_x_scroll()
                        .children(self.tabs),
                )
            })
            .when(!self.children.is_empty(), |this| {
                let children = h_flex()
                    .h_full()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(metrics.row_icon_gap.rems())
                    .children(self.children);
                // Beside minor actions the start is measured by what it holds.
                this.child(match has_minor_actions {
                    true => children,
                    false => children.flex_1(),
                })
            });

        let row = HeaderRow {
            start: start.into_any_element(),
            least_start_width: match has_start {
                true => LEAST_START_WIDTH.to_pixels(window.rem_size()),
                false => Pixels::ZERO,
            },
            actions,
            end_action,
            gap: metrics.action_gap.rems().to_pixels(window.rem_size()),
        };

        h_flex()
            .id(self.id)
            .flex_none()
            .w_full()
            .h(Self::height(cx))
            .pr(metrics.header_inset_end.rems())
            .when(!starts_with_tab, |this| {
                this.pl(metrics.header_inset.rems())
            })
            .when(self.has_divider, |this| {
                this.border_b_1()
                    .border_color(cx.theme().colors().border_variant)
            })
            .child(row)
    }
}

/// What a [`ToolWindowHeader`] holds, placed by the room that there is. Flexbox cannot leave out
/// an element that has no room: it cuts it off.
struct HeaderRow {
    start: AnyElement,
    least_start_width: Pixels,
    /// In the order in which they stand, each with whether it is minor.
    actions: SmallVec<[(AnyElement, bool); 8]>,
    /// The action that is never left out.
    end_action: Option<AnyElement>,
    gap: Pixels,
}

/// Which of the actions of a header have room in `room`, beside its start. Each comes with its
/// width, the gap before it included, and with whether it is minor. The minor ones give way first,
/// while the start stays `whole_start` wide. Then the start gets shorter, down to `least_start`,
/// and only then do the other actions give way, the last one first.
fn fitting_actions(
    room: Pixels,
    whole_start: Pixels,
    least_start: Pixels,
    actions: &[(Pixels, bool)],
) -> SmallVec<[bool; 8]> {
    let mut shown: SmallVec<[bool; 8]> = SmallVec::from_elem(false, actions.len());
    // What is left of the room, if all actions of the kind fit.
    let mut show = |shows_minor: bool, mut left: Pixels| {
        for ((width, is_minor), shown) in actions.iter().zip(shown.iter_mut()) {
            if *is_minor != shows_minor {
                continue;
            }
            if *width > left {
                return None;
            }
            left -= *width;
            *shown = true;
        }
        Some(left)
    };
    if let Some(left) = show(false, room - least_start) {
        show(true, left + least_start - whole_start);
    }
    shown
}

impl IntoElement for HeaderRow {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for HeaderRow {
    type RequestLayoutState = ();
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
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let natural = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let gap = self.gap;

        let end_size = self
            .end_action
            .as_mut()
            .map(|action| action.layout_as_root(natural, window, cx));
        let sizes = self
            .actions
            .iter_mut()
            .map(|(action, _)| action.layout_as_root(natural, window, cx))
            .collect::<SmallVec<[Size<Pixels>; 8]>>();

        // Minor actions leave the title whole, up to a share that leaves the others theirs.
        let whole_start = if self.actions.iter().any(|(_, is_minor)| *is_minor) {
            let natural_in_row = size(
                AvailableSpace::MaxContent,
                AvailableSpace::Definite(bounds.size.height),
            );
            self.start
                .layout_as_root(natural_in_row, window, cx)
                .width
                .min(bounds.size.width * 0.6)
        } else {
            self.least_start_width
        };
        let widths = sizes
            .iter()
            .zip(&self.actions)
            .map(|(size, (_, is_minor))| (size.width + gap, *is_minor))
            .collect::<SmallVec<[(Pixels, bool); 8]>>();
        let shown = fitting_actions(
            bounds.size.width - end_size.map_or(Pixels::ZERO, |size| size.width + gap),
            whole_start,
            self.least_start_width,
            &widths,
        );

        // The actions stand at the right end, so their places are found from there.
        let mut right = bounds.right();
        let mut place = |action_size: Size<Pixels>| {
            let above = window.pixel_snap((bounds.size.height - action_size.height) * 0.5);
            let origin = point(right - action_size.width, bounds.top() + above);
            right = origin.x - gap;
            origin
        };
        let end_origin = end_size.map(&mut place);
        let mut origins = sizes
            .iter()
            .zip(&shown)
            .rev()
            .filter(|(_, is_shown)| **is_shown)
            .map(|(size, _)| place(*size))
            .collect::<SmallVec<[Point<Pixels>; 8]>>();
        origins.reverse();
        let mut is_shown = shown.into_iter();
        self.actions.retain(|_| is_shown.next().unwrap_or(false));

        let start_size = size(
            (right - bounds.left()).max(Pixels::ZERO),
            bounds.size.height,
        );
        self.start.prepaint_as_root(
            bounds.origin,
            start_size.map(AvailableSpace::Definite),
            window,
            cx,
        );
        for ((action, _), origin) in self.actions.iter_mut().zip(origins) {
            action.prepaint_at(origin, window, cx);
        }
        if let Some((action, origin)) = self.end_action.as_mut().zip(end_origin) {
            action.prepaint_at(origin, window, cx);
        }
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
        self.start.paint(window, cx);
        for (action, _) in &mut self.actions {
            action.paint(window, cx);
        }
        if let Some(action) = &mut self.end_action {
            action.paint(window, cx);
        }
    }
}

impl Component for ToolWindowHeader {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "The row at the top of a tool window, with its title, tabs and actions."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .child(
                ToolWindowHeader::new("header-with-title")
                    .title("Structure")
                    .action(ToolWindowHeader::button("collapse", IconName::Dash)),
            )
            .child(
                ToolWindowHeader::new("header-with-tabs")
                    .tab(ToolWindowTab::new("first", "Project").toggle_state(true))
                    .tab(ToolWindowTab::new("second", "Current File")),
            )
            .into_any_element()
    }
}

/// A tab in a [`ToolWindowHeader`].
#[derive(IntoElement)]
pub struct ToolWindowTab {
    id: ElementId,
    label: SharedString,
    icon: Option<IconName>,
    end_slot: Option<AnyElement>,
    selected: bool,
    tab_index: Option<isize>,
    tooltip: Option<TooltipBuilder>,
    on_click: Option<ClickHandler>,
}

impl ToolWindowTab {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            end_slot: None,
            selected: false,
            tab_index: None,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Adds an element behind the label, such as a count or a close button.
    pub fn end_slot(mut self, element: impl IntoElement) -> Self {
        self.end_slot = Some(element.into_any_element());
        self
    }

    pub fn tab_index(mut self, tab_index: isize) -> Self {
        self.tab_index = Some(tab_index);
        self
    }

    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl Toggleable for ToolWindowTab {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl RenderOnce for ToolWindowTab {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let hover_background = hover_state_layer(gpui::transparent_black(), cx);
        let ring = focus_ring(cx);

        h_flex()
            .id(self.id)
            .role(Role::Tab)
            .aria_label(self.label.clone())
            .aria_selected(self.selected)
            .relative()
            .flex_none()
            .h_full()
            .px(metrics.header_inset.rems())
            .gap(metrics.tab_gap.rems())
            .cursor_pointer()
            .when(!self.selected, |this| {
                this.hover(|style| style.bg(hover_background))
            })
            .when_some(self.tab_index, |this, tab_index| this.tab_index(tab_index))
            .focus_visible(move |style| style.shadow(vec![ring]))
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).color(Color::Muted))
            })
            .child(
                Label::new(self.label)
                    .size(metrics.bar_label_size())
                    .color(if self.selected {
                        Color::Default
                    } else {
                        Color::Muted
                    })
                    .single_line(),
            )
            .children(self.end_slot)
            .when(self.selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(metrics.tab_underline.pixels())
                        .bg(cx.theme().colors().text_accent),
                )
            })
            .when_some(self.tooltip, |this, tooltip| this.tooltip(tooltip))
            .when_some(self.on_click, |this, on_click| this.on_click(on_click))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, size};
    use settings::SettingsStore;

    use super::*;

    fn button(name: &'static str) -> Div {
        div()
            .debug_selector(move || name.into())
            .flex_none()
            .size(ButtonSize::Default.rems())
    }

    struct Header;

    impl Render for Header {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                ToolWindowHeader::new("header")
                    .title("Database")
                    .action(button("new"))
                    .minor_action(button("console"))
                    .minor_action(button("table"))
                    .minor_action(button("disconnect"))
                    .action(button("hide")),
            )
        }
    }

    struct PlainHeader;

    impl Render for PlainHeader {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                ToolWindowHeader::new("header")
                    .title("A tool window with a rather long name")
                    .action(button("new"))
                    .action(button("refresh"))
                    .action(button("view"))
                    .action(
                        h_flex()
                            .flex_none()
                            .child(button("options"))
                            .child(button("hide")),
                    ),
            )
        }
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    fn resize(width: f32, cx: &mut VisualTestContext) {
        cx.simulate_resize(size(px(width), px(400.)));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn test_minor_actions_give_way_before_the_title(cx: &mut TestAppContext) {
        init_test(cx);
        let (_, cx) = cx.add_window_view(|_, _| Header);

        resize(600., cx);
        let title = cx.debug_bounds("tool-window-title").expect("the title");
        let console = cx.debug_bounds("console").expect("a minor action");
        let new = cx.debug_bounds("new").expect("an action");
        assert!(new.right() < console.left());
        assert_eq!(console.top(), new.top());

        resize(160., cx);
        let narrow_title = cx.debug_bounds("tool-window-title").expect("the title");
        assert_eq!(narrow_title.size.width, title.size.width);
        let hide = cx.debug_bounds("hide").expect("an action");
        assert!(hide.right() <= px(160.), "{hide:?}");
        assert!(cx.debug_bounds("new").is_some());
        assert!(cx.debug_bounds("disconnect").is_none());
    }

    #[gpui::test]
    fn test_actions_without_room_are_left_out_whole(cx: &mut TestAppContext) {
        init_test(cx);
        let (_, cx) = cx.add_window_view(|_, _| PlainHeader);

        resize(600., cx);
        let whole_title = cx.debug_bounds("tool-window-title").expect("the title");
        let view = cx.debug_bounds("view").expect("an action");
        let options = cx.debug_bounds("options").expect("the options");
        assert_eq!(view.right() + px(4.), options.left());

        // The title is cut short while all actions stay.
        resize(240., cx);
        let title = cx.debug_bounds("tool-window-title").expect("the title");
        let new = cx.debug_bounds("new").expect("an action");
        assert!(title.size.width < whole_title.size.width, "{title:?}");
        assert!(title.right() <= new.left(), "{title:?} {new:?}");
        assert!(cx.debug_bounds("view").is_some());

        resize(200., cx);
        assert!(cx.debug_bounds("new").is_some());
        assert!(cx.debug_bounds("refresh").is_some());
        assert!(cx.debug_bounds("view").is_none());

        for width in (120..=400).step_by(3) {
            resize(width as f32, cx);
            let title = cx.debug_bounds("tool-window-title").expect("the title");
            let mut left = title.right();
            for name in ["new", "refresh", "view", "options", "hide"] {
                let Some(bounds) = cx.debug_bounds(name) else {
                    continue;
                };
                assert_eq!(bounds.size.width, px(22.), "{name} at {width}");
                assert!(bounds.left() >= left, "{name} at {width}: {bounds:?}");
                left = bounds.right();
            }
            let hide = cx.debug_bounds("hide").expect("Hide always stays");
            assert_eq!(hide.right(), px(width as f32 - 8.), "at {width}");
            assert!(cx.debug_bounds("options").is_some(), "at {width}");
        }
    }
}
