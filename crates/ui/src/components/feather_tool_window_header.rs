use gpui::{AnyElement, AnyView, ClickEvent, FontWeight, Role};
use smallvec::SmallVec;

use crate::{Metrics, focus_ring, hover_state_layer, prelude::*};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>;

/// The row at the top of a tool window: its title, its tabs, a field for a filter and, at the
/// right end, its actions. All tool windows share the height and the insets.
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

    /// Adds an element at the right end. A narrow panel cuts off the title and the children, but
    /// never the actions. With a [`Self::minor_action`] it is the other way around for those.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    pub fn actions(mut self, actions: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.actions
            .extend(actions.into_iter().map(IntoElement::into_any_element));
        self
    }

    /// Like [`Self::action`], for a button that gives way in a narrow tool window, so that the
    /// title stays whole. What it does has to be in a menu too. The minor actions of a header
    /// stand together, where the first of them was added.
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
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        // A tab brings its own inset.
        let starts_with_tab = self.title.is_none() && !self.tabs.is_empty();
        let has_minor_actions = !self.minor_actions.is_empty();
        // The title keeps its length while there are minor actions to take room from, up to a
        // share that leaves the other actions theirs.
        let keep_whole = move |element: Div| match has_minor_actions {
            true => element.flex_shrink_0().max_w(relative(0.6)),
            false => element.min_w_0(),
        };
        let mut actions = self.actions;
        let after_minor_actions = if has_minor_actions {
            actions
                .drain(self.minor_position.min(actions.len())..)
                .collect::<SmallVec<[AnyElement; 4]>>()
        } else {
            SmallVec::new()
        };
        let has_actions_before = !actions.is_empty();

        h_flex()
            .id(self.id)
            .flex_none()
            .w_full()
            .h(Self::height(cx))
            .pr(metrics.header_inset_end.rems())
            .when(!starts_with_tab, |this| {
                this.pl(metrics.header_inset.rems())
            })
            .gap(metrics.action_gap.rems())
            .when(self.has_divider, |this| {
                this.border_b_1()
                    .border_color(cx.theme().colors().border_variant)
            })
            .when_some(self.title, |this, title| {
                this.child(
                    keep_whole(div())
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
            .when(!has_minor_actions || !self.children.is_empty(), |this| {
                let children = h_flex()
                    .h_full()
                    .overflow_hidden()
                    .gap(metrics.row_icon_gap.rems())
                    .children(self.children);
                this.child(match has_minor_actions {
                    true => keep_whole(children),
                    false => children.flex_1().min_w_0(),
                })
            })
            .when(has_actions_before, |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .when(has_minor_actions, |this| this.ml_auto())
                        .gap(metrics.action_gap.rems())
                        .children(actions),
                )
            })
            .when(has_minor_actions, |this| {
                // What has no room in the one line wraps to a second one, which is not seen.
                this.child(
                    h_flex()
                        .when(!has_actions_before, |this| this.ml_auto())
                        .flex_wrap()
                        .justify_end()
                        .min_w_0()
                        .h(ButtonSize::Default.rems())
                        .overflow_hidden()
                        .gap(metrics.action_gap.rems())
                        .children(self.minor_actions),
                )
                .when(!after_minor_actions.is_empty(), |this| {
                    this.child(
                        h_flex()
                            .flex_none()
                            .gap(metrics.action_gap.rems())
                            .children(after_minor_actions),
                    )
                })
            })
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

    struct Header;

    impl Render for Header {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let button = |name: &'static str| {
                div()
                    .debug_selector(move || name.into())
                    .flex_none()
                    .size(ButtonSize::Default.rems())
            };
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

    fn resize(width: f32, cx: &mut VisualTestContext) {
        cx.simulate_resize(size(px(width), px(400.)));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn test_minor_actions_give_way_before_the_title(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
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
        let disconnect = cx.debug_bounds("disconnect").expect("a minor action");
        let new = cx.debug_bounds("new").expect("an action");
        assert!(disconnect.top() > new.bottom() - px(1.), "{disconnect:?}");
    }
}
