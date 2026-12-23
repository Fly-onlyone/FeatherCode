//! Go to Super Method, which only rust-analyzer can answer: its "go to declaration" on a method of
//! a trait implementation leads to the trait's method. The LSP has no request for this, and the
//! project layer has no type hierarchy to build it from.

use std::borrow::Cow;

use editor::{Editor, hover_links::HoverLink};
use gpui::{App, Context, Entity, TaskExt as _, WeakEntity, Window};
use language::{Anchor, Buffer, Point, ToOffset as _};
use project::LocationLink;
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

pub(crate) struct SuperMethodNotice;

pub(crate) fn go_to_super_method(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(project) = editor.project().cloned() else {
        return;
    };
    let workspace = editor.workspace().map(|workspace| workspace.downgrade());
    let display_snapshot = editor.display_snapshot(cx);
    let head = editor.selections.newest::<Point>(&display_snapshot).head();
    let multi_buffer = editor.buffer().read(cx);
    let Some((buffer, position)) = multi_buffer.text_anchor_for_position(head, cx) else {
        return;
    };

    let is_rust = buffer
        .read(cx)
        .language_at(position)
        .is_some_and(|language| language.name() == "Rust");
    if !is_rust {
        show_notice(
            workspace,
            "Go to Super Method is only available for Rust",
            window,
            cx,
        );
        return;
    }
    let Some(method_name) = enclosing_function_name(&buffer, position, cx) else {
        show_notice(workspace, "The cursor is not in a method", window, cx);
        return;
    };

    let declarations = project.update(cx, |project, cx| {
        project.declarations(&buffer, method_name, cx)
    });
    cx.spawn_in(window, async move |editor, cx| {
        let declarations = declarations.await?.unwrap_or_default();
        let navigation = editor.update_in(cx, |editor, window, cx| {
            // A method with no parent is its own declaration.
            let parents = declarations
                .into_iter()
                .filter(|link| !contains(link, &buffer, method_name, cx))
                .map(HoverLink::Text)
                .collect::<Vec<_>>();
            if parents.is_empty() {
                show_notice(workspace, "No super method found", window, cx);
                None
            } else {
                Some(editor.navigate_to_hover_links(None, parents, None, false, window, cx))
            }
        })?;
        if let Some(navigation) = navigation {
            navigation.await?;
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

fn enclosing_function_name(buffer: &Entity<Buffer>, position: Anchor, cx: &App) -> Option<Anchor> {
    let snapshot = buffer.read(cx).snapshot();
    let offset = position.to_offset(&snapshot);
    snapshot
        .outline_items_containing(offset..offset, true, None)
        .into_iter()
        .rev()
        .find(|item| item.text.split_whitespace().any(|word| word == "fn"))
        .map(|item| item.selection_range.start)
}

fn contains(link: &LocationLink, buffer: &Entity<Buffer>, position: Anchor, cx: &App) -> bool {
    if link.target.buffer != *buffer {
        return false;
    }
    let snapshot = buffer.read(cx).snapshot();
    let offset = position.to_offset(&snapshot);
    let start = link.target.range.start.to_offset(&snapshot);
    let end = link.target.range.end.to_offset(&snapshot);
    (start..=end).contains(&offset)
}

pub(crate) fn show_notice(
    workspace: Option<WeakEntity<Workspace>>,
    message: impl Into<Cow<'static, str>>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = workspace else {
        return;
    };
    let message = message.into();
    // Deferred because the workspace may not be updated while one of its items is.
    window.defer(cx, move |_, cx| {
        workspace
            .update(cx, |workspace, cx| {
                let toast = Toast::new(NotificationId::unique::<SuperMethodNotice>(), message);
                workspace.show_toast(toast.autohide(), cx);
            })
            .log_err();
    });
}
