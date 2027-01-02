//! No order of closing, answering, saving and typing loses a text.

use super::*;
use crate::{
    CloseActiveItem, CloseAllItems, CloseWindow, ItemId, RemovalIntent, SaveIntent,
    SerializableItem, WorkspaceId,
    feather_hidden_windows::HiddenWindowHooks,
    item::{Item, ItemBufferKind, ItemEvent, SaveOptions},
    prepare_windows_to_quit,
};
use anyhow::{Result, anyhow};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, EntityId, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, Render, SharedString, Task, UpdateGlobal as _,
    WeakEntity, Window,
};
use pretty_assertions::assert_eq;
use project::{ProjectEntryId, ProjectPath};
use settings::{AutosaveSetting, SettingsStore};

/// A file or an untitled text, which any number of tabs can show.
pub(super) struct Text {
    path: Option<ProjectPath>,
    entry_id: Option<ProjectEntryId>,
    content: String,
    /// The content when this was read or written last.
    saved: String,
    /// `None` for a text without a file and for a deleted file.
    on_disk: Option<String>,
    save_error: Option<&'static str>,
}

impl Text {
    fn is_deleted(&self) -> bool {
        self.entry_id.is_some() && self.on_disk.is_none()
    }

    fn save(&mut self) -> Result<()> {
        if let Some(error) = self.save_error {
            return Err(anyhow!(error));
        }
        self.saved = self.content.clone();
        self.on_disk = Some(self.content.clone());
        Ok(())
    }
}

impl project::ProjectItem for Text {
    fn try_open(
        _: &Entity<Project>,
        _: &ProjectPath,
        _: &mut App,
    ) -> Option<Task<Result<Entity<Self>>>> {
        None
    }

    fn entry_id(&self, _: &App) -> Option<ProjectEntryId> {
        self.entry_id
    }

    fn project_path(&self, _: &App) -> Option<ProjectPath> {
        self.path.clone()
    }

    fn is_dirty(&self) -> bool {
        self.content != self.saved
    }
}

/// The texts that were put away for the next start, by workspace.
#[derive(Default)]
struct Database(Vec<(WorkspaceId, String)>);

impl Global for Database {}

struct TextTab {
    text: Entity<Text>,
    focus_handle: FocusHandle,
}

impl EventEmitter<ItemEvent> for TextTab {}

impl Focusable for TextTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TextTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::div().track_focus(&self.focus_handle)
    }
}

impl Item for TextTab {
    type Event = ItemEvent;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "text".into()
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        f(self.text.entity_id(), self.text.read(cx));
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Singleton
    }

    fn can_split(&self) -> bool {
        true
    }

    fn clone_on_split(
        &self,
        _: Option<WorkspaceId>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>> {
        let text = self.text.clone();
        Task::ready(Some(cx.new(|cx| Self {
            text,
            focus_handle: cx.focus_handle(),
        })))
    }

    fn is_dirty(&self, cx: &App) -> bool {
        project::ProjectItem::is_dirty(self.text.read(cx))
    }

    fn has_conflict(&self, cx: &App) -> bool {
        let text = self.text.read(cx);
        self.is_dirty(cx) && text.entry_id.is_some() && text.on_disk.as_ref() != Some(&text.saved)
    }

    fn has_deleted_file(&self, cx: &App) -> bool {
        self.text.read(cx).is_deleted()
    }

    fn can_save(&self, cx: &App) -> bool {
        self.text.read(cx).entry_id.is_some()
    }

    fn can_save_as(&self, _: &App) -> bool {
        true
    }

    fn save(
        &mut self,
        _: SaveOptions,
        _: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        Task::ready(self.text.update(cx, |text, _| text.save()))
    }

    fn save_as(
        &mut self,
        _: Entity<Project>,
        path: ProjectPath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        Task::ready(self.text.update(cx, |text, _| {
            text.path = Some(path);
            text.entry_id = Some(ProjectEntryId::from_proto(1000));
            text.save()
        }))
    }

    fn reload(
        &mut self,
        _: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        Task::ready(self.text.update(cx, |text, _| {
            let content = text.on_disk.clone().ok_or_else(|| anyhow!("no file"))?;
            text.saved = content.clone();
            text.content = content;
            Ok(())
        }))
    }
}

