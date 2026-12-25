mod line_ending_indicator;

use editor::Editor;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Task, WeakEntity, actions};
use language::{Buffer, LineEnding};
pub use line_ending_indicator::LineEndingIndicator;
use picker::{Picker, PickerDelegate};
use project::Project;
use std::sync::Arc;
use ui::{ListItem, ListItemSpacing, prelude::*};
use workspace::{ModalView, Workspace, notifications::DetachAndPromptErr as _};

actions!(
    line_ending_selector,
    [
        /// Toggles the line ending selector modal.
        Toggle
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(LineEndingSelector::register).detach();
}

pub struct LineEndingSelector {
    picker: Entity<Picker<LineEndingSelectorDelegate>>,
}

impl LineEndingSelector {
    fn register(editor: &mut Editor, _window: Option<&mut Window>, cx: &mut Context<Editor>) {
        let editor_handle = cx.weak_entity();
        editor
            .register_action(move |_: &Toggle, window, cx| {
                Self::toggle(&editor_handle, window, cx);
            })
            .detach();
    }

    fn toggle(editor: &WeakEntity<Editor>, window: &mut Window, cx: &mut App) {
        let Some((workspace, buffer)) = editor
            .update(cx, |editor, cx| {
                Some((editor.workspace(), editor.active_buffer(cx)?))
            })
            .ok()
            .flatten()
        else {
            return;
        };
        // Feather: the editor behind a restored preview is in no pane and knows no workspace.
        let Some(workspace) = workspace.or_else(|| Workspace::for_window(window, cx)) else {
            return;
        };

        workspace.update(cx, |workspace, cx| {
            let project = workspace.project().clone();
            workspace.toggle_modal(window, cx, move |window, cx| {
                LineEndingSelector::new(buffer, project, window, cx)
            });
        })
    }

    fn new(
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let line_ending = buffer.read(cx).line_ending();
        let delegate =
            LineEndingSelectorDelegate::new(cx.entity().downgrade(), buffer, project, line_ending);
        let picker = cx.new(|cx| Picker::nonsearchable_uniform_list(delegate, window, cx));
        Self { picker }
    }
}

impl Render for LineEndingSelector {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().child(self.picker.clone())
    }
}

impl Focusable for LineEndingSelector {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for LineEndingSelector {}
impl ModalView for LineEndingSelector {}

struct LineEndingSelectorDelegate {
    line_ending_selector: WeakEntity<LineEndingSelector>,
    buffer: Entity<Buffer>,
    project: Entity<Project>,
    line_ending: LineEnding,
    matches: Vec<LineEnding>,
    selected_index: usize,
}

impl LineEndingSelectorDelegate {
    fn new(
        line_ending_selector: WeakEntity<LineEndingSelector>,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        line_ending: LineEnding,
    ) -> Self {
        let matches = vec![LineEnding::Unix, LineEnding::Windows];
        // Feather: the list starts on the line ending of the file, so Enter at once keeps it.
        let selected_index = matches
            .iter()
            .position(|candidate| *candidate == line_ending)
            .unwrap_or(0);
        Self {
            line_ending_selector,
            buffer,
            project,
            line_ending,
            matches,
            selected_index,
        }
    }
}

impl PickerDelegate for LineEndingSelectorDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "line ending selector"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Select a line ending…".into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        // Feather: choosing the line ending the file has neither changes nor saves it.
        if let Some(line_ending) = self.matches.get(self.selected_index).copied()
            && line_ending != self.buffer.read(cx).line_ending()
        {
            self.buffer.update(cx, |this, cx| {
                this.set_line_ending(line_ending, cx);
            });
            let buffer = self.buffer.clone();
            let project = self.project.clone();
            window.defer(cx, move |window, cx| {
                project
                    .update(cx, |this, cx| this.save_buffer(buffer, cx))
                    .detach_and_prompt_err("The file could not be saved", window, cx, |_, _, _| {
                        None
                    });
            });
        }
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.line_ending_selector
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .ok();
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        _query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> gpui::Task<()> {
        return Task::ready(());
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let line_ending = self.matches.get(ix)?;
        let label = line_ending.label();

        let mut list_item = ListItem::new(ix)
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected)
            .child(Label::new(label));

        if &self.line_ending == line_ending {
            list_item = list_item.end_slot(Icon::new(IconName::Check).color(Color::Muted));
        }

        Some(list_item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::path::Path;
    use workspace::{AppState, MultiWorkspace, StatusItemView as _, item::test::TestItem};

    #[gpui::test]
    async fn test_list_starts_on_the_line_ending_of_the_file(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let root = Path::new(if cfg!(windows) { "C:\\root" } else { "/root" });
        let path = root.join("file.txt");
        app_state.fs.create_dir(root).await.unwrap();
        app_state
            .fs
            .as_fake()
            .insert_file(&path, b"one\r\ntwo\r\n".to_vec())
            .await;
        let project = Project::test(app_state.fs.clone(), [root], cx).await;
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer(&path, cx))
            .await
            .unwrap();
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));

        let (selector, cx) = cx.add_window_view(|window, cx| {
            LineEndingSelector::new(buffer.clone(), project.clone(), window, cx)
        });
        let picker = selector.read_with(cx, |selector, _| selector.picker.clone());

        picker.update_in(cx, |picker, window, cx| {
            picker.delegate.confirm(false, window, cx)
        });
        cx.run_until_parked();
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.line_ending(), LineEnding::Windows);
            assert!(buffer.is_dirty(), "the same line ending must not save");
        });

        picker.update_in(cx, |picker, window, cx| {
            picker.delegate.set_selected_index(0, window, cx);
            picker.delegate.confirm(false, window, cx);
        });
        cx.run_until_parked();
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.line_ending(), LineEnding::Unix);
            assert!(!buffer.is_dirty());
        });
    }

    #[gpui::test]
    async fn test_preview_shows_and_changes_the_line_ending_of_its_file(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let buffer = cx.new(|cx| Buffer::local("one\r\ntwo", cx));
        // As behind a restored preview, the editor is in no pane.
        let editor =
            cx.update(|window, cx| cx.new(|cx| Editor::for_buffer(buffer, None, window, cx)));
        let preview = cx.new(|cx| {
            let mut item = TestItem::new(cx);
            item.acts_as = Some(editor.clone().into_any());
            item
        });
        let indicator = cx.new(|_| LineEndingIndicator::default());

        indicator.update_in(cx, |indicator, window, cx| {
            indicator.set_active_pane_item(Some(&preview), window, cx);
        });
        indicator.read_with(cx, |indicator, _| {
            assert_eq!(indicator.line_ending(), Some(LineEnding::Windows));
        });

        cx.update(|window, cx| LineEndingSelector::toggle(&editor.downgrade(), window, cx));
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.active_modal::<LineEndingSelector>(cx).is_some());
        });
    }
}
