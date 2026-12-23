//! Feather: the file templates of the user, or of a project, with an editor for each.

use std::{path::Path, sync::Arc, time::Duration};

use editor::{Editor, EditorEvent, actions::Cancel as EditorCancel};
use feather_templates::{
    store::{self, FolderContents, Listed, TemplateFolder, TemplateKey},
    template_language,
};
use fs::Fs;
use gpui::{
    AnyElement, Entity, Focusable as _, ScrollHandle, SharedString, Subscription, Task, WeakEntity,
};
use language::{Buffer, LanguageRegistry};
use ui::prelude::*;
use ui_input::InputField;
use util::ResultExt as _;

use crate::{
    SettingsUiFile, SettingsWindow, all_projects,
    feather_pages::{record_template_changes, template_files},
    settings_dialog::SettingsWrites,
};

const SAVE_DELAY: Duration = Duration::from_millis(400);
const NEW_NAME: &str = "Unnamed";
const NEW_EXTENSION: &str = "txt";

pub(crate) fn render_file_templates_page(
    settings_window: &SettingsWindow,
    _scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let (id, folder) = match &settings_window.current_file {
        SettingsUiFile::Project((worktree_id, _)) => {
            let root = all_projects(settings_window.original_window.as_ref(), cx)
                .filter(|project| project.read(cx).is_local())
                .find_map(|project| {
                    let worktree = project.read(cx).worktree_for_id(*worktree_id, cx)?;
                    Some(worktree.read(cx).abs_path())
                });
            let Some(root) = root else {
                return Label::new(
                    "The templates of a project on another computer are not edited.",
                )
                .color(Color::Muted)
                .into_any_element();
            };
            (
                SharedString::from(format!(
                    "feather-file-templates-{}",
                    usize::from(*worktree_id)
                )),
                TemplateFolder::project(&root),
            )
        }
        _ => ("feather-file-templates".into(), TemplateFolder::user()),
    };
    let app_state = workspace::AppState::global(cx);
    let fs = app_state.fs.clone();
    let languages = app_state.languages.clone();
    let writes = settings_window.dialog.writes.clone();
    // A new one after Reset, which puts files back.
    let key = SharedString::from(format!("{id}-{}", settings_window.dialog.generation));
    window
        .use_keyed_state(key, cx, move |window, cx| {
            FileTemplatesPage::new(folder, fs, languages, writes, window, cx)
        })
        .into_any_element()
}

enum Change {
    Save(TemplateKey, String),
    Create(TemplateKey, String),
    Rename(TemplateKey, TemplateKey),
    Remove(TemplateKey),
    Reset(TemplateKey),
}

impl Change {
    async fn apply(self, folder: &TemplateFolder, fs: &Arc<dyn Fs>) -> anyhow::Result<()> {
        match self {
            Self::Save(key, text) => folder.save(fs, &key, &text).await,
            Self::Create(key, text) => folder.create(fs, &key, &text).await,
            Self::Rename(from, to) => folder.rename(fs, &from, &to).await,
            Self::Remove(key) => folder.remove(fs, &key).await,
            Self::Reset(key) => folder.reset(fs, &key).await,
        }
    }
}

/// Applies a change and remembers the files it changed, for Cancel.
async fn apply_change(
    change: Change,
    folder: &TemplateFolder,
    fs: &Arc<dyn Fs>,
    writes: &SettingsWrites,
) -> anyhow::Result<()> {
    let before = template_files(fs, folder).await;
    let result = change.apply(folder, fs).await;
    let after = template_files(fs, folder).await;
    record_template_changes(writes, &before, &after);
    result
}

struct FileTemplatesPage {
    writes: SettingsWrites,
    folder: TemplateFolder,
    fs: Arc<dyn Fs>,
    languages: Arc<LanguageRegistry>,
    list: Vec<Listed>,
    selected: Option<TemplateKey>,
    name_field: Entity<InputField>,
    extension_field: Entity<InputField>,
    /// A new one for each selection, so that undo never brings back another template.
    editor: Entity<Editor>,
    _editor_edits: Subscription,
    /// What the editor holds when nothing is left to save.
    saved_text: String,
    error: Option<SharedString>,
    settings_problem: Option<SharedString>,
    template_problem: Option<SharedString>,
    /// Every change waits for the one before it.
    write: Task<()>,
    save_later: Option<Task<()>>,
    scroll_handle: ScrollHandle,
}

