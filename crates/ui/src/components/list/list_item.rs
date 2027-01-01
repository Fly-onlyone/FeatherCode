use std::sync::Arc;

use component::{Component, ComponentScope, example_group_with_title, single_example};
use gpui::{AnyElement, AnyView, ClickEvent, MouseButton, MouseDownEvent, Pixels, Role, px};
use smallvec::SmallVec;

use crate::{
    Disclosure, Metrics, focus_ring_color, hover_state_layer, prelude::*, pressed_state_layer,
};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum ListItemSpacing {
    #[default]
    Dense,
    ExtraDense,
    Sparse,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum DockSide {
    Left,
    Right,
}

#[derive(Default)]
enum EndSlotVisibility {
    #[default]
    Always,
    OnHover,
    SwapOnHover(AnyElement),
}

#[derive(IntoElement, RegisterComponent)]
pub struct ListItem {
    id: ElementId,
    group_name: Option<SharedString>,
    disabled: bool,
    selected: bool,
    spacing: ListItemSpacing,
    indent_level: usize,
    indent_step_size: Pixels,
    /// A slot for content that appears before the children, like an icon or avatar.
    start_slot: Option<AnyElement>,
    /// A slot for content that appears after the children, usually on the other side of the header.
    /// This might be a button, a disclosure arrow, a face pile, etc.
    end_slot: Option<AnyElement>,
    end_slot_visibility: EndSlotVisibility,
    toggle: Option<bool>,
    inset: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
    on_toggle: Option<Arc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>>,
    on_secondary_mouse_down: Option<Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>>,
    children: SmallVec<[AnyElement; 2]>,
    selectable: bool,
    always_show_disclosure_icon: bool,
    outlined: bool,
    rounded: bool,
    overflow_x: bool,
    focused: Option<bool>,
    dock: Option<DockSide>,
    height: Option<DefiniteLength>,
    aria_role: Option<Role>,
    aria_label: Option<SharedString>,
    aria_keyshortcuts: Option<SharedString>,
    aria_checked: Option<bool>,
    aria_active_descendant: bool,
}

impl ListItem {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            group_name: None,
            disabled: false,
            selected: false,
            spacing: ListItemSpacing::Dense,
            indent_level: 0,
            indent_step_size: px(12.),
            start_slot: None,
            end_slot: None,
            end_slot_visibility: EndSlotVisibility::default(),
            toggle: None,
            inset: false,
            on_click: None,
            on_secondary_mouse_down: None,
            on_toggle: None,
            on_hover: None,
            tooltip: None,
            children: SmallVec::new(),
            selectable: true,
            always_show_disclosure_icon: false,
            outlined: false,
            rounded: false,
            overflow_x: false,
            focused: None,
            dock: None,
            height: None,
            aria_role: None,
            aria_label: None,
            aria_keyshortcuts: None,
            aria_checked: None,
            aria_active_descendant: false,
        }
    }

    /// Sets the accessible role reported to assistive technology (e.g.
    /// [`Role::MenuItem`] when this item is part of a menu). When unset, the
    /// item is not reported as a distinct node, matching list defaults.
    pub fn aria_role(mut self, role: Role) -> Self {
        self.aria_role = Some(role);
        self
    }

    /// Sets the label announced by assistive technology. List items render
    /// arbitrary children, so this should be set when a meaningful textual
    /// label exists.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// Sets the keyboard shortcut announced by assistive technology for this
    /// item, e.g. a menu item's accelerator. Requires [`Self::aria_role`] to be
    /// set. Use a human-friendly display string (the accelerator shown to
    /// sighted users), e.g. `"Ctrl+S"`.
    pub fn aria_keyshortcuts(mut self, keyshortcuts: impl Into<SharedString>) -> Self {
        self.aria_keyshortcuts = Some(keyshortcuts.into());
        self
    }

    /// Sets the checked state reported to assistive technology, independent of
    /// the visual disclosure [`Self::toggle`]. Use this for checkable items
    /// such as a [`Role::MenuItemCheckBox`] entry so screen readers announce
    /// "checked"/"not checked" accurately.
    pub fn aria_checked(mut self, checked: bool) -> Self {
        self.aria_checked = Some(checked);
        self
    }

    /// Reports this item as the accessibility focus, overriding the element
    /// that holds real keyboard focus. Requires [`Self::aria_role`] to be set.
    ///
    /// Use this on the selected item of a composite widget (e.g. a menu) that
    /// keeps keyboard focus on its container. It is honored only while the
    /// container actually holds focus, so it is safe to set unconditionally on
    /// the selected item. See [`StatefulInteractiveElement::aria_active_descendant`].
    pub fn aria_active_descendant(mut self) -> Self {
        self.aria_active_descendant = true;
        self
    }

    pub fn group_name(mut self, group_name: impl Into<SharedString>) -> Self {
        self.group_name = Some(group_name.into());
        self
    }

    pub fn spacing(mut self, spacing: ListItemSpacing) -> Self {
        self.spacing = spacing;
        self
    }

    pub fn selectable(mut self, has_hover: bool) -> Self {
        self.selectable = has_hover;
        self
    }

    pub fn always_show_disclosure_icon(mut self, show: bool) -> Self {
        self.always_show_disclosure_icon = show;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(handler));
        self
    }

    pub fn on_secondary_mouse_down(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_secondary_mouse_down = Some(Box::new(handler));
        self
    }

    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }

    pub fn indent_level(mut self, indent_level: usize) -> Self {
        self.indent_level = indent_level;
        self
    }

    pub fn indent_step_size(mut self, indent_step_size: Pixels) -> Self {
        self.indent_step_size = indent_step_size;
        self
    }

    pub fn toggle(mut self, toggle: impl Into<Option<bool>>) -> Self {
        self.toggle = toggle.into();
        self
    }

    pub fn on_toggle(
        mut self,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Arc::new(on_toggle));
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, start_slot: impl Into<Option<E>>) -> Self {
        self.start_slot = start_slot.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, end_slot: impl Into<Option<E>>) -> Self {
        self.end_slot = end_slot.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot_on_hover<E: IntoElement>(mut self, end_slot_on_hover: E) -> Self {
        self.end_slot_visibility =
            EndSlotVisibility::SwapOnHover(end_slot_on_hover.into_any_element());
        self
    }

    pub fn show_end_slot_on_hover(mut self) -> Self {
        self.end_slot_visibility = EndSlotVisibility::OnHover;
        self
    }

    pub fn outlined(mut self) -> Self {
        self.outlined = true;
        self
    }

    pub fn rounded(mut self) -> Self {
        self.rounded = true;
        self
    }

    pub fn overflow_x(mut self) -> Self {
        self.overflow_x = true;
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = Some(focused);
        self
    }

    pub fn dock(mut self, dock: impl Into<Option<DockSide>>) -> Self {
        self.dock = dock.into();
        self
    }

    pub fn height(mut self, height: impl Into<DefiniteLength>) -> Self {
        self.height = Some(height.into());
        self
    }
}

