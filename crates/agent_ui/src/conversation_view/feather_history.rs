//! Feather: what a session shows when it is opened again: the differences of the files that the
//! agent changed, and where the user stopped it.

use super::*;

/// The differences are open as they were when the agent wrote the files. Upstream leaves them closed
/// behind a button that shows only under the mouse, because it builds the editors of a long session
/// at once. Here an editor is built when its entry comes into view.
pub(super) fn expand_restored_edits(view_state: &mut EntryViewState, thread: &AcpThread, cx: &App) {
    if !AgentSettings::get_global(cx).expand_edit_card || thread.parent_session_id().is_some() {
        return;
    }
    for entry in thread.entries() {
        if let AgentThreadEntry::ToolCall(call) = entry
            && call.diffs().next().is_some()
        {
            view_state.expand_tool_call(call.id.clone());
        }
    }
}

impl ThreadView {
    pub(super) fn build_restored_edit(
        &mut self,
        entry_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread = self.thread.read(cx);
        let Some(AgentThreadEntry::ToolCall(call)) = thread.entries().get(entry_index) else {
            return;
        };
        let view_state = self.entry_view_state.read(cx);
        let is_missing = view_state.is_tool_call_expanded(&call.id)
            && view_state.entry(entry_index).is_some_and(|entry| {
                call.diffs()
                    .any(|diff| entry.editor_for_diff(diff).is_none())
            });
        if is_missing {
            let thread = self.thread.clone();
            self.entry_view_state.update(cx, |view_state, cx| {
                view_state.materialize_entry(entry_index, &thread, window, cx);
            });
        }
    }

    /// The quiet line after the entry at which the user stopped the agent.
    pub(super) fn render_stop(&self, entry_index: usize, cx: &App) -> Option<AnyElement> {
        self.thread.read(cx).is_stopped_after(entry_index).then(|| {
            h_flex()
                .debug_selector(|| format!("stopped-after-{entry_index}"))
                .px_5()
                .py_1()
                .child(
                    Label::new("Stopped")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element()
        })
    }
}