impl FileTemplatesPage {
    fn new(
        folder: TemplateFolder,
        fs: Arc<dyn Fs>,
        languages: Arc<LanguageRegistry>,
        writes: SettingsWrites,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_field = cx.new(|cx| {
            InputField::new(window, cx, "Template name")
                .label("Name")
                .tab_index(0)
        });
        let extension_field = cx.new(|cx| {
            InputField::new(window, cx, "Extension")
                .label("Extension")
                .tab_index(0)
        });
        let (editor, editor_edits) =
            Self::build_editor(String::new(), true, &languages, window, cx);
        cx.on_release(|this, cx| {
            let previous = std::mem::replace(&mut this.write, Task::ready(()));
            let unsaved = this.unsaved(cx);
            let folder = this.folder.clone();
            let fs = this.fs.clone();
            let writes = this.writes.clone();
            cx.spawn(async move |_| {
                previous.await;
                if let Some((key, text)) = unsaved {
                    apply_change(Change::Save(key, text), &folder, &fs, &writes)
                        .await
                        .log_err();
                }
            })
            .detach();
        })
        .detach();

        let mut this = Self {
            writes,
            folder,
            fs,
            languages,
            list: Vec::new(),
            selected: None,
            name_field,
            extension_field,
            editor,
            _editor_edits: editor_edits,
            saved_text: String::new(),
            error: None,
            settings_problem: None,
            template_problem: None,
            write: Task::ready(()),
            save_later: None,
            scroll_handle: ScrollHandle::new(),
        };
        this.load(window, cx);
        this
    }