impl Disableable for ListItem {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Toggleable for ListItem {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for ListItem {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for ListItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Feather: Material state layers also show on an elevated surface, where a theme's ghost
        // hover can equal the surface. A selected row keeps its fill under the pointer, so that the
        // selection stays visible and the text on it loses no contrast.
        let (hover_background, pressed_background) = if self.selected {
            let selected = cx.theme().colors().ghost_element_selected;
            (selected, selected)
        } else {
            (
                hover_state_layer(gpui::transparent_black(), cx),
                pressed_state_layer(gpui::transparent_black(), cx),
            )
        };

        let metrics = Metrics::get(cx);
        // Feather: the indent of a tree grows with the zoom of the window.
        let indent_step_size = crate::utils::zoomed(self.indent_step_size, cx);
        // Feather: the row height of a JetBrains IDE. A minimum, because a row can hold two lines.
        let has_row_height = self.spacing != ListItemSpacing::ExtraDense;

        // Feather: the arrow of a tree is drawn left of the box that takes the click of the row,
        // so an arrow without a handler of its own needs the one of the row.
        let on_click: Option<Arc<dyn Fn(&ClickEvent, &mut Window, &mut App)>> =
            self.on_click.filter(|_| !self.disabled).map(Arc::from);
        let on_toggle = self.on_toggle.or_else(|| on_click.clone());
        let toggle_id = self.id.clone();

