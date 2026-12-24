//! A tree of values of a paused program. Children are read when a node is opened.

use gpui::{
    App, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    ScrollHandle, SharedString, Window,
};
use project::debugger::session::Session;
use ui::{ListItem, prelude::*};

use crate::CopyValue;

/// Values that are longer than this, or have several lines, are shown in full below the tree.
const LONG_VALUE_CHARACTERS: usize = 60;

pub struct ValueTree {
    session: Entity<Session>,
    roots: Vec<Node>,
    /// Why there is no value, or what is being waited for.
    message: Option<(SharedString, Color)>,
    selected: Vec<usize>,
    /// Counts the values that were shown, so that late children do not go to another tree.
    generation: usize,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

struct Node {
    name: SharedString,
    value: SharedString,
    variables_reference: u64,
    is_expanded: bool,
    children: Children,
}

enum Children {
    Unread,
    Reading,
    Read(Vec<Node>),
    Failed(SharedString),
}

impl Node {
    fn new(name: String, value: String, variables_reference: u64) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            variables_reference,
            is_expanded: false,
            children: Children::Unread,
        }
    }

    fn visible_children(&self) -> &[Node] {
        match &self.children {
            Children::Read(children) if self.is_expanded => children,
            _ => &[],
        }
    }
}

/// Emitted when the value that was asked for has arrived or failed.
pub struct ValueShown;

impl EventEmitter<ValueShown> for ValueTree {}

impl ValueTree {
    pub fn new(session: Entity<Session>, cx: &mut Context<Self>) -> Self {
        Self {
            session,
            roots: Vec::new(),
            message: None,
            selected: vec![0],
            generation: 0,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.roots.clear();
        self.message = None;
        self.selected = vec![0];
        self.generation += 1;
        cx.notify();
    }

    pub fn set_waiting(&mut self, cx: &mut Context<Self>) {
        self.clear(cx);
        self.message = Some(("Evaluating…".into(), Color::Muted));
    }

    pub fn set_value(
        &mut self,
        name: String,
        response: dap::EvaluateResponse,
        cx: &mut Context<Self>,
    ) {
        self.clear(cx);
        let has_children = response.variables_reference > 0;
        self.roots.push(Node::new(
            name,
            response.result,
            response.variables_reference,
        ));
        // The result of an object is of no use closed.
        if has_children {
            self.expand(vec![0], cx);
        }
        cx.emit(ValueShown);
    }

    pub fn set_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.clear(cx);
        self.message = Some((error.into(), Color::Error));
        cx.emit(ValueShown);
    }

    fn node(&self, path: &[usize]) -> Option<&Node> {
        let (first, rest) = path.split_first()?;
        let mut node = self.roots.get(*first)?;
        for index in rest {
            node = match &node.children {
                Children::Read(children) => children.get(*index)?,
                _ => return None,
            };
        }
        Some(node)
    }

