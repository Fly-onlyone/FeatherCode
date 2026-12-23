//! The line above the text of a file that is too large for highlighting and a language server.

use editor::Editor;
use gpui::{Context, Entity, EventEmitter, Subscription, Window};
use language::{Buffer, BufferEvent};
use project::lsp_store::FEATHER_LARGE_FILE_BYTES;
use ui::prelude::*;
use workspace::{ItemHandle, ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView};

const TEXT: &str = "The file is larger than 2.5 MB. Highlighting and the language server are off.";

/// An item of the toolbar of a pane.
#[derive(Default)]
pub struct LargeFileNotice {
    shown: bool,
    _subscription: Option<Subscription>,
}

impl EventEmitter<ToolbarItemEvent> for LargeFileNotice {}

/// A language that the user picked turns both on again.
fn is_left_out(buffer: &Entity<Buffer>, cx: &App) -> bool {
    let buffer = buffer.read(cx);
    buffer.len() > FEATHER_LARGE_FILE_BYTES
        && buffer.file().is_some()
        && buffer.language().is_none()
}

fn location(shown: bool) -> ToolbarItemLocation {
    if shown {
        ToolbarItemLocation::Secondary
    } else {
        ToolbarItemLocation::Hidden
    }
}

impl ToolbarItemView for LargeFileNotice {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        let buffer = active_pane_item
            .and_then(|item| item.downcast::<Editor>())
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
        self.shown = buffer
            .as_ref()
            .is_some_and(|buffer| is_left_out(buffer, cx));
        self._subscription = buffer.map(|buffer| {
            cx.subscribe(&buffer, |this, buffer, event, cx| {
                if matches!(event, BufferEvent::LanguageChanged(_)) {
                    this.shown = is_left_out(&buffer, cx);
                    cx.emit(ToolbarItemEvent::ChangeLocation(location(this.shown)));
                    cx.notify();
                }
            })
        });
        location(self.shown)
    }
}

impl Render for LargeFileNotice {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("large_file_notice")
            .debug_selector(|| "large_file_notice".into())
            .gap_2()
            .px_1()
            .child(
                Icon::new(IconName::Info)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(Label::new(TEXT).size(LabelSize::Small).color(Color::Muted))
    }
}