    fn build_editor(
        text: String,
        read_only: bool,
        languages: &Arc<LanguageRegistry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, Subscription) {
        let languages = languages.clone();
        let editor = cx.new(|cx| {
            let buffer = cx.new(|cx| {
                let buffer = Buffer::local(text, cx);
                buffer.set_language_registry(languages);
                buffer
            });
            let mut editor = Editor::for_buffer(buffer, None, window, cx);
            editor.set_show_wrap_guides(false, cx);
            editor.set_read_only(read_only);
            editor
        });
        let edits = cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.edited(cx);
            }
        });
        (editor, edits)
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.folder.clone();
        let fs = self.fs.clone();
        self.write = cx.spawn_in(window, async move |this, cx| {
            let contents = folder.load(&fs).await;
            this.update_in(cx, |this, window, cx| {
                this.show(contents, cx);
                let first = this.list.first().map(|listed| listed.template.key.clone());
                this.select(first, window, cx);
            })
            .log_err();
        });
    }

    fn show(&mut self, contents: anyhow::Result<FolderContents>, cx: &mut Context<Self>) {
        match contents {
            Ok(contents) => {
                self.list = if self.folder.is_user() {
                    store::user_list(&contents)
                } else {
                    store::project_list(&contents)
                };
                self.settings_problem = contents.settings_problem.map(Into::into);
            }
            Err(error) => self.error = Some(format!("{error:#}").into()),
        }
        cx.notify();
    }

    fn listed(&self, key: &TemplateKey) -> Option<&Listed> {
        self.list
            .iter()
            .find(|listed| listed.template.key.id() == key.id())
    }

    fn selected_listed(&self) -> Option<&Listed> {
        self.selected.as_ref().and_then(|key| self.listed(key))
    }

    fn unsaved(&self, cx: &App) -> Option<(TemplateKey, String)> {
        let key = self.selected.clone()?;
        let text = self.editor.read(cx).text(cx);
        (text != self.saved_text).then_some((key, text))
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx);
        self.template_problem = template_language::parse(&text)
            .err()
            .map(|error| error.to_string().into());
        cx.notify();
        if self.unsaved(cx).is_none() {
            return;
        }
        self.save_later = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_edits(cx)).log_err();
        }));
    }

    fn save_edits(&mut self, cx: &mut Context<Self>) {
        let Some((key, text)) = self.unsaved(cx) else {
            return;
        };
        self.saved_text = text.clone();
        let previous = std::mem::replace(&mut self.write, Task::ready(()));
        let folder = self.folder.clone();
        let fs = self.fs.clone();
        let writes = self.writes.clone();
        self.write = cx.spawn(async move |this, cx| {
            previous.await;
            let result = apply_change(Change::Save(key, text), &folder, &fs, &writes).await;
            let contents = folder.load(&fs).await;
            this.update(cx, |this, cx| {
                this.error = result.err().map(|error| format!("{error:#}").into());
                this.show(contents, cx);
                this.refresh_menus(cx);
            })
            .log_err();
        });
    }

    fn refresh_menus(&self, cx: &App) {
        if self.folder.is_user() {
            feather_templates::refresh_user_templates(self.fs.clone(), cx).detach();
        }
    }

    /// Applies a change of the list, then selects `on_success`, or `on_failure` after an error.
    fn apply(
        &mut self,
        change: Change,
        on_success: Option<TemplateKey>,
        on_failure: Option<TemplateKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = std::mem::replace(&mut self.write, Task::ready(()));
        let folder = self.folder.clone();
        let fs = self.fs.clone();
        let writes = self.writes.clone();
        self.write = cx.spawn_in(window, async move |this, cx| {
            previous.await;
            let result = apply_change(change, &folder, &fs, &writes).await;
            let contents = folder.load(&fs).await;
            this.update_in(cx, |this, window, cx| {
                this.show(contents, cx);
                let selected = match result {
                    Ok(()) => {
                        this.error = None;
                        on_success
                    }
                    Err(error) => {
                        this.error = Some(format!("{error:#}").into());
                        on_failure
                    }
                };
                this.select(selected, window, cx);
                this.refresh_menus(cx);
            })
            .log_err();
        });
    }

    fn select(&mut self, key: Option<TemplateKey>, window: &mut Window, cx: &mut Context<Self>) {
        self.save_edits(cx);
        self.save_later = None;
        let listed = key.as_ref().and_then(|key| self.listed(key));
        let (key, text, read_only, bundled, problem) = match listed {
            Some(listed) => {
                let template = &listed.template;
                let (text, problem) = match &template.text {
                    Ok(text) => (template_language::normalize_line_breaks(text), None),
                    Err(problem) => (String::new(), Some(format!("This file {problem}"))),
                };
                (
                    Some(template.key.clone()),
                    text,
                    listed.removed || problem.is_some(),
                    listed.bundled,
                    problem,
                )
            }
            None => (None, String::new(), true, false, None),
        };
        self.selected = key.clone();
        self.saved_text = text.clone();
        self.template_problem = problem.map(Into::into).or_else(|| {
            template_language::parse(&text)
                .err()
                .map(|error| error.to_string().into())
        });
        let (name, extension) = key.as_ref().map_or_else(Default::default, |key| {
            (key.name.clone(), key.extension.clone())
        });
        for (field, value) in [
            (&self.name_field, name),
            (&self.extension_field, extension.clone()),
        ] {
            let input = field.read(cx).editor().clone();
            // A read-only field does not take the new text either.
            input.set_read_only(false, cx);
            input.set_text(&value, window, cx);
            input.set_read_only(bundled || key.is_none(), cx);
        }
        (self.editor, self._editor_edits) =
            Self::build_editor(text, read_only, &self.languages, window, cx);
        self.highlight(key, extension, cx);
        cx.notify();
    }

    fn highlight(&self, key: Option<TemplateKey>, extension: String, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        cx.spawn(async move |this, cx| {
            let path = format!("template.{extension}");
            let language = languages
                .load_language_for_file_path(Path::new(&path))
                .await
                .ok();
            this.update(cx, |this, cx| {
                if this.selected != key {
                    return;
                }
                let buffer = this.editor.read(cx).buffer().read(cx).as_singleton();
                if let Some(buffer) = buffer {
                    buffer.update(cx, |buffer, cx| buffer.set_language(language, cx));
                }
            })
            .log_err();
        })
        .detach();
    }

    /// `name`, or `name 2` and so on when it is taken.
    fn free_key(&self, name: &str, extension: &str) -> TemplateKey {
        let mut key = TemplateKey::new(name, extension);
        let mut number = 1;
        while self.listed(&key).is_some() {
            number += 1;
            key = TemplateKey::new(format!("{name} {number}"), extension);
        }
        key
    }

    fn new_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_edits(cx);
        let key = self.free_key(NEW_NAME, NEW_EXTENSION);
        let previous = self.selected.clone();
        self.apply(
            Change::Create(key.clone(), String::new()),
            Some(key),
            previous,
            window,
            cx,
        );
    }

    fn copy_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected.clone() else {
            return;
        };
        self.save_edits(cx);
        let text = self.editor.read(cx).text(cx);
        let key = self.free_key(&format!("{} copy", source.name), &source.extension);
        self.apply(
            Change::Create(key.clone(), text),
            Some(key),
            Some(source),
            window,
            cx,
        );
    }

    fn rename_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.selected.clone() else {
            return;
        };
        let to = TemplateKey::parse(
            &self.name_field.read(cx).text(cx),
            &self.extension_field.read(cx).text(cx),
        );
        match to {
            Ok(to) => {
                self.save_edits(cx);
                self.save_later = None;
                // Nothing is saved under the old name from here on.
                self.selected = None;
                self.apply(
                    Change::Rename(from.clone(), to.clone()),
                    Some(to),
                    Some(from),
                    window,
                    cx,
                );
            }
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    /// Removes or resets the selected template, which gives up its unsaved edits.
    fn discard(
        &mut self,
        change: fn(TemplateKey) -> Change,
        keep_selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.selected.take() else {
            return;
        };
        self.save_later = None;
        let selected_after = keep_selected.then(|| key.clone());
        self.apply(change(key.clone()), selected_after, Some(key), window, cx);
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.list.iter().enumerate().map(|(index, listed)| {
            let key = listed.template.key.clone();
            let mut label = if key.extension.is_empty() {
                key.name.clone()
            } else {
                format!("{}.{}", key.name, key.extension)
            };
            if listed.removed {
                label.push_str(" (removed)");
            } else if listed.changed {
                label.push_str(" (changed)");
            }
            let selected = self.selected.as_ref() == Some(&key);
            Button::new(("file-template", index), label)
                .full_width()
                .tab_index(0_isize)
                .toggle_state(selected)
                .when(listed.removed, |this| this.color(Color::Muted))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select(Some(key.clone()), window, cx);
                }))
        });
        v_flex()
            .w(rems(14.))
            .h_full()
            .flex_none()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("new-file-template", "New")
                            .tab_index(0_isize)
                            .style(ButtonStyle::OutlinedGhost)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_template(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("copy-file-template", "Copy")
                            .tab_index(0_isize)
                            .style(ButtonStyle::OutlinedGhost)
                            .disabled(self.selected.is_none())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.copy_template(window, cx)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("file-template-list")
                    .flex_1()
                    .min_h_0()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows)
                    .when(self.list.is_empty(), |this| {
                        this.child(Label::new("No templates yet.").color(Color::Muted))
                    }),
            )
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (bundled, changed, removed) = self
            .selected_listed()
            .map_or((false, false, false), |listed| {
                (listed.bundled, listed.changed, listed.removed)
            });
        let button = |id: &'static str, label: &'static str| {
            Button::new(id, label)
                .tab_index(0_isize)
                .style(ButtonStyle::OutlinedGhost)
        };
        h_flex()
            .gap_1()
            .when(self.selected.is_some() && !bundled, |this| {
                this.child(
                    button("rename-file-template", "Apply Name").on_click(
                        cx.listener(|this, _, window, cx| this.rename_template(window, cx)),
                    ),
                )
            })
            .when(self.selected.is_some() && !removed, |this| {
                this.child(
                    button("delete-file-template", "Delete").on_click(cx.listener(
                        |this, _, window, cx| this.discard(Change::Remove, false, window, cx),
                    )),
                )
            })
            .when(changed || removed, |this| {
                let label = if removed { "Restore" } else { "Reset" };
                this.child(button("reset-file-template", label).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.discard(Change::Reset, true, window, cx)
                    }),
                ))
            })
    }
}

impl Render for FileTemplatesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problems = [
            self.error.clone(),
            self.template_problem.clone(),
            self.settings_problem.clone(),
        ];
        let weak_page: WeakEntity<Self> = cx.weak_entity();
        h_flex()
            .size_full()
            .items_start()
            .gap_4()
            .px_8()
            .pt_2()
            .pb_8()
            .child(self.render_list(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(self.name_field.clone()))
                            .child(div().w(rems(10.)).child(self.extension_field.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            // The buttons below it stay visible in a small window.
                            .min_h_0()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            // Escape leaves the editor; it would otherwise cancel the settings.
                            .capture_action(move |_: &EditorCancel, window, cx| {
                                cx.stop_propagation();
                                weak_page
                                    .update(cx, |page, cx| {
                                        window.focus(&page.name_field.focus_handle(cx), cx);
                                    })
                                    .log_err();
                            })
                            .child(self.editor.clone()),
                    )
                    .children(problems.into_iter().flatten().map(|problem| {
                        Label::new(problem)
                            .size(LabelSize::Small)
                            .color(Color::Error)
                    }))
                    .child(self.render_actions(cx)),
            )
    }
}