impl SerializableItem for TextTab {
    fn serialized_item_kind() -> &'static str {
        "TextTab"
    }

    fn cleanup(_: WorkspaceId, _: Vec<ItemId>, _: &mut Window, _: &mut App) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn deserialize(
        _: Entity<Project>,
        _: WeakEntity<Workspace>,
        _: WorkspaceId,
        _: ItemId,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        Task::ready(Err(anyhow!("nothing is restored in these tests")))
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        _: ItemId,
        _: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let content = self.text.read(cx).content.clone();
        cx.default_global::<Database>()
            .0
            .push((workspace_id, content));
        Some(Task::ready(Ok(())))
    }

    fn should_serialize(&self, _: &ItemEvent) -> bool {
        false
    }
}

/// Which of the two windows.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Place {
    Main,
    Side,
}
use Place::{Main, Side};

impl Family {
    fn window(&self, place: Place) -> WindowHandle<MultiWorkspace> {
        match place {
            Main => self.main_window,
            Side => self.side_window,
        }
    }

    fn workspace(&self, place: Place) -> &Entity<Workspace> {
        match place {
            Main => &self.main,
            Side => &self.side,
        }
    }

    /// Gives the main window a place in the database, so that it can put its texts away.
    async fn restores_texts(&self, cx: &mut TestAppContext) -> WorkspaceId {
        let database = cx.update(|cx| {
            crate::register_serializable_item::<TextTab>(cx);
            crate::WorkspaceDb::global(cx)
        });
        let id = database.next_id().await.unwrap();
        self.main.update(cx, |main, _| main.set_database_id(id));
        id
    }

