//! Feather: a rendering of a file beside or instead of its code, in the tab of the file, as the
//! Markdown preview of a JetBrains IDE.

use gpui::{AnyElement, AnyView, App, Context, FocusHandle, Subscription, WeakFocusHandle, Window};
use ui::prelude::*;

use crate::Editor;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileViewMode {
    #[default]
    Editor,
    EditorAndPreview,
    Preview,
}

pub(crate) struct FileView {
    mode: FileViewMode,
    view: AnyView,
    focus_handle: FocusHandle,
    _focus_subscription: Subscription,
}

impl Editor {
    pub fn file_view_mode(&self) -> FileViewMode {
        self.file_view
            .as_ref()
            .map_or(FileViewMode::Editor, |file_view| file_view.mode)
    }

    /// The rendering beside or instead of the code, if there is one.
    pub fn file_view(&self) -> Option<AnyView> {
        self.file_view
            .as_ref()
            .map(|file_view| file_view.view.clone())
    }

    /// Shows `view` as `mode` says. It must not hold the editor strongly, which holds it.
    pub fn show_file_view(
        &mut self,
        mode: FileViewMode,
        view: AnyView,
        focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode == FileViewMode::Editor {
            self.close_file_view(window, cx);
            return;
        }
        // Without the code, the tab hands its focus on to the rendering.
        let focus_subscription = cx.on_focus(&self.focus_handle, window, |editor, window, cx| {
            if let Some(file_view) = &editor.file_view
                && file_view.mode == FileViewMode::Preview
            {
                window.focus(&file_view.focus_handle, cx);
            }
        });
        if self.tab_has_focus(window, cx) {
            let focused = if mode == FileViewMode::Preview {
                &focus_handle
            } else {
                &self.focus_handle
            };
            window.focus(focused, cx);
        }
        self.file_view = Some(FileView {
            mode,
            view,
            focus_handle,
            _focus_subscription: focus_subscription,
        });
        cx.notify();
    }

    /// Back to the code alone.
    pub fn close_file_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.tab_has_focus(window, cx);
        if self.file_view.take().is_some() {
            if had_focus {
                window.focus(&self.focus_handle, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn is_file_view_focus(&self, handle: &WeakFocusHandle) -> bool {
        self.file_view
            .as_ref()
            .is_some_and(|file_view| *handle == file_view.focus_handle)
    }

    /// A file that shows its rendering behind other tabs must not take the keyboard from them.
    fn tab_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .file_view
                .as_ref()
                .is_some_and(|file_view| file_view.focus_handle.contains_focused(window, cx))
    }

    pub(crate) fn render_with_file_view(
        &self,
        code: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(file_view) = &self.file_view else {
            return code;
        };
        match file_view.mode {
            FileViewMode::Editor => code,
            FileViewMode::EditorAndPreview => h_flex()
                .size_full()
                .child(div().h_full().flex_1().min_w_0().child(code))
                .child(
                    v_flex()
                        .h_full()
                        .flex_1()
                        .min_w_0()
                        .border_l_1()
                        .border_color(cx.theme().colors().border)
                        .child(file_view.view.clone()),
                )
                .into_any_element(),
            // The focus of the editor stays in the tree, or its tab would lose the keyboard.
            FileViewMode::Preview => v_flex()
                .size_full()
                .track_focus(&self.focus_handle)
                .child(file_view.view.clone())
                .into_any_element(),
        }
    }
}