    fn node_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        let (first, rest) = path.split_first()?;
        let mut node = self.roots.get_mut(*first)?;
        for index in rest {
            node = match &mut node.children {
                Children::Read(children) => children.get_mut(*index)?,
                _ => return None,
            };
        }
        Some(node)
    }

    fn expand(&mut self, path: Vec<usize>, cx: &mut Context<Self>) {
        let Some(node) = self.node_mut(&path) else {
            return;
        };
        if node.variables_reference == 0 {
            return;
        }
        node.is_expanded = true;
        let reference = node.variables_reference;
        if matches!(node.children, Children::Reading | Children::Read(_)) {
            cx.notify();
            return;
        }
        node.children = Children::Reading;
        let generation = self.generation;
        let children = self
            .session
            .update(cx, |session, cx| session.load_hover_children(reference, cx));
        cx.spawn(async move |this, cx| {
            let children = children.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if let Some(node) = this.node_mut(&path) {
                    node.children = match children {
                        Ok(children) => Children::Read(
                            children
                                .into_iter()
                                .map(|child| {
                                    Node::new(child.name, child.value, child.variables_reference)
                                })
                                .collect(),
                        ),
                        Err(error) => Children::Failed(format!("{error:#}").into()),
                    };
                    cx.notify();
                }
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn collapse(&mut self, path: &[usize], cx: &mut Context<Self>) {
        if let Some(node) = self.node_mut(path) {
            node.is_expanded = false;
            cx.notify();
        }
    }

    fn toggle(&mut self, path: Vec<usize>, cx: &mut Context<Self>) {
        match self.node(&path) {
            Some(node) if node.is_expanded => self.collapse(&path, cx),
            Some(_) => self.expand(path, cx),
            None => {}
        }
    }

    /// The paths of the rows that are shown, from top to bottom.
    fn rows(&self) -> Vec<Vec<usize>> {
        let mut rows = Vec::new();
        let mut stack = (0..self.roots.len())
            .rev()
            .map(|index| vec![index])
            .collect::<Vec<_>>();
        while let Some(path) = stack.pop() {
            if let Some(node) = self.node(&path) {
                for index in (0..node.visible_children().len()).rev() {
                    let mut child = path.clone();
                    child.push(index);
                    stack.push(child);
                }
                rows.push(path);
            }
        }
        rows
    }

    /// Name and value of every row that is shown, indented by depth.
    #[cfg(any(test, feature = "test-support"))]
    pub fn visible_rows(&self) -> Vec<String> {
        self.rows()
            .iter()
            .filter_map(|path| {
                let node = self.node(path)?;
                Some(format!(
                    "{}{} = {}",
                    "  ".repeat(path.len().saturating_sub(1)),
                    node.name,
                    node.value
                ))
            })
            .collect()
    }

    pub fn error(&self) -> Option<SharedString> {
        self.message
            .as_ref()
            .filter(|(_, color)| *color == Color::Error)
            .map(|(message, _)| message.clone())
    }

    fn select_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let rows = self.rows();
        if rows.is_empty() {
            return;
        }
        let current = rows.iter().position(|row| *row == self.selected);
        let next = match (current, forward) {
            (Some(index), true) => (index + 1).min(rows.len() - 1),
            (Some(index), false) => index.saturating_sub(1),
            (None, _) => 0,
        };
        if let Some(row) = rows.get(next) {
            self.selected = row.clone();
            self.scroll_handle.scroll_to_item(next);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select_step(true, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_step(false, cx);
    }

    fn open_selected(&mut self, _: &menu::SelectChild, _: &mut Window, cx: &mut Context<Self>) {
        self.expand(self.selected.clone(), cx);
    }

    fn close_selected(&mut self, _: &menu::SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        let is_open = self
            .node(&self.selected)
            .is_some_and(|node| node.is_expanded);
        if is_open {
            let path = self.selected.clone();
            self.collapse(&path, cx);
        } else if self.selected.len() > 1 {
            self.selected.pop();
            cx.notify();
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle(self.selected.clone(), cx);
    }

    fn copy_value(&mut self, _: &CopyValue, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(node) = self.node(&self.selected) {
            cx.write_to_clipboard(ClipboardItem::new_string(node.value.to_string()));
        }
    }

    fn render_row(
        &self,
        index: usize,
        path: Vec<usize>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let node = self.node(&path)?;
        let depth = path.len().saturating_sub(1);
        let note = match &node.children {
            Children::Reading if node.is_expanded => Some(("Loading…".into(), Color::Muted)),
            Children::Failed(error) if node.is_expanded => Some((error.clone(), Color::Error)),
            _ => None,
        };
        let toggle_path = path.clone();
        let click_path = path.clone();
        Some(
            ListItem::new(("value-row", index))
                .aria_label(format!("{} = {}", node.name, node.value))
                .indent_level(depth)
                .indent_step_size(px(18.))
                .toggle_state(path == self.selected)
                .toggle((node.variables_reference > 0).then_some(node.is_expanded))
                .always_show_disclosure_icon(true)
                .on_toggle(cx.listener(move |this, _, _, cx| this.toggle(toggle_path.clone(), cx)))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.selected = click_path.clone();
                    if event.click_count() > 1 {
                        this.toggle(click_path.clone(), cx);
                    }
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1()
                        .child(Label::new(node.name.clone()).single_line())
                        .child(
                            Label::new(format!("= {}", node.value))
                                .color(Color::Muted)
                                .single_line()
                                .truncate(),
                        )
                        .children(note.map(|(text, color): (SharedString, Color)| {
                            Label::new(text)
                                .size(LabelSize::Small)
                                .color(color)
                                .single_line()
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_long_value(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let value = self.node(&self.selected)?.value.clone();
        let is_long = value.contains('\n') || value.chars().count() > LONG_VALUE_CHARACTERS;
        is_long.then(|| {
            div()
                .id("value-in-full")
                .max_h(rems(8.))
                .overflow_y_scroll()
                .p_2()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(value).size(LabelSize::Small))
        })
    }
}

impl Focusable for ValueTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ValueTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows();
        let rows = rows
            .into_iter()
            .enumerate()
            .filter_map(|(index, path)| self.render_row(index, path, cx))
            .collect::<Vec<_>>();
        v_flex()
            .key_context("FeatherValueTree")
            .track_focus(&self.focus_handle)
            .w_full()
            .min_h_0()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::open_selected))
            .on_action(cx.listener(Self::close_selected))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::copy_value))
            .when_some(self.message.clone(), |this, (message, color)| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(Label::new(message).size(LabelSize::Small).color(color)),
                )
            })
            .child(
                v_flex()
                    .id("value-rows")
                    .max_h(rems(16.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows),
            )
            .children(self.render_long_value(cx))
    }
}
