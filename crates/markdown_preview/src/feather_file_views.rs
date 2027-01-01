//! Feather: the three views of a Markdown file in its own tab, as in JetBrains IDEs: the editor,
//! the editor and the preview side by side, and the preview.

use db::kvp::KeyValueStore;
use ui::{TintColor, Tooltip};
use zed_actions::buffer_search::Deploy;

use super::*;

impl EditorState {
    fn editor(&self) -> Option<Entity<Editor>> {
        self.editor.upgrade()
    }
}

/// Shows the file of `editor` as `mode` says, and returns the preview if there is one now.
pub fn set_view_mode(
    workspace: &Workspace,
    editor: &Entity<Editor>,
    mode: FileViewMode,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<MarkdownPreviewView>> {
    if mode == FileViewMode::Editor {
        show_code(editor, window, cx);
        return None;
    }

    // A preview that is there already keeps its place.
    let existing = editor
        .read(cx)
        .file_view()
        .and_then(|view| view.downcast::<MarkdownPreviewView>().ok());
    let preview = match existing {
        Some(preview) => preview,
        None => MarkdownPreviewView::new(
            MarkdownPreviewMode::Embedded,
            editor.clone(),
            workspace.weak_handle(),
            workspace.project().read(cx).languages().clone(),
            window,
            cx,
        ),
    };
    show_preview(editor, preview.clone(), mode, window, cx);
    Some(preview)
}

fn show_preview(
    editor: &Entity<Editor>,
    preview: Entity<MarkdownPreviewView>,
    mode: FileViewMode,
    window: &mut Window,
    cx: &mut App,
) {
    let focus_handle = preview.focus_handle(cx);
    editor.update(cx, |editor, cx| {
        editor.show_file_view(mode, preview.into(), focus_handle, window, cx)
    });
    remember_view(editor, mode, cx);
}

pub(super) fn show_code(editor: &Entity<Editor>, window: &mut Window, cx: &mut App) {
    editor.update(cx, |editor, cx| editor.close_file_view(window, cx));
    remember_view(editor, FileViewMode::Editor, cx);
}

/// What a tab with a Markdown file shows when it is added: after a restart what it showed before,
/// the preview if the settings ask for it, and else what another tab of the file shows.
pub(super) fn show_view_of_new_tab(
    workspace: &Workspace,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // The same editor is added again when its tab moves, which must not change what it shows.
    let editor_id = editor.entity_id();
    if !cx
        .global_mut::<SuppressedAutoPreviews>()
        .0
        .insert(editor_id)
    {
        return;
    }
    App::observe_release(cx, editor, move |_, cx| {
        cx.global_mut::<SuppressedAutoPreviews>()
            .0
            .remove(&editor_id);
    })
    .detach();

    let mode = if workspace.is_restoring() {
        remembered_view(editor, cx)
    } else if MarkdownPreviewSettings::get_global(cx).open_markdown_files_in_preview {
        Some(FileViewMode::Preview)
    } else {
        view_of_another_tab(workspace, editor, cx)
    };
    match mode {
        Some(mode) => {
            set_view_mode(workspace, editor, mode, window, cx);
        }
        None => remember_view(editor, FileViewMode::Editor, cx),
    }
}

fn view_of_another_tab(
    workspace: &Workspace,
    editor: &Entity<Editor>,
    cx: &App,
) -> Option<FileViewMode> {
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    workspace
        .items_of_type::<Editor>(cx)
        .filter(|other| other != editor)
        .filter(|other| other.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(&buffer))
        .map(|other| other.read(cx).file_view_mode())
        .find(|mode| *mode != FileViewMode::Editor)
}

/// Where the view of a file of this computer is kept over a restart.
fn view_key(editor: &Entity<Editor>, cx: &App) -> Option<String> {
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let path = buffer.read(cx).file()?.as_local()?.abs_path(cx);
    Some(format!("feather_markdown_view:{}", path.display()))
}

fn remember_view(editor: &Entity<Editor>, mode: FileViewMode, cx: &App) {
    let Some(key) = view_key(editor, cx) else {
        return;
    };
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        match mode {
            FileViewMode::Editor => store.delete_kvp(key).await,
            FileViewMode::EditorAndPreview => store.write_kvp(key, "split".into()).await,
            FileViewMode::Preview => store.write_kvp(key, "preview".into()).await,
        }
    });
}