    /// Tabs over a file that has "old" on disk.
    pub(super) fn file(
        &self,
        name: &str,
        content: &str,
        places: &[Place],
        cx: &mut TestAppContext,
    ) -> Entity<Text> {
        let path = self.project.read_with(cx, |project, cx| {
            let worktree = project.visible_worktrees(cx).next().unwrap();
            ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: util::rel_path::rel_path(name).into(),
            }
        });
        let text = cx.update(|cx| {
            cx.new(|_| Text {
                path: Some(path),
                entry_id: Some(ProjectEntryId::from_proto(name.as_bytes()[0].into())),
                content: content.into(),
                saved: "old".into(),
                on_disk: Some("old".into()),
                save_error: None,
            })
        });
        self.show(&text, places, cx);
        text
    }

    pub(super) fn untitled(
        &self,
        content: &str,
        places: &[Place],
        cx: &mut TestAppContext,
    ) -> Entity<Text> {
        let text = cx.update(|cx| {
            cx.new(|_| Text {
                path: None,
                entry_id: None,
                content: content.into(),
                saved: String::new(),
                on_disk: None,
                save_error: None,
            })
        });
        self.show(&text, places, cx);
        text
    }

    fn show(&self, text: &Entity<Text>, places: &[Place], cx: &mut TestAppContext) {
        for place in places {
            show_in(self.window(*place), self.workspace(*place), text, cx);
        }
    }

    fn close(&self, place: Place, cx: &mut TestAppContext) {
        self.window(place)
            .update(cx, |window_root, window, cx| {
                window_root.close_window(&CloseWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    pub(super) fn is_open(&self, place: Place, cx: &TestAppContext) -> bool {
        is_open(self.window(place), cx)
    }

    /// The texts of the tabs of a window.
    pub(super) fn tabs(&self, place: Place, cx: &TestAppContext) -> Vec<String> {
        self.workspace(place).read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<TextTab>(cx)
                .map(|tab| tab.read(cx).text.read(cx).content.clone())
                .collect()
        })
    }
}

fn show_in(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    text: &Entity<Text>,
    cx: &mut TestAppContext,
) {
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            let tab = cx.new(|cx| TextTab {
                text: text.clone(),
                focus_handle: cx.focus_handle(),
            });
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(tab), None, true, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    draw_all(cx);
}

/// GPUI sends the events of an entity to the window that drew it last.
fn draw_all(cx: &mut TestAppContext) {
    for window in cx.windows() {
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }
    cx.run_until_parked();
}

pub(super) fn write(text: &Entity<Text>, content: &str, cx: &mut TestAppContext) {
    text.update(cx, |text, _| text.content = content.into());
}

/// The content, and what the file has.
pub(super) fn state(text: &Entity<Text>, cx: &TestAppContext) -> (String, Option<String>) {
    text.read_with(cx, |text, _| (text.content.clone(), text.on_disk.clone()))
}

fn has(content: &str, on_disk: &str) -> (String, Option<String>) {
    (content.into(), Some(on_disk.into()))
}

#[track_caller]
fn answer(button: &str, cx: &mut TestAppContext) {
    assert!(
        cx.has_pending_prompt(),
        "nobody asks, but \"{button}\" is the answer"
    );
    cx.simulate_prompt_answer(button);
    cx.run_until_parked();
}

#[track_caller]
fn question(cx: &TestAppContext) -> (String, String) {
    cx.pending_prompt().expect("there is a question")
}

fn put_away(cx: &mut TestAppContext) -> Vec<(WorkspaceId, String)> {
    cx.update(|cx| std::mem::take(&mut cx.default_global::<Database>().0))
}

#[gpui::test]
async fn closing_a_side_window_asks_about_its_text(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.restores_texts(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);

    family.close(Side, cx);
    assert!(question(cx).0.contains("a.txt"));
    answer("Cancel", cx);
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&text, cx), has("new", "old"));

    family.close(Side, cx);
    answer("Save", cx);
    assert!(!family.is_open(Side, cx));
    assert!(family.is_open(Main, cx));
    assert_eq!(state(&text, cx), has("new", "new"));
    // Nothing was put away without a word, and the main window did not get the tab.
    assert!(put_away(cx).is_empty());
    assert_eq!(family.tabs(Main, cx), Vec::<String>::new());
}

#[gpui::test]
async fn a_text_that_is_not_saved_on_purpose_is_gone(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);
    let untitled = family.untitled("note", &[Side], cx);

    family.close(Side, cx);
    let (message, files) = question(cx);
    assert!(message.contains("save all changes"));
    assert_eq!(files, "a.txt\nuntitled");
    answer("Discard all", cx);
    assert!(!cx.has_pending_prompt());
    assert!(!family.is_open(Side, cx));
    assert_eq!(state(&text, cx), has("old", "old"));
    assert_eq!(state(&untitled, cx), ("note".to_string(), None));
    assert_eq!(family.tabs(Main, cx), Vec::<String>::new());
}

#[gpui::test]
async fn a_text_in_both_windows_is_not_asked_about(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Main, Side], cx);
    let untitled = family.untitled("note", &[Main, Side], cx);

    family.close(Side, cx);
    assert!(!cx.has_pending_prompt());
    assert!(!family.is_open(Side, cx));
    assert_eq!(state(&text, cx), has("new", "old"));
    assert_eq!(state(&untitled, cx), ("note".to_string(), None));
    assert_eq!(family.tabs(Main, cx), ["new", "note"]);

    // The main window has the only tabs now.
    family.close(Main, cx);
    assert_eq!(question(cx).1, "a.txt\nuntitled");
    answer("Cancel", cx);
    assert!(family.is_open(Main, cx));
}