        h_flex()
            .id(self.id)
            .when_some(self.group_name, |this, group| this.group(group))
            .w_full()
            .when(has_row_height, |this| {
                // Feather: with the usual line height, the line and the borders of the focus would
                // be higher than a row of the compact density.
                this.line_height(relative(1.5))
                    .when(self.height.is_none(), |this| {
                        this.min_h(metrics.row_height.rems())
                    })
            })
            .when_some(self.height, |this, height| this.h(height))
            .relative()
            // When an item is inset draw the indent spacing outside of the item
            .when(self.inset, |this| {
                this.ml(self.indent_level as f32 * indent_step_size)
                    .px(metrics.popup_inset.rems())
            })
            .when(!self.inset, |this| {
                this.when_some(self.focused, |this, focused| {
                    this.border_1()
                        .when_some(self.dock, |this, dock| match dock {
                            DockSide::Left => this.border_l_2(),
                            DockSide::Right => this.border_r_2(),
                        })
                        .when(focused && !self.disabled, |this| {
                            // Feather: the same color as every other focus ring.
                            this.border_color(focus_ring_color(cx))
                        })
                })
                .when(self.selectable && !self.disabled, |this| {
                    this.hover(|style| style.bg(hover_background))
                        .active(|style| style.bg(pressed_background))
                        .when(self.outlined, |this| this.rounded_sm())
                        .when(self.selected, |this| {
                            this.bg(cx.theme().colors().ghost_element_selected)
                        })
                })
            })
            .when(self.rounded, |this| this.rounded_sm())
            .when_some(self.on_hover, |this, on_hover| this.on_hover(on_hover))
            .child(
                h_flex()
                    .id("inner_list_item")
                    // The accessible role/label live here, alongside the click
                    // handler, so assistive technology reports one actionable
                    // node (e.g. a menu item) rather than an inert container.
                    // Feather: a node without a role is not reported, so a named row gets one.
                    .when_some(
                        self.aria_role
                            .or(self.aria_label.as_ref().map(|_| Role::ListItem)),
                        |this, role| this.role(role),
                    )
                    .when(
                        self.aria_role.is_some() && self.aria_active_descendant,
                        |this| this.aria_active_descendant(),
                    )
                    .when_some(self.aria_label, |this, label| this.aria_label(label))
                    .when_some(self.aria_keyshortcuts, |this, keyshortcuts| {
                        this.aria_keyshortcuts(keyshortcuts)
                    })
                    .when(self.aria_role.is_some(), |this| {
                        this.aria_selected(self.selected).when_some(
                            self.aria_checked.or(self.toggle),
                            |this, toggled| {
                                this.aria_toggled(if toggled {
                                    gpui::Toggled::True
                                } else {
                                    gpui::Toggled::False
                                })
                            },
                        )
                    })
                    .group("list_item")
                    .w_full()
                    // Feather: the whole height of the row takes the click and the fill.
                    .self_stretch()
                    // Feather: a long name must not keep an indented row from getting narrower, or
                    // the row and what is at its right end by the indent beyond the list.
                    .when(!self.overflow_x, |this| this.min_w_0())
                    .relative()
                    .gap(metrics.row_icon_gap.rems())
                    .px(if self.inset {
                        metrics.popup_inset.rems()
                    } else {
                        metrics.tree_inset.rems()
                    })
                    .map(|this| match self.spacing {
                        ListItemSpacing::Dense => this,
                        ListItemSpacing::ExtraDense => this.py_neg_px(),
                        ListItemSpacing::Sparse => this.py(DynamicSpacing::Base02.rems(cx)),
                    })
                    .when(self.inset, |this| {
                        this.when_some(self.focused, |this, focused| {
                            if focused && !self.disabled {
                                // Feather: the same color as every other focus ring.
                                this.border_1().border_color(focus_ring_color(cx))
                            } else {
                                this.border_1()
                            }
                        })
                        .when(self.selectable && !self.disabled, |this| {
                            this.hover(|style| style.bg(hover_background))
                                .active(|style| style.bg(pressed_background))
                                .when(self.selected, |this| {
                                    this.bg(cx.theme().colors().ghost_element_selected)
                                })
                        })
                    })
                    .when_some(on_click, |this, on_click| {
                        this.cursor_pointer()
                            .on_click(move |event, window, cx| on_click(event, window, cx))
                    })
                    .when(self.outlined, |this| {
                        this.border_1()
                            .border_color(cx.theme().colors().border)
                            .rounded_sm()
                            .overflow_hidden()
                    })
                    .when_some(self.on_secondary_mouse_down, |this, on_mouse_down| {
                        this.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                            (on_mouse_down)(event, window, cx)
                        })
                    })
                    .when_some(self.tooltip, |this, tooltip| this.tooltip(tooltip))
                    .map(|this| {
                        if self.inset {
                            this.rounded_sm()
                        } else {
                            // When an item is not inset draw the indent spacing inside of the item
                            this.ml(self.indent_level as f32 * indent_step_size)
                        }
                    })
                    .children(self.toggle.map(|is_open| {
                        div()
                            .flex()
                            .absolute()
                            .left(rems(-1.))
                            .debug_selector(|| format!("toggle-{toggle_id}"))
                            .when(is_open && !self.always_show_disclosure_icon, |this| {
                                this.visible_on_hover("")
                            })
                            .child(Disclosure::new("toggle", is_open).on_toggle_expanded(on_toggle))
                    }))
                    .child(
                        h_flex()
                            .flex_grow_1()
                            .flex_shrink_0()
                            .flex_basis(relative(0.25))
                            .gap(metrics.row_icon_gap.rems())
                            .map(|list_content| {
                                if self.overflow_x {
                                    list_content
                                } else {
                                    list_content.overflow_hidden()
                                }
                            })
                            .children(self.start_slot)
                            .children(self.children),
                    )
                    .when(self.end_slot.is_some(), |this| this.justify_between())
                    .map(|this| match self.end_slot_visibility {
                        EndSlotVisibility::Always if let Some(end_slot) = self.end_slot => {
                            this.child(h_flex().flex_shrink_1().overflow_hidden().child(end_slot))
                        }
                        EndSlotVisibility::OnHover if let Some(end_slot) = self.end_slot => this
                            .child(
                                h_flex()
                                    .flex_shrink_1()
                                    .overflow_hidden()
                                    .visible_on_hover("list_item")
                                    .child(end_slot),
                            ),
                        EndSlotVisibility::SwapOnHover(hover_slot) => this.child(
                            h_flex()
                                .relative()
                                .flex_shrink_1()
                                .child(h_flex().visible_on_hover("list_item").child(hover_slot))
                                .when_some(self.end_slot, |this, end_slot| {
                                    this.child(
                                        h_flex()
                                            .absolute()
                                            .inset_0()
                                            .justify_end()
                                            .overflow_hidden()
                                            .group_hover("list_item", |this| this.invisible())
                                            .child(end_slot),
                                    )
                                }),
                        ),
                        _ => this,
                    }),
            )
    }
}

