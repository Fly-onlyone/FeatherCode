//! Feather: what happens when the encoding of a file cannot hold all of its text. A save that the
//! user starts asks what to do. Every other save leaves the file unsaved and says why.

use std::collections::HashSet;

use anyhow::Result;
use gpui::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, EntityId, Global, PromptLevel,
    SharedString, Task, Window,
};
use language::Buffer;
use project::{
    Project, UTF_8, UnencodableCharacter, character_code, find_unencodable_character,
    unencodable_characters,
};
use util::{ResultExt as _, markdown::MarkdownInlineCode};

use crate::{
    Pane, Workspace,
    item::{ItemBufferKind, ItemHandle, SaveOptions},
    notifications::{NotificationId, simple_message_notification::MessageNotification},
    pane::shows_system_prompts,
};

const SAVE_AS_UTF_8: &str = "Save as UTF-8";
const SAVE_ANYWAY: &str = "Save anyway";

/// The buffers whose message was shown and which have not been saved since.
#[derive(Default)]
struct Told(HashSet<EntityId>);

impl Global for Told {}

struct UnsavedCharacters;

fn notification_id(buffer: EntityId) -> NotificationId {
    NotificationId::composite::<UnsavedCharacters>(("unsaved-characters", buffer))
}

/// [`ItemHandle::save`], with the question when the user may be asked. `false` when the user
/// cancelled.
pub(crate) async fn save(
    pane: &Entity<Pane>,
    item: &dyn ItemHandle,
    project: &Entity<Project>,
    options: SaveOptions,
    may_ask: bool,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    ask_until_saved(pane, item, project, may_ask, cx, |is_again, window, cx| {
        // The text was formatted by the attempt before.
        let options = SaveOptions {
            format: options.format && !is_again,
            force_format: options.force_format && !is_again,
            ..options
        };
        item.save(options, project.clone(), window, cx)
    })
    .await
}

/// Runs `attempt` until it saves. Its first argument says whether it ran before.
pub(crate) async fn ask_until_saved(
    pane: &Entity<Pane>,
    item: &dyn ItemHandle,
    project: &Entity<Project>,
    may_ask: bool,
    cx: &mut AsyncWindowContext,
    mut attempt: impl FnMut(bool, &mut Window, &mut App) -> Task<Result<()>>,
) -> Result<bool> {
    let mut is_again = false;
    loop {
        let task = cx.update(|window, cx| attempt(is_again, window, cx))?;
        let error = match task.await {
            Ok(()) => {
                cx.update(|_, cx| forget(item, project, cx))?;
                return Ok(true);
            }
            Err(error) => error,
        };
        if !error.is::<UnencodableCharacter>() {
            return Err(error);
        }
        let Some((buffer, character)) =
            cx.update(|_, cx| unwritable_buffers(item, project, cx).into_iter().next())?
        else {
            return Err(error);
        };
        if !may_ask {
            cx.update(|_, cx| tell(item, project, true, cx))?;
            return Err(error);
        }

        let answer = pane.update_in(cx, |pane, window, cx| {
            if let Some(index) = pane.index_for_item(item) {
                pane.activate_item(index, true, true, window, cx);
            }
            let (message, detail) = question(&buffer, character, shows_system_prompts(cx), cx);
            window.prompt(
                PromptLevel::Warning,
                &message,
                Some(&detail),
                &[SAVE_AS_UTF_8, SAVE_ANYWAY, "Cancel"],
                cx,
            )
        })?;
        match answer.await {
            Ok(0) => buffer.update(cx, |buffer, _| {
                buffer.set_encoding(UTF_8);
                buffer.set_has_bom(false);
            }),
            Ok(1) => buffer.update(cx, write_codes),
            _ => return Ok(false),
        }
        is_again = true;
    }
}

/// For a save that nobody asked for: the message appears once for each file.
pub(crate) fn report_unsaved(
    item: Box<dyn ItemHandle>,
    project: Entity<Project>,
    save: Task<Result<()>>,
    cx: &mut App,
) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        let result = save.await;
        cx.update(|cx| match &result {
            Ok(()) => forget(item.as_ref(), &project, cx),
            Err(error) if error.is::<UnencodableCharacter>() => {
                tell(item.as_ref(), &project, false, cx)
            }
            Err(_) => {}
        });
        result
    })
}

/// Puts into the text what the file would get, so that both stay the same.
fn write_codes(buffer: &mut Buffer, cx: &mut Context<Buffer>) {
    let edits = unencodable_characters(&buffer.text(), buffer.encoding())
        .map(|(start, character)| {
            (
                start..start + character.len_utf8(),
                character_code(character),
            )
        })
        .collect::<Vec<_>>();
    buffer.edit(edits, None, cx);
}