fn close_all_tabs(
    family: &Family,
    place: Place,
    save_intent: Option<SaveIntent>,
    cx: &mut TestAppContext,
) {
    AnyWindowHandle::from(family.window(place))
        .update(cx, |_, window, cx| {
            let pane = family.workspace(place).read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.close_all_items(
                    &CloseAllItems {
                        save_intent,
                        close_pinned: true,
                    },
                    window,
                    cx,
                )
            })
            .detach();
        })
        .unwrap();
    cx.run_until_parked();
}

/// The button in the title bar.
pub(super) fn close_window_by_user(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    window
        .update(cx, |root, window, cx| {
            root.close_window(&CloseWindow, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
}

pub(super) fn close_tab(family: &Family, place: Place, cx: &mut TestAppContext) {
    AnyWindowHandle::from(family.window(place))
        .update(cx, |_, window, cx| {
            let pane = family.workspace(place).read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.close_active_item(&CloseActiveItem::default(), window, cx)
            })
            .detach();
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
async fn discard_all_leaves_a_text_that_the_other_window_shows(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let shared = family.file("a.txt", "shared", &[Main, Side], cx);
    let own = family.file("b.txt", "own", &[Main], cx);
    let other = family.file("c.txt", "other", &[Main], cx);

    close_all_tabs(&family, Main, None, cx);
    assert_eq!(question(cx).1, "b.txt\nc.txt");
    answer("Discard all", cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(family.tabs(Main, cx), Vec::<String>::new());
    assert_eq!(state(&own, cx), has("old", "old"));
    assert_eq!(state(&other, cx), has("old", "old"));
    assert_eq!(state(&shared, cx), has("shared", "old"));
    assert_eq!(family.tabs(Side, cx), ["shared"]);

    // The same for the command that closes without saving.
    family.show(&shared, &[Main], cx);
    close_all_tabs(&family, Main, Some(SaveIntent::Skip), cx);
    assert_eq!(family.tabs(Main, cx), Vec::<String>::new());
    assert_eq!(state(&shared, cx), has("shared", "old"));

    // "Save all" is not about it either.
    family.show(&shared, &[Main], cx);
    write(&own, "own", cx);
    write(&other, "other", cx);
    family.show(&own, &[Main], cx);
    family.show(&other, &[Main], cx);
    close_all_tabs(&family, Main, None, cx);
    answer("Save all", cx);
    assert_eq!(state(&own, cx), has("own", "own"));
    assert_eq!(state(&shared, cx), has("shared", "old"));
}

#[gpui::test]
async fn an_answer_is_not_about_a_text_whose_other_window_closed_meanwhile(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    let shared = family.file("a.txt", "shared", &[Main, Side], cx);
    family.file("b.txt", "own", &[Main], cx);
    family.file("c.txt", "other", &[Main], cx);

    close_all_tabs(&family, Main, None, cx);
    assert_eq!(question(cx).1, "b.txt\nc.txt");
    // Its text is in the main window still, so this asks nothing.
    family.close(Side, cx);
    assert!(!family.is_open(Side, cx));
    answer("Discard all", cx);
    assert!(question(cx).0.contains("a.txt"));
    assert_eq!(state(&shared, cx), has("shared", "old"));
    answer("Cancel", cx);
    assert_eq!(state(&shared, cx), has("shared", "old"));
    assert_eq!(family.tabs(Main, cx), ["shared"]);
}

#[gpui::test]
async fn a_text_that_another_window_opened_meanwhile_is_not_discarded(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);

    family.close(Side, cx);
    family.show(&text, &[Main], cx);
    answer("Don't Save", cx);
    assert!(!family.is_open(Side, cx));
    assert_eq!(state(&text, cx), has("new", "old"));
}

#[gpui::test]
async fn closing_a_tab_does_not_discard_what_another_window_opened_meanwhile(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);
    close_all_tabs(&family, Side, None, cx);
    family.show(&text, &[Main], cx);
    answer("Don't Save", cx);
    assert_eq!(family.tabs(Side, cx), Vec::<String>::new());
    assert_eq!(state(&text, cx), has("new", "old"));
}

#[gpui::test]
async fn closing_the_main_window_asks_once_for_all_windows(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let shared = family.file("a.txt", "shared", &[Main, Side], cx);
    let of_side = family.file("b.txt", "of side", &[Side], cx);
    let of_main = family.file("c.txt", "of main", &[Main], cx);

    family.close(Main, cx);
    assert_eq!(question(cx).1, "a.txt\nb.txt\nc.txt");
    answer("Cancel", cx);
    assert!(!cx.has_pending_prompt());
    assert!(family.is_open(Main, cx));
    assert!(family.is_open(Side, cx));
    for (text, content) in [
        (&shared, "shared"),
        (&of_side, "of side"),
        (&of_main, "of main"),
    ] {
        assert_eq!(state(text, cx), has(content, "old"));
    }

    family.close(Main, cx);
    answer("Save all", cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    for (text, content) in [
        (&shared, "shared"),
        (&of_side, "of side"),
        (&of_main, "of main"),
    ] {
        assert_eq!(state(text, cx), has(content, content));
    }
}

#[gpui::test]
async fn a_text_in_one_side_window_is_asked_about_with_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);

    family.close(Main, cx);
    assert!(question(cx).0.contains("a.txt"));
    answer("Don't Save", cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&text, cx), has("old", "old"));
}

#[gpui::test]
async fn an_untitled_text_in_both_windows_is_asked_about_once(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.untitled("note", &[Main, Side], cx);
    family.close(Main, cx);
    answer("Don't Save", cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
}

#[gpui::test]
async fn a_cancel_after_other_answers_saves_and_discards_nothing(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let first = family.file("a.txt", "first", &[Side], cx);
    let changed = family.file("b.txt", "second", &[Main], cx);
    let deleted = family.file("c.txt", "third", &[Side], cx);
    changed.update(cx, |text, _| text.on_disk = Some("from outside".into()));
    deleted.update(cx, |text, _| text.on_disk = None);

    family.close(Main, cx);
    answer("Save all", cx);
    let (message, file) = question(cx);
    assert!(message.contains("changed on disk"));
    assert_eq!(file, "b.txt");
    answer("Discard Edits", cx);
    let (message, file) = question(cx);
    assert!(message.contains("deleted on disk"));
    assert_eq!(file, "c.txt");
    answer("Cancel", cx);

    assert!(!cx.has_pending_prompt());
    assert!(family.is_open(Main, cx));
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&first, cx), has("first", "old"));
    assert_eq!(state(&changed, cx), has("second", "from outside"));
    assert_eq!(state(&deleted, cx), ("third".to_string(), None));

    family.close(Main, cx);
    answer("Save all", cx);
    answer("Overwrite", cx);
    answer("Save", cx);
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&first, cx), has("first", "first"));
    assert_eq!(state(&changed, cx), has("second", "second"));
    assert_eq!(state(&deleted, cx), has("third", "third"));
}