fn remembered_view(editor: &Entity<Editor>, cx: &App) -> Option<FileViewMode> {
    let key = view_key(editor, cx)?;
    match KeyValueStore::global(cx)
        .read_kvp(&key)
        .log_err()??
        .as_str()
    {
        "split" => Some(FileViewMode::EditorAndPreview),
        "preview" => Some(FileViewMode::Preview),
        _ => None,
    }
}

/// The buttons at the right of the tab row of a Markdown file.
pub fn view_mode_buttons(editor: &Entity<Editor>, cx: &App) -> Option<AnyElement> {
    let current = editor.read(cx).file_view_mode();
    if current == FileViewMode::Editor && !MarkdownPreviewView::is_markdown_file(editor, cx) {
        return None;
    }
    let button = |mode: FileViewMode, id: &'static str, label: &'static str, icon: IconName| {
        let editor = editor.clone();
        IconButton::new(id, icon)
            .icon_size(IconSize::Small)
            .tab_index(0isize)
            .toggle_state(mode == current)
            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
            .aria_label(label)
            .on_click(move |_, window, cx| {
                let Some(workspace) = editor.read(cx).workspace() else {
                    return;
                };
                workspace.update(cx, |workspace, cx| {
                    workspace.activate_item(&editor, true, true, window, cx);
                    set_view_mode(workspace, &editor, mode, window, cx);
                });
            })
    };
    Some(
        h_flex()
            .gap(DynamicSpacing::Base01.rems(cx))
            .child(
                button(
                    FileViewMode::Editor,
                    "markdown-editor-only",
                    "Editor",
                    IconName::Code,
                )
                .tooltip(Tooltip::text("Editor")),
            )
            .child(
                button(
                    FileViewMode::EditorAndPreview,
                    "markdown-editor-and-preview",
                    "Editor and Preview",
                    IconName::Split,
                )
                .tooltip(|_, cx| {
                    Tooltip::for_action("Editor and Preview", &OpenPreviewToTheSide, cx)
                }),
            )
            .child(
                button(
                    FileViewMode::Preview,
                    "markdown-preview-only",
                    "Preview",
                    IconName::Eye,
                )
                .tooltip(|_, cx| Tooltip::for_action("Preview", &OpenPreview, cx)),
            )
            .into_any_element(),
    )
}

impl MarkdownPreviewView {
    pub(super) fn source_editor(&self) -> Option<Entity<Editor>> {
        self.active_editor.as_ref().and_then(EditorState::editor)
    }

    /// What a key does: the view that it names, or the editor if that view is open.
    pub(super) fn toggle_view_mode(
        workspace: &mut Workspace,
        mode: FileViewMode,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(editor) = workspace
            .item_for_action(window, cx)
            .and_then(|item| item.downcast::<Editor>())
            .filter(|editor| {
                Self::is_markdown_file(editor, cx)
                    || editor.read(cx).file_view_mode() != FileViewMode::Editor
            })
        else {
            cx.propagate();
            return;
        };
        let mode = if editor.read(cx).file_view_mode() == mode {
            FileViewMode::Editor
        } else {
            mode
        };
        // The menu of a tab also asks this for a file behind others, which then comes to the front.
        workspace.activate_item(&editor, true, true, window, cx);
        set_view_mode(workspace, &editor, mode, window, cx);
    }

    /// Opens a file, or goes to its tab, and shows its preview there.
    pub(super) fn open_in_preview(
        project_path: ProjectPath,
        pane: Option<Entity<Pane>>,
        link_target: Option<PreviewLinkTarget>,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<Result<()>> {
        let open = workspace.open_path(
            project_path,
            pane.map(|pane| pane.downgrade()),
            true,
            window,
            cx,
        );
        cx.spawn_in(window, async move |workspace, cx| {
            let item = open.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                let Some(editor) = item.downcast::<Editor>() else {
                    return;
                };
                if let Some(preview) =
                    set_view_mode(workspace, &editor, FileViewMode::Preview, window, cx)
                {
                    preview.update(cx, |preview, cx| {
                        preview.navigate_to_link_target(link_target, window, cx);
                    });
                }
            })
        })
    }

    pub(super) fn show_code_for_search(
        &mut self,
        _: &Deploy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.source_editor()
            && editor.read(cx).file_view_mode() == FileViewMode::Preview
        {
            let preview = cx.entity();
            window.defer(cx, move |window, cx| {
                show_preview(&editor, preview, FileViewMode::EditorAndPreview, window, cx);
            });
        }
        // The search bar of the pane opens for the editor.
        cx.propagate();
    }
}