/// The buffers of a tab that a save would refuse.
fn unwritable_buffers(
    item: &dyn ItemHandle,
    project: &Entity<Project>,
    cx: &App,
) -> Vec<(Entity<Buffer>, UnencodableCharacter)> {
    // A tab over several files writes only the changed ones.
    let writes_unchanged = item.buffer_kind(cx) == ItemBufferKind::Singleton;
    item.project_paths(cx)
        .into_iter()
        .filter_map(|path| project.read(cx).get_open_buffer(&path, cx))
        .filter_map(|handle| {
            let buffer = handle.read(cx);
            if !writes_unchanged && !buffer.is_dirty() {
                return None;
            }
            let character = find_unencodable_character(&buffer.text(), buffer.encoding())?;
            Some((handle, character))
        })
        .collect()
}

fn file_name(buffer: &Entity<Buffer>, cx: &App) -> String {
    buffer.read(cx).file().map_or_else(
        || "untitled".to_string(),
        |file| file.file_name(cx).to_string(),
    )
}

fn question(
    buffer: &Entity<Buffer>,
    character: UnencodableCharacter,
    is_system_prompt: bool,
    cx: &App,
) -> (String, String) {
    let name = file_name(buffer, cx);
    let code = character_code(character.character);
    // Feather's own window reads Markdown, which would show the code as the character again.
    let (name, code) = if is_system_prompt {
        (format!("“{name}”"), code)
    } else {
        (
            MarkdownInlineCode(&name).to_string(),
            MarkdownInlineCode(&code).to_string(),
        )
    };
    (
        format!("{name} cannot be saved as {}.", character.encoding.name()),
        format!(
            "{character}.\n\n“{SAVE_AS_UTF_8}” keeps every character. “{SAVE_ANYWAY}” writes each \
             character that is missing as a code, such as {code}, in the text and in the file."
        ),
    )
}

/// Says why the files of a tab were not saved. `again` also when it was said before.
fn tell(item: &dyn ItemHandle, project: &Entity<Project>, again: bool, cx: &mut App) {
    for (buffer, character) in unwritable_buffers(item, project, cx) {
        let is_new = cx.default_global::<Told>().0.insert(buffer.entity_id());
        if !is_new && !again {
            continue;
        }
        let message = SharedString::from(format!(
            "“{}” is not saved: {character}. Save this file by itself to choose what happens.",
            file_name(&buffer, cx)
        ));
        let id = notification_id(buffer.entity_id());
        in_windows_of(project.clone(), cx, move |workspace, cx| {
            workspace.show_notification(id.clone(), cx, |cx| {
                cx.new(|cx| MessageNotification::new(message.clone(), cx))
            });
        });
    }
}

/// Takes the message away from the files of a tab that could be saved after all.
fn forget(item: &dyn ItemHandle, project: &Entity<Project>, cx: &mut App) {
    if cx.try_global::<Told>().is_none_or(|told| told.0.is_empty()) {
        return;
    }
    for path in item.project_paths(cx) {
        let Some(buffer) = project.read(cx).get_open_buffer(&path, cx) else {
            continue;
        };
        let buffer = buffer.entity_id();
        if cx.default_global::<Told>().0.remove(&buffer) {
            let id = notification_id(buffer);
            in_windows_of(project.clone(), cx, move |workspace, cx| {
                workspace.dismiss_notification(&id, cx);
            });
        }
    }
}