#[gpui::test]
async fn a_file_that_cannot_be_saved_keeps_every_window_and_every_text(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let changed = family.file("a.txt", "mine", &[Main], cx);
    changed.update(cx, |text, _| text.on_disk = Some("from outside".into()));
    let locked = family.file("b.txt", "locked", &[Side], cx);
    locked.update(cx, |text, _| text.save_error = Some("the file is locked"));

    family.close(Main, cx);
    answer("Save all", cx);
    answer("Discard Edits", cx);
    let (message, detail) = question(cx);
    assert_eq!(message, "Unable to save file: the file is locked");
    assert!(detail.contains("b.txt"));
    answer("OK", cx);
    assert!(!cx.has_pending_prompt());
    assert!(family.is_open(Main, cx));
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&changed, cx), has("mine", "from outside"));
    assert_eq!(state(&locked, cx), has("locked", "old"));

    // Alone it is the same.
    family.close(Side, cx);
    answer("Save", cx);
    answer("OK", cx);
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&locked, cx), has("locked", "old"));
}

#[gpui::test]
async fn untitled_texts_get_their_names_before_anything_is_saved(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let file = family.file("a.txt", "new", &[Main], cx);
    let first = family.untitled("first", &[Side], cx);
    let second = family.untitled("second", &[Side], cx);

    family.close(Main, cx);
    answer("Save all", cx);
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(PathBuf::from(path!("/shop/first.txt"))));
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(family.is_open(Main, cx));
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&file, cx), has("new", "old"));
    assert_eq!(state(&first, cx), ("first".to_string(), None));
    assert_eq!(state(&second, cx), ("second".to_string(), None));

    family.close(Main, cx);
    answer("Save all", cx);
    cx.simulate_new_path_selection(|_| Some(PathBuf::from(path!("/shop/first.txt"))));
    cx.run_until_parked();
    // One file cannot have both texts.
    cx.simulate_new_path_selection(|_| Some(PathBuf::from(path!("/shop/first.txt"))));
    cx.run_until_parked();
    assert!(question(cx).0.contains("Choose another name"));
    answer("OK", cx);
    cx.simulate_new_path_selection(|_| Some(PathBuf::from(path!("/shop/second.txt"))));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&file, cx), has("new", "new"));
    assert_eq!(state(&first, cx), has("first", "first"));
    assert_eq!(state(&second, cx), has("second", "second"));
}

