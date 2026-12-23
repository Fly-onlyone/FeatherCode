//! The documentation tab: what the popup of a symbol showed, kept beside the code.

use editor::{Editor, hover_markdown_style, hover_popover::open_markdown_url};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle, SharedString,
    WeakEntity, Window,
};
use markdown::{Markdown, MarkdownElement};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{Item, Workspace};

pub(crate) struct DocumentationTab {
    pub markdown: Entity<Markdown>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

impl EventEmitter<()> for DocumentationTab {}

impl Focusable for DocumentationTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for DocumentationTab {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Documentation".into()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Book))
    }
}

impl Render for DocumentationTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.clone();
        div()
            .id("documentation_tab")
            .key_context("FeatherDocumentation")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .bg(cx.theme().colors().editor_background)
            .p_4()
            .child(
                MarkdownElement::new(self.markdown.clone(), hover_markdown_style(window, cx))
                    .on_url_click(move |link, window, cx| {
                        open_markdown_url(workspace.upgrade(), link, window, cx)
                    }),
            )
    }
}

/// Shows the text in the documentation tab, which opens at the side without taking the focus.
/// There is one such tab, which shows what was kept last.
pub(crate) fn keep(
    markdown: Entity<Markdown>,
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(workspace) = editor.workspace().map(|workspace| workspace.downgrade()) else {
        return;
    };
    // Deferred because the workspace may not be updated while one of its items is.
    window.defer(cx, move |window, cx| {
        workspace
            .update(cx, |workspace, cx| show(workspace, markdown, window, cx))
            .log_err();
    });
}

fn show(
    workspace: &mut Workspace,
    markdown: Entity<Markdown>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace.items_of_type::<DocumentationTab>(cx).next();
    if let Some(tab) = existing {
        tab.update(cx, |tab, cx| {
            tab.markdown = markdown;
            tab.scroll_handle = ScrollHandle::new();
            cx.notify();
        });
        workspace.activate_item(&tab, false, false, window, cx);
        return;
    }
    let weak = workspace.weak_handle();
    let tab = cx.new(|cx| DocumentationTab {
        markdown,
        workspace: weak,
        focus_handle: cx.focus_handle(),
        scroll_handle: ScrollHandle::new(),
    });
    let focused = window.focused(cx);
    let pane = workspace.adjacent_pane(window, cx);
    workspace.add_item(pane, Box::new(tab), None, false, false, window, cx);
    // A pane that is split off takes the focus for itself.
    if let Some(focused) = focused {
        window.focus(&focused, cx);
    }
}