impl Component for ListItem {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> &'static str {
        "A flexible list item component with support for icons, actions, \
        disclosure toggles, and hierarchical display."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![
                example_group_with_title(
                    "Basic List Items",
                    vec![
                        single_example(
                            "Simple",
                            ListItem::new("simple")
                                .child(Label::new("Simple list item"))
                                .into_any_element(),
                        ),
                        single_example(
                            "With Icon",
                            ListItem::new("with_icon")
                                .start_slot(Icon::new(IconName::File))
                                .child(Label::new("List item with icon"))
                                .into_any_element(),
                        ),
                        single_example(
                            "Selected",
                            ListItem::new("selected")
                                .toggle_state(true)
                                .start_slot(Icon::new(IconName::Check))
                                .child(Label::new("Selected item"))
                                .into_any_element(),
                        ),
                    ],
                ),
                example_group_with_title(
                    "List Item Spacing",
                    vec![
                        single_example(
                            "Dense",
                            ListItem::new("dense")
                                .spacing(ListItemSpacing::Dense)
                                .child(Label::new("Dense spacing"))
                                .into_any_element(),
                        ),
                        single_example(
                            "Extra Dense",
                            ListItem::new("extra_dense")
                                .spacing(ListItemSpacing::ExtraDense)
                                .child(Label::new("Extra dense spacing"))
                                .into_any_element(),
                        ),
                        single_example(
                            "Sparse",
                            ListItem::new("sparse")
                                .spacing(ListItemSpacing::Sparse)
                                .child(Label::new("Sparse spacing"))
                                .into_any_element(),
                        ),
                    ],
                ),
                example_group_with_title(
                    "With Slots",
                    vec![
                        single_example(
                            "End Slot",
                            ListItem::new("end_slot")
                                .child(Label::new("Item with end slot"))
                                .end_slot(Icon::new(IconName::ChevronRight))
                                .into_any_element(),
                        ),
                        single_example(
                            "With Toggle",
                            ListItem::new("with_toggle")
                                .toggle(Some(true))
                                .child(Label::new("Expandable item"))
                                .into_any_element(),
                        ),
                    ],
                ),
                example_group_with_title(
                    "States",
                    vec![
                        single_example(
                            "Disabled",
                            ListItem::new("disabled")
                                .disabled(true)
                                .child(Label::new("Disabled item"))
                                .into_any_element(),
                        ),
                        single_example(
                            "Non-selectable",
                            ListItem::new("non_selectable")
                                .selectable(false)
                                .child(Label::new("Non-selectable item"))
                                .into_any_element(),
                        ),
                    ],
                ),
            ])
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    // Not `super::*`: with `Borrow` in scope, the expansion of `gpui::test` does not compile.
    use super::ListItem;
    use crate::prelude::*;

    struct Rows {
        row_clicks: Rc<Cell<usize>>,
        arrow_clicks: Rc<Cell<usize>>,
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Indented as in a tree, where the arrow is left of the box of the row.
            let row = |id: &'static str| {
                let row_clicks = self.row_clicks.clone();
                ListItem::new(id)
                    .indent_level(2)
                    .indent_step_size(px(20.))
                    .toggle(true)
                    // As in the trees: the arrow of an open row is else only there on hover.
                    .always_show_disclosure_icon(true)
                    .on_click(move |_, _, _| row_clicks.set(row_clicks.get() + 1))
                    .child(Label::new(id))
            };
            let arrow_clicks = self.arrow_clicks.clone();
            v_flex().w(px(300.)).child(row("without-handler")).child(
                row("with-handler")
                    .on_toggle(move |_, _, _| arrow_clicks.set(arrow_clicks.get() + 1)),
            )
        }
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx.debug_bounds(selector).expect("the arrow is drawn");
        cx.simulate_click(bounds.center(), Modifiers::none());
    }

    #[gpui::test]
    fn a_click_on_the_arrow_reaches_one_handler_once(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let row_clicks = Rc::new(Cell::new(0));
        let arrow_clicks = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let row_clicks = row_clicks.clone();
            let arrow_clicks = arrow_clicks.clone();
            |_, _| Rows {
                row_clicks,
                arrow_clicks,
            }
        });
        cx.run_until_parked();

        click("toggle-without-handler", cx);
        assert_eq!((row_clicks.get(), arrow_clicks.get()), (1, 0));

        click("toggle-with-handler", cx);
        assert_eq!((row_clicks.get(), arrow_clicks.get()), (1, 1));
    }
}