#[gpui::test]
async fn what_the_user_types_during_a_question_is_asked_about_too(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let of_main = family.file("a.txt", "new", &[Main], cx);
    let of_side = family.file("b.txt", "old", &[Side], cx);

    family.close(Main, cx);
    assert!(question(cx).0.contains("a.txt"));
    write(&of_side, "typed meanwhile", cx);
    answer("Save", cx);
    assert!(question(cx).0.contains("b.txt"));
    answer("Cancel", cx);
    assert!(family.is_open(Main, cx));
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&of_main, cx), has("new", "new"));
    assert_eq!(state(&of_side, cx), has("typed meanwhile", "old"));
}

#[gpui::test]
async fn one_window_asks_at_a_time(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);
    family.close(Side, cx);
    family.close(Main, cx);
    answer("Cancel", cx);
    assert!(!cx.has_pending_prompt());
    assert!(family.is_open(Main, cx));
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&text, cx), has("new", "old"));

    family.close(Main, cx);
    family.close(Side, cx);
    answer("Save", cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&text, cx), has("new", "new"));
}

#[gpui::test]
async fn texts_that_the_next_start_brings_back_are_not_asked_about(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let id = family.restores_texts(cx).await;
    let shared = family.file("a.txt", "shared", &[Main, Side], cx);
    let of_side = family.untitled("of side", &[Side], cx);

    // Closing the project window of a folder, and Exit.
    let prepared = cx.update(|cx| {
        let windows = [family.side_window, family.main_window];
        cx.spawn(async move |cx| prepare_windows_to_quit(&windows, cx).await)
    });
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(prepared.await);
    // The text of the side window has a tab in the main window, which the next start opens.
    assert_eq!(family.tabs(Main, cx), ["shared", "of side"]);
    let kept = put_away(cx);
    assert!(kept.contains(&(id, "shared".into())));
    assert!(kept.contains(&(id, "of side".into())));
    assert!(kept.iter().all(|(workspace, _)| *workspace == id));

    family.close(Main, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&shared, cx), has("shared", "old"));
    assert_eq!(state(&of_side, cx), ("of side".to_string(), None));
}