fn in_windows_of(
    project: Entity<Project>,
    cx: &mut App,
    change: impl Fn(&mut Workspace, &mut Context<Workspace>) + 'static,
) {
    // Deferred, so that the window of the caller can be reached as well.
    cx.defer(move |cx| {
        for window in crate::feather_side_windows::main_windows(cx) {
            window
                .update(cx, |multi_workspace, _, cx| {
                    for workspace in multi_workspace.workspaces() {
                        if workspace.read(cx).project() == &project {
                            workspace.update(cx, |workspace, cx| change(workspace, cx));
                        }
                    }
                })
                .log_err();
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fs::{FakeFs, Fs as _};
    use gpui::{
        Empty, EventEmitter, FocusHandle, Focusable, IntoElement, Render, TestAppContext,
        UpdateGlobal as _, VisualTestContext,
    };
    use language::Point;
    use settings::SettingsStore;
    use util::path;

    use super::*;
    use crate::{
        AutosaveSetting, MultiWorkspace, SaveIntent, item::Item, pane::CloseAllItems,
        tests::init_test,
    };

    // "Résumé déjà écrit à côté du café français." in Windows-1252.
    const LINE: &[u8] =
        b"R\xe9sum\xe9 d\xe9j\xe0 \xe9crit \xe0 c\xf4t\xe9 du caf\xe9 fran\xe7ais.\n";
    const TEXT: &str = "Résumé déjà écrit à côté du café français.\n";

    struct BufferItem {
        buffer: Entity<Buffer>,
        focus_handle: FocusHandle,
    }

    impl EventEmitter<()> for BufferItem {}

    impl Focusable for BufferItem {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for BufferItem {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Empty
        }
    }

    impl Item for BufferItem {
        type Event = ();

        fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
            "notes".into()
        }

        fn for_each_project_item(
            &self,
            cx: &App,
            f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
        ) {
            f(self.buffer.entity_id(), self.buffer.read(cx))
        }

        fn buffer_kind(&self, _: &App) -> ItemBufferKind {
            ItemBufferKind::Singleton
        }

        fn is_dirty(&self, cx: &App) -> bool {
            self.buffer.read(cx).is_dirty()
        }

        fn can_save(&self, _: &App) -> bool {
            true
        }

        fn save(
            &mut self,
            _: SaveOptions,
            project: Entity<Project>,
            _: &mut Window,
            cx: &mut Context<Self>,
        ) -> Task<Result<()>> {
            let buffer = self.buffer.clone();
            project.update(cx, |project, cx| project.save_buffer(buffer, cx))
        }
    }

    struct Test {
        fs: Arc<FakeFs>,
        workspace: Entity<Workspace>,
        project: Entity<Project>,
    }

    impl Test {
        async fn new(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
            init_test(cx);
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(path!("/root"), serde_json::json!({})).await;
            let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
            let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
                MultiWorkspace::test_new(project.clone(), window, cx)
            });
            let workspace = multi_workspace
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
            (
                Self {
                    fs,
                    workspace,
                    project,
                },
                cx,
            )
        }

        /// A tab over a new file of Windows-1252 text, with `typed` as its second line.
        async fn open(
            &self,
            name: &str,
            typed: &str,
            cx: &mut VisualTestContext,
        ) -> Entity<Buffer> {
            let path = std::path::Path::new(path!("/root")).join(name);
            self.fs.insert_file(&path, LINE.repeat(3)).await;
            cx.run_until_parked();
            let buffer = self
                .project
                .update(cx, |project, cx| project.open_local_buffer(&path, cx))
                .await
                .unwrap();
            buffer.update(cx, |buffer, cx| {
                assert_eq!(buffer.encoding().name(), "windows-1252");
                buffer.edit([(Point::new(1, 0)..Point::new(1, 0), typed)], None, cx);
            });
            self.workspace.update_in(cx, |workspace, window, cx| {
                let item = cx.new(|cx| BufferItem {
                    buffer: buffer.clone(),
                    focus_handle: cx.focus_handle(),
                });
                workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
            });
            cx.run_until_parked();
            buffer
        }

        async fn bytes(&self, name: &str) -> Vec<u8> {
            let path = std::path::Path::new(path!("/root")).join(name);
            self.fs.load_bytes(&path).await.unwrap()
        }

        fn save(&self, cx: &mut VisualTestContext) -> Task<Result<()>> {
            let save = self.workspace.update_in(cx, |workspace, window, cx| {
                workspace.save_active_item(SaveIntent::Save, window, cx)
            });
            cx.run_until_parked();
            save
        }

        async fn save_automatically(&self, cx: &mut VisualTestContext) {
            self.workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.save_automatically(window, cx)
                })
                .await;
            cx.run_until_parked();
        }

        fn has_message(&self, buffer: &Entity<Buffer>, cx: &mut VisualTestContext) -> bool {
            let id = notification_id(buffer.entity_id());
            self.workspace.read_with(cx, |workspace, _| {
                workspace.notification_ids().contains(&id)
            })
        }
    }

    fn typed_text(typed: &str) -> String {
        format!("{TEXT}{typed}{TEXT}{TEXT}")
    }

    fn buffer_text(buffer: &Entity<Buffer>, cx: &mut VisualTestContext) -> String {
        buffer.read_with(cx, |buffer, _| buffer.text())
    }

    #[gpui::test]
    async fn test_save_asks_and_can_save_as_utf_8(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        let buffer = test.open("notes.txt", "→ ", cx).await;

        let save = test.save(cx);
        let (message, detail) = cx.pending_prompt().expect("a question");
        assert!(message.contains("notes.txt"), "{message}");
        assert!(message.contains("windows-1252"), "{message}");
        assert!(detail.contains("“→” (U+2192) in line 2"), "{detail}");
        assert_eq!(test.bytes("notes.txt").await, LINE.repeat(3));

        cx.simulate_prompt_answer(SAVE_AS_UTF_8);
        save.await.unwrap();
        assert_eq!(test.bytes("notes.txt").await, typed_text("→ ").into_bytes());
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.encoding(), UTF_8);
            assert!(!buffer.is_dirty());
        });
    }

    #[gpui::test]
    async fn test_save_anyway_writes_codes_into_the_text_and_the_file(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        let buffer = test.open("notes.txt", "→ 漢 ", cx).await;

        let save = test.save(cx);
        cx.simulate_prompt_answer(SAVE_ANYWAY);
        save.await.unwrap();

        assert!(!cx.has_pending_prompt());
        assert_eq!(buffer_text(&buffer, cx), typed_text("&#8594; &#28450; "));
        let mut expected = LINE.to_vec();
        expected.extend_from_slice(b"&#8594; &#28450; ");
        expected.extend(LINE.repeat(2));
        assert_eq!(test.bytes("notes.txt").await, expected);
        assert!(!buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    }

    #[gpui::test]
    async fn test_a_cancelled_save_changes_nothing(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        let buffer = test.open("notes.txt", "→ ", cx).await;

        let save = test.save(cx);
        cx.simulate_prompt_answer("Cancel");
        save.await.unwrap();

        assert_eq!(test.bytes("notes.txt").await, LINE.repeat(3));
        assert_eq!(buffer_text(&buffer, cx), typed_text("→ "));
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.encoding().name(), "windows-1252");
            assert!(buffer.is_dirty());
        });
    }

    #[gpui::test]
    async fn test_automatic_saving_leaves_the_file_and_says_why_once(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |settings, cx| {
                settings.update_user_settings(cx, |settings| {
                    settings.workspace.autosave = Some(AutosaveSetting::OnWindowChange);
                })
            })
        });
        let buffer = test.open("notes.txt", "→ ", cx).await;
        test.save_automatically(cx).await;
        assert!(!cx.has_pending_prompt());
        assert_eq!(test.bytes("notes.txt").await, LINE.repeat(3));
        assert_eq!(buffer_text(&buffer, cx), typed_text("→ "));
        assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
        assert!(test.has_message(&buffer, cx));

        test.workspace.update(cx, |workspace, cx| {
            workspace.dismiss_notification(&notification_id(buffer.entity_id()), cx)
        });
        test.save_automatically(cx).await;
        assert!(!test.has_message(&buffer, cx));
        assert_eq!(test.bytes("notes.txt").await, LINE.repeat(3));
    }

    #[gpui::test]
    async fn test_saving_several_files_asks_nothing(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        let refused = test.open("refused.txt", "→ ", cx).await;
        let written = test.open("written.txt", "ok ", cx).await;

        test.workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.save_all_windows(SaveIntent::SaveAll, window, cx)
            })
            .await
            .unwrap();
        cx.run_until_parked();

        assert!(!cx.has_pending_prompt());
        assert_eq!(test.bytes("refused.txt").await, LINE.repeat(3));
        assert!(refused.read_with(cx, |buffer, _| buffer.is_dirty()));
        assert!(test.has_message(&refused, cx));
        assert!(!written.read_with(cx, |buffer, _| buffer.is_dirty()));
        assert!(!test.has_message(&written, cx));
    }

    #[gpui::test]
    async fn test_closing_all_keeps_the_file_that_cannot_be_written(cx: &mut TestAppContext) {
        let (test, cx) = Test::new(cx).await;
        let refused = test.open("refused.txt", "→ ", cx).await;
        test.open("written.txt", "ok ", cx).await;
        let pane = test
            .workspace
            .read_with(cx, |workspace, _| workspace.active_pane().clone());

        let close = pane.update_in(cx, |pane, window, cx| {
            pane.close_all_items(
                &CloseAllItems {
                    save_intent: None,
                    close_pinned: false,
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Save all");
        close.await.unwrap();

        assert!(!cx.has_pending_prompt());
        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 1);
        assert_eq!(test.bytes("refused.txt").await, LINE.repeat(3));
        assert!(refused.read_with(cx, |buffer, _| buffer.is_dirty()));
        assert!(test.has_message(&refused, cx));
    }
}
