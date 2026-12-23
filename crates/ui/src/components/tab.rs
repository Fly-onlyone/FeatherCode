use std::cmp::Ordering;

use gpui::{AnyElement, IntoElement, Stateful};
use smallvec::SmallVec;

use crate::{Metrics, hover_state_layer, prelude::*};

/// The position of a [`Tab`] within a list of tabs.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabPosition {
    /// The tab is first in the list.
    First,

    /// The tab is in the middle of the list (i.e., it is not the first or last tab).
    ///
    /// The [`Ordering`] is where this tab is positioned with respect to the selected tab.
    Middle(Ordering),

    /// The tab is last in the list.
    Last,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabCloseSide {
    Start,
    End,
}

#[derive(IntoElement, RegisterComponent)]
pub struct Tab {
    div: Stateful<Div>,
    selected: bool,
    // Feather: tabs have no side borders that depend on the position. The callers still set it.
    #[allow(dead_code)]
    position: TabPosition,
    close_side: TabCloseSide,
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Tab {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            div: div()
                .id(id.clone())
                .debug_selector(|| format!("TAB-{}", id)),
            selected: false,
            position: TabPosition::First,
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    pub fn position(mut self, position: TabPosition) -> Self {
        self.position = position;
        self
    }

    pub fn close_side(mut self, close_side: TabCloseSide) -> Self {
        self.close_side = close_side;
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.start_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.end_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn content_height(cx: &App) -> Pixels {
        Self::container_height(cx) - px(1.)
    }

    pub fn container_height(cx: &App) -> Pixels {
        Metrics::get(cx).tab_height.scaled(cx)
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for Tab {}

impl Toggleable for Tab {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Tab {
    #[allow(refining_impl_trait)]
    fn render(self, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let (text_color, tab_bg, _tab_hover_bg, _tab_active_bg) = match self.selected {
            false => (
                cx.theme().colors().text_muted,
                cx.theme().colors().tab_inactive_background,
                cx.theme().colors().ghost_element_hover,
                cx.theme().colors().ghost_element_active,
            ),
            true => (
                cx.theme().colors().text,
                cx.theme().colors().tab_active_background,
                cx.theme().colors().element_hover,
                cx.theme().colors().element_active,
            ),
        };

        let metrics = Metrics::get(cx);
        // Feather: the start slot holds the dot of a changed file. It lies in the inset, so that the
        // tab has the insets of a JetBrains IDE and keeps its width when the dot comes and goes.
        let indicator = self.start_slot.map(|slot| {
            h_flex()
                .absolute()
                .top_0()
                .h_full()
                .w(metrics.tab_inset.rems())
                .justify_center()
                .map(|this| match self.close_side {
                    TabCloseSide::End => this.left_0(),
                    TabCloseSide::Start => this.right_0(),
                })
                .child(slot)
        });
        let close_slot = self.end_slot.map(|slot| {
            h_flex()
                .flex_none()
                .size(metrics.tab_slot.rems())
                .justify_center()
                .child(slot)
        });
        let (start_slot, end_slot) = match self.close_side {
            TabCloseSide::End => (None, close_slot),
            TabCloseSide::Start => (close_slot, None),
        };

        // Feather: a Material tab without hairlines between tabs. The side borders stay, transparent,
        // so that the tab keeps its width and a drop target's border has one to replace.
        self.div
            .h(Tab::container_height(cx))
            .bg(tab_bg)
            .border_x_1()
            .border_color(gpui::transparent_black())
            .when(!self.selected, |this| {
                this.hover(|style| style.bg(hover_state_layer(tab_bg, cx)))
            })
            .cursor_pointer()
            .child(
                h_flex()
                    .group("")
                    .relative()
                    .h(Tab::content_height(cx))
                    .px(metrics.tab_inset.rems())
                    .gap(metrics.tab_gap.rems())
                    .text_color(text_color)
                    .children(start_slot)
                    .children(self.children)
                    .children(end_slot)
                    .children(indicator),
            )
            // Feather: absolute, so that neither line moves the content. They reach over the
            // transparent side borders, so that neighboring tabs leave no gap.
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(-1.))
                    .right(px(-1.))
                    .map(|this| {
                        if self.selected {
                            this.h(metrics.tab_underline.pixels())
                                .bg(cx.theme().colors().text_accent)
                        } else {
                            this.h(px(1.)).bg(cx.theme().colors().border)
                        }
                    }),
            )
    }
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "A tab component that can be used in a tabbed interface, \
        supporting different positions and states."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![example_group_with_title(
                "Variations",
                vec![
                    single_example(
                        "Default",
                        Tab::new("default").child("Default Tab").into_any_element(),
                    ),
                    single_example(
                        "Selected",
                        Tab::new("selected")
                            .toggle_state(true)
                            .child("Selected Tab")
                            .into_any_element(),
                    ),
                    single_example(
                        "First",
                        Tab::new("first")
                            .position(TabPosition::First)
                            .child("First Tab")
                            .into_any_element(),
                    ),
                    single_example(
                        "Middle",
                        Tab::new("middle")
                            .position(TabPosition::Middle(Ordering::Equal))
                            .child("Middle Tab")
                            .into_any_element(),
                    ),
                    single_example(
                        "Last",
                        Tab::new("last")
                            .position(TabPosition::Last)
                            .child("Last Tab")
                            .into_any_element(),
                    ),
                ],
            )])
            .into_any_element()
    }
}