#[gpui::test]
async fn exit_and_restart_ask_once_for_all_windows(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Main, Side], cx);
    let prepare = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let windows = [family.side_window, family.main_window];
            cx.spawn(async move |cx| prepare_windows_to_quit(&windows, cx).await)
        })
    };
    let prepared = prepare(cx);
    cx.run_until_parked();
    answer("Cancel", cx);
    assert!(!cx.has_pending_prompt());
    assert!(!prepared.await);
    assert_eq!(cx.windows().len(), 2);

    let prepared = prepare(cx);
    cx.run_until_parked();
    answer("Save", cx);
    assert!(!cx.has_pending_prompt());
    assert!(prepared.await);
    assert_eq!(state(&text, cx), has("new", "new"));
}

#[gpui::test]
async fn a_side_window_that_windows_closes_leaves_its_text_to_the_main_window(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    let shared = family.file("a.txt", "shared", &[Main, Side], cx);
    let of_side = family.untitled("of side", &[Side], cx);
    family.file("b.txt", "old", &[Side], cx);
    let before = notifications(&family.main, cx);

    family
        .side_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(family.tabs(Main, cx), ["shared", "of side"]);
    assert_eq!(notifications(&family.main, cx), before + 1);
    assert_eq!(state(&shared, cx), has("shared", "old"));
    assert_eq!(state(&of_side, cx), ("of side".to_string(), None));
    // It is a tab like the others.
    family.close(Main, cx);
    assert_eq!(question(cx).1, "a.txt\nuntitled");
    answer("Cancel", cx);
}

#[gpui::test]
async fn a_side_window_asks_when_windows_closes_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Main, Side], cx);
    let (empty_side_window, _) = open_for_test(family.main_window, cx);
    family
        .main_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    // The other window that showed the text is gone.
    assert!(question(cx).0.contains("a.txt"));
    answer("Cancel", cx);
    assert!(family.is_open(Side, cx));
    assert!(!is_open(empty_side_window, cx));
    assert_eq!(state(&text, cx), has("new", "old"));

    // No project opens there, and the user can still save and close it.
    let opened = family
        .side_window
        .update(cx, |side_window, window, cx| {
            side_window.open_project(
                vec![PathBuf::from(path!("/shop"))],
                OpenMode::Activate,
                window,
                cx,
            )
        })
        .unwrap();
    assert!(opened.await.is_err());
    family.close(Side, cx);
    answer("Save", cx);
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&text, cx), has("new", "new"));
}

#[gpui::test]
async fn close_project_takes_its_side_windows_along(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family
        .app_state
        .fs
        .as_fake()
        .insert_tree(path!("/bank"), json!({ "d.txt": "d" }))
        .await;
    let bank_project =
        Project::test(family.app_state.fs.clone(), [path!("/bank").as_ref()], cx).await;
    let bank = family
        .main_window
        .update(cx, |main_window, window, cx| {
            main_window.open_sidebar(cx);
            main_window.test_add_workspace(bank_project, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    let (bank_side_window, bank_side) = open_for_test(family.main_window, cx);
    assert_eq!(
        bank_side.read_with(cx, |side, _| side.main_workspace()),
        Some(bank.clone())
    );
    let of_shop = family.file("a.txt", "of shop", &[Side], cx);
    let of_bank = family.file("d.txt", "of bank", &[], cx);
    show_in(bank_side_window, &bank_side, &of_bank, cx);

    let close_shop = |cx: &mut TestAppContext| {
        family
            .main_window
            .update(cx, |main_window, window, cx| {
                main_window.remove(
                    [family.main.clone()],
                    RemovalIntent::CloseProject,
                    window,
                    cx,
                )
            })
            .unwrap()
    };
    let removed = close_shop(cx);
    cx.run_until_parked();
    assert!(question(cx).0.contains("a.txt"));
    answer("Cancel", cx);
    assert!(!removed.await.unwrap());
    assert!(family.is_open(Side, cx));
    assert_eq!(state(&of_shop, cx), has("of shop", "old"));

    // Asked in the side window itself, which passes it on.
    let removed = family
        .side_window
        .update(cx, |side_window, window, cx| {
            side_window.remove(
                [family.side.clone()],
                RemovalIntent::CloseProject,
                window,
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    answer("Save", cx);
    assert!(removed.await.unwrap());
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(!family.is_open(Side, cx));
    assert!(family.is_open(Main, cx));
    assert_eq!(state(&of_shop, cx), has("of shop", "of shop"));
    assert!(is_open(bank_side_window, cx));
    assert_eq!(state(&of_bank, cx), has("of bank", "old"));
    family
        .main_window
        .read_with(cx, |main_window, _| {
            assert_eq!(main_window.workspaces().collect::<Vec<_>>(), [&bank]);
        })
        .unwrap();
}

#[gpui::test]
async fn a_window_that_hides_keeps_the_texts_of_its_side_windows(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.restores_texts(cx).await;
    cx.update(|cx| {
        feather_hidden_windows::init(
            HiddenWindowHooks {
                may_close: |_, _| Task::ready(true),
                keep_alive: |window, cx| {
                    feather_hidden_windows::mark_hidden(window, cx);
                    Task::ready(true)
                },
                show: |_, _| {},
                may_restart: |_| Task::ready(true),
                before_restart: |_| Task::ready(()),
                may_leave: |_, _| Task::ready(Some(Vec::new())),
                before_leaving: |_, _, _| Task::ready(()),
            },
            cx,
        );
    });
    let of_main = family.file("a.txt", "of main", &[Main], cx);
    let of_side = family.untitled("of side", &[Side], cx);

    family.close(Main, cx);
    assert!(!cx.has_pending_prompt());
    assert!(
        cx.update(|cx| { feather_hidden_windows::is_hidden(family.main_window.window_id(), cx) })
    );
    // The side window hides too, and keeps its tab.
    assert!(family.is_open(Side, cx));
    assert!(cx.update(|cx| {
        feather_hidden_windows::is_hidden(family.side_window.window_id(), cx)
            && feather_hidden_windows::visible_windows(cx).is_empty()
    }));
    assert_eq!(family.tabs(Side, cx), ["of side"]);
    assert_eq!(state(&of_main, cx), has("of main", "old"));
    assert_eq!(state(&of_side, cx), ("of side".to_string(), None));

    // Windows closes a side window of a window that is hidden.
    family
        .side_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let mut tabs = family.tabs(Main, cx);
    tabs.sort();
    assert_eq!(tabs, ["of main", "of side"]);

    // Whichever window is asked for, all of them come back.
    let (side_window, _) = open_for_test(family.main_window, cx);
    cx.update(|cx| feather_hidden_windows::show(side_window, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| feather_hidden_windows::visible_windows(cx).len()),
        2
    );
}

#[gpui::test]
async fn automatic_saving_covers_side_windows(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let of_main = family.file("a.txt", "old", &[Main], cx);
    let of_side = family.file("b.txt", "old", &[Side], cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |settings| {
                settings.workspace.autosave = Some(AutosaveSetting::OnWindowChange);
            });
        });
    });

    // Before a run or a Git operation reads the files, from either window.
    for place in [Main, Side] {
        write(&of_main, "of main", cx);
        write(&of_side, "of side", cx);
        AnyWindowHandle::from(family.window(place))
            .update(cx, |_, window, cx| {
                family
                    .workspace(place)
                    .update(cx, |workspace, cx| workspace.save_automatically(window, cx))
            })
            .unwrap()
            .await;
        assert_eq!(state(&of_main, cx), has("of main", "of main"));
        assert_eq!(state(&of_side, cx), has("of side", "of side"));
        write(&of_main, "old", cx);
        write(&of_side, "old", cx);
    }

    write(&of_side, "at the end", cx);
    family.close(Main, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(state(&of_side, cx), has("at the end", "at the end"));
}
