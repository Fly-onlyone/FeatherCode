//! Mnemonics of bookmarks, and bookmarks of files and folders. The lines and their descriptions
//! stay in the project's bookmark store; what is added here is saved apart from it, so that an
//! earlier version still reads its bookmarks.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Div, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, Global, KeyDownEvent, PromptLevel, Render, Subscription, WeakEntity, Window, rems,
};
use language::{Buffer, BufferEvent};
use menu::Cancel;
use project::{
    Project,
    bookmark_store::{BookmarkStore, BookmarkStoreEvent},
    buffer_store::BufferStoreEvent,
};
use project_panel::ProjectPanel;
use serde::{Deserialize, Serialize};
use text::{Anchor, Point};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{ModalView, Workspace, notifications::NotifyTaskExt as _};

const KEY_PREFIX: &str = "feather_bookmarks:";

#[derive(Serialize, Deserialize)]
struct SavedMark {
    path: PathBuf,
    /// `None` for a bookmark of a file or a folder.
    row: Option<u32>,
    mnemonic: Option<char>,
}

#[derive(Clone)]
pub(crate) struct Mark {
    pub path: PathBuf,
    row: Option<u32>,
    /// Follows the line while its file is edited.
    anchor: Option<(Entity<Buffer>, Anchor)>,
    pub mnemonic: Option<char>,
}

impl Mark {
    /// `None` for a bookmark of a file or a folder.
    pub fn row(&self, cx: &App) -> Option<u32> {
        match &self.anchor {
            Some((buffer, anchor)) => {
                let snapshot = buffer.read(cx).snapshot();
                Some(snapshot.summary_for_anchor::<Point>(anchor).row)
            }
            None => self.row,
        }
    }
}

/// What a bookmark is set on.
#[derive(Clone)]
pub(crate) enum MarkTarget {
    Line {
        buffer: Entity<Buffer>,
        path: PathBuf,
        row: u32,
    },
    /// A file or a folder.
    Path(PathBuf),
}

impl MarkTarget {
    fn is(&self, mark: &Mark, cx: &App) -> bool {
        match self {
            MarkTarget::Line { path, row, .. } => &mark.path == path && mark.row(cx) == Some(*row),
            MarkTarget::Path(path) => &mark.path == path && mark.row(cx).is_none(),
        }
    }

    fn describe(path: &Path, row: Option<u32>) -> String {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match row {
            Some(row) => format!("{name}:{}", row + 1),
            None => name,
        }
    }
}

pub(crate) struct MarksChanged;

pub(crate) struct Marks {
    project: WeakEntity<Project>,
    key: Option<String>,
    marks: Vec<Mark>,
    buffer_subscriptions: HashMap<EntityId, Subscription>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<MarksChanged> for Marks {}

#[derive(Default)]
struct AllMarks(HashMap<EntityId, Entity<Marks>>);

impl Global for AllMarks {}

impl Marks {
    /// The marks of a project, read when they are first asked for.
    pub fn of(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let id = project.entity_id();
        let existing = cx.default_global::<AllMarks>().0.get(&id).cloned();
        let marks = match existing {
            Some(marks) => marks,
            None => {
                let marks = cx.new(|cx| Self::new(project, cx));
                cx.default_global::<AllMarks>().0.insert(id, marks.clone());
                cx.observe_release(project, move |_, cx| {
                    cx.default_global::<AllMarks>().0.remove(&id);
                })
                .detach();
                marks
            }
        };
        marks.update(cx, |marks, cx| marks.load(cx));
        marks
    }

    fn new(project: &Entity<Project>, cx: &mut Context<Self>) -> Self {
        let store = project.read(cx).bookmark_store();
        let store_subscription = cx.subscribe(&store, |this, _, event, cx| {
            if *event == BookmarkStoreEvent::BookmarksChanged {
                this.prune(cx);
            }
        });
        let buffer_store = project.read(cx).buffer_store().clone();
        let buffer_subscription = cx.subscribe(&buffer_store, |this, _, event, cx| {
            if let BufferStoreEvent::BufferAdded(buffer) = event {
                this.attach(buffer, cx);
            }
        });
        Self {
            // A closed project must not be kept alive by its marks.
            project: project.downgrade(),
            key: None,
            marks: Vec::new(),
            buffer_subscriptions: HashMap::new(),
            _subscriptions: [store_subscription, buffer_subscription],
        }
    }

    /// Ties the saved rows of an opened file to their lines, so that they follow its edits.
    fn attach(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let Some(path) = BookmarkStore::abs_path_from_buffer(buffer, cx) else {
            return;
        };
        let snapshot = buffer.read(cx).text_snapshot();
        let mut attached = false;
        for mark in &mut self.marks {
            if mark.anchor.is_none()
                && mark.path.as_path() == &*path
                && let Some(row) = mark.row
                && row <= snapshot.max_point().row
            {
                let anchor = snapshot.anchor_before(Point::new(row, 0));
                mark.anchor = Some((buffer.clone(), anchor));
                attached = true;
            }
        }
        if attached {
            self.watch(buffer, cx);
        }
    }

    /// The marks are saved under the first folder of the project, which may come later than the
    /// project itself.
    fn load(&mut self, cx: &mut Context<Self>) {
        if self.key.is_some() {
            return;
        }
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let Some(root) = project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path())
        else {
            return;
        };
        let key = format!("{KEY_PREFIX}{}", root.display());
        let saved = KeyValueStore::global(cx)
            .read_kvp(&key)
            .log_err()
            .flatten()
            .and_then(|text| serde_json::from_str::<Vec<SavedMark>>(&text).log_err())
            .unwrap_or_default();
        self.marks.extend(saved.into_iter().map(|saved| Mark {
            path: saved.path,
            row: saved.row,
            anchor: None,
            mnemonic: saved.mnemonic,
        }));
        self.key = Some(key);
        let open = project.read(cx).opened_buffers(cx);
        for buffer in open {
            self.attach(&buffer, cx);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key.clone() else {
            return;
        };
        let saved = self
            .marks
            .iter()
            .map(|mark| SavedMark {
                path: mark.path.clone(),
                row: mark.row(cx),
                mnemonic: mark.mnemonic,
            })
            .collect::<Vec<_>>();
        let Some(text) = serde_json::to_string(&saved).log_err() else {
            return;
        };
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move { store.write_kvp(key, text).await });
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        cx.emit(MarksChanged);
        cx.notify();
    }

    /// Forgets the mnemonics of lines whose bookmark was removed elsewhere, such as with F11.
    fn prune(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store(cx) else {
            return;
        };
        let before = self.marks.len();
        self.marks.retain(|mark| match &mark.anchor {
            Some((buffer, anchor)) => store.update(cx, |store, cx| {
                store.find_bookmark(buffer, *anchor, cx).is_some()
            }),
            // Without its file open nothing is known about the line, so it is kept.
            None => true,
        });
        if self.marks.len() != before {
            self.changed(cx);
        }
    }

    fn store(&self, cx: &App) -> Option<Entity<BookmarkStore>> {
        Some(self.project.upgrade()?.read(cx).bookmark_store())
    }

    pub fn by_mnemonic(&self, mnemonic: char) -> Option<&Mark> {
        self.marks
            .iter()
            .find(|mark| mark.mnemonic == Some(mnemonic))
    }

    /// The bookmarks of files and folders.
    pub fn paths(&self, cx: &App) -> Vec<Mark> {
        self.marks
            .iter()
            .filter(|mark| mark.row(cx).is_none())
            .cloned()
            .collect()
    }

    pub fn mnemonic_at(&self, path: &Path, row: Option<u32>, cx: &App) -> Option<char> {
        self.marks
            .iter()
            .find(|mark| mark.path == path && mark.row(cx) == row)
            .and_then(|mark| mark.mnemonic)
    }

    /// Another bookmark that has the mnemonic already, as words to ask with.
    fn taken_by(&self, mnemonic: char, target: &MarkTarget, cx: &App) -> Option<String> {
        self.by_mnemonic(mnemonic)
            .filter(|mark| !target.is(mark, cx))
            .map(|mark| MarkTarget::describe(&mark.path, mark.row(cx)))
    }

    /// Gives the target the mnemonic, and takes it from whatever had it.
    pub fn set(&mut self, target: &MarkTarget, mnemonic: Option<char>, cx: &mut Context<Self>) {
        let Some(store) = self.store(cx) else {
            return;
        };
        if let Some(mnemonic) = mnemonic {
            for mark in &mut self.marks {
                if mark.mnemonic == Some(mnemonic) {
                    mark.mnemonic = None;
                }
            }
        }
        let anchor = match target {
            MarkTarget::Line { buffer, row, .. } => {
                let anchor = buffer
                    .read(cx)
                    .text_snapshot()
                    .anchor_before(Point::new(*row, 0));
                store.update(cx, |store, cx| {
                    if store.find_bookmark(buffer, anchor, cx).is_none() {
                        store.toggle_bookmark(buffer.clone(), anchor, String::new(), cx);
                    }
                });
                self.watch(buffer, cx);
                Some((buffer.clone(), anchor))
            }
            MarkTarget::Path(_) => None,
        };
        self.marks.retain(|mark| !target.is(mark, cx));
        // A line without a mnemonic is a bookmark of the store alone.
        self.marks
            .retain(|mark| mark.mnemonic.is_some() || mark.row(cx).is_none());
        match target {
            MarkTarget::Line { path, row, .. } if mnemonic.is_some() => self.marks.push(Mark {
                path: path.clone(),
                row: Some(*row),
                anchor,
                mnemonic,
            }),
            MarkTarget::Line { .. } => {}
            MarkTarget::Path(path) => self.marks.push(Mark {
                path: path.clone(),
                row: None,
                anchor: None,
                mnemonic,
            }),
        }
        self.changed(cx);
    }

    /// Removes the bookmark of the target, with its line bookmark.
    pub fn remove(&mut self, target: &MarkTarget, cx: &mut Context<Self>) {
        self.marks.retain(|mark| !target.is(mark, cx));
        if let MarkTarget::Line { buffer, row, .. } = target
            && let Some(store) = self.store(cx)
        {
            let anchor = buffer
                .read(cx)
                .text_snapshot()
                .anchor_before(Point::new(*row, 0));
            store.update(cx, |store, cx| {
                if store.find_bookmark(buffer, anchor, cx).is_some() {
                    store.toggle_bookmark(buffer.clone(), anchor, String::new(), cx);
                }
            });
        }
        self.changed(cx);
    }

    /// Saved rows are those of the file on disk.
    fn watch(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        self.buffer_subscriptions
            .entry(buffer.entity_id())
            .or_insert_with(|| {
                cx.subscribe(buffer, |this, _, event, cx| {
                    if matches!(event, BufferEvent::Saved) {
                        this.changed(cx);
                    }
                })
            });
    }
}

/// The selected file or folder of the Project window when that has the focus, else the line of the
/// cursor.
fn target_at_focus(workspace: &Workspace, window: &Window, cx: &App) -> Option<MarkTarget> {
    let project = workspace.project().read(cx);
    if let Some(panel) = workspace.panel::<ProjectPanel>(cx)
        && panel.focus_handle(cx).contains_focused(window, cx)
    {
        let path = panel.read(cx).selected_entry_project_path(cx)?;
        return project.absolute_path(&path, cx).map(MarkTarget::Path);
    }
    let editor = workspace.active_item_as::<Editor>(cx)?;
    let editor = editor.read(cx);
    let cursor = editor.selections.newest_anchor().head();
    let (buffer, anchor) = editor
        .buffer()
        .read(cx)
        .text_anchor_for_position(cursor, cx)?;
    let path = BookmarkStore::abs_path_from_buffer(&buffer, cx)?;
    let row = buffer
        .read(cx)
        .snapshot()
        .summary_for_anchor::<Point>(&anchor)
        .row;
    Some(MarkTarget::Line {
        buffer,
        path: path.to_path_buf(),
        row,
    })
}

/// Sets the mnemonic after asking, when another bookmark would lose it.
fn set_asking(
    marks: Entity<Marks>,
    target: MarkTarget,
    mnemonic: char,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(other) = marks.read(cx).taken_by(mnemonic, &target, cx) else {
        marks.update(cx, |marks, cx| marks.set(&target, Some(mnemonic), cx));
        return;
    };
    let answer = window.prompt(
        PromptLevel::Warning,
        &format!("Mnemonic {mnemonic} is used by {other}. Move it here?"),
        None,
        &["Overwrite", "Cancel"],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            marks.update(cx, |marks, cx| marks.set(&target, Some(mnemonic), cx));
        }
    })
    .detach();
}

/// Ctrl+Shift and a digit: sets that mnemonic, or removes the bookmark that has it here.
pub(crate) fn toggle_mnemonic(
    workspace: &mut Workspace,
    mnemonic: char,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(target) = target_at_focus(workspace, window, cx) else {
        return;
    };
    let marks = Marks::of(workspace.project(), cx);
    let has_it = marks
        .read(cx)
        .by_mnemonic(mnemonic)
        .is_some_and(|mark| target.is(mark, cx));
    if has_it {
        marks.update(cx, |marks, cx| marks.remove(&target, cx));
    } else {
        set_asking(marks, target, mnemonic, window, cx);
    }
}

/// Ctrl and a digit. Without such a bookmark the chord keeps what it meant before.
pub(crate) fn go_to_mnemonic(
    workspace: &mut Workspace,
    mnemonic: char,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let marks = Marks::of(workspace.project(), cx);
    let Some(mark) = marks.read(cx).by_mnemonic(mnemonic).cloned() else {
        cx.propagate();
        return;
    };
    let row = mark.row(cx);
    go_to(workspace, mark.path, row, window, cx);
}

/// Opens a file at a line, or a file, or shows a folder in the Project window.
pub(crate) fn go_to(
    workspace: &mut Workspace,
    path: PathBuf,
    row: Option<u32>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let folder = project
        .read(cx)
        .project_path_for_absolute_path(&path, cx)
        .and_then(|project_path| {
            let entry = project.read(cx).entry_for_path(&project_path, cx)?;
            entry.is_dir().then_some(entry.id)
        });
    if let Some(entry_id) = folder {
        project.update(cx, |_, cx| {
            cx.emit(project::Event::RevealInProjectPanel(entry_id))
        });
        workspace.focus_panel::<ProjectPanel>(window, cx);
        return;
    }
    let open = workspace.open_abs_path(path, Default::default(), window, cx);
    let weak_workspace: WeakEntity<Workspace> = workspace.weak_handle();
    cx.spawn_in(window, async move |_, cx| {
        let item = open.await?;
        if let Some(row) = row {
            cx.update(|window, cx| {
                if let Some(editor) = item.act_as::<Editor>(cx) {
                    editor.update(cx, |editor, cx| {
                        editor.go_to_singleton_buffer_point(Point::new(row, 0), window, cx)
                    });
                }
            })?;
        }
        anyhow::Ok(())
    })
    .detach_and_notify_err(weak_workspace, window, cx);
}

/// Ctrl+F11: the digits and letters to choose a mnemonic from.
pub(crate) struct MnemonicPopup {
    marks: Entity<Marks>,
    target: MarkTarget,
    focus_handle: FocusHandle,
}

impl ModalView for MnemonicPopup {}

impl EventEmitter<DismissEvent> for MnemonicPopup {}

impl Focusable for MnemonicPopup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The popup closes when something else takes the focus, such as a tool window that a shortcut
/// opens. It would lie over it and take no keys.
fn closing_focus_handle(window: &mut Window, cx: &mut Context<MnemonicPopup>) -> FocusHandle {
    let focus_handle = cx.focus_handle();
    cx.on_focus_out(&focus_handle, window, |_, _, _, cx| cx.emit(DismissEvent))
        .detach();
    focus_handle
}

pub(crate) fn choose_mnemonic(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(target) = target_at_focus(workspace, window, cx) else {
        return;
    };
    let marks = Marks::of(workspace.project(), cx);
    workspace.toggle_modal(window, cx, move |window, cx| MnemonicPopup {
        marks,
        target,
        focus_handle: closing_focus_handle(window, cx),
    });
}

impl MnemonicPopup {
    fn choose(&mut self, mnemonic: Option<char>, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        let marks = self.marks.clone();
        let target = self.target.clone();
        // Deferred, so that the popup has closed before a question opens.
        window.defer(cx, move |window, cx| match mnemonic {
            Some(mnemonic) => set_asking(marks, target, mnemonic, window, cx),
            None => marks.update(cx, |marks, cx| marks.set(&target, None, cx)),
        });
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        let mut characters = keystroke.key.chars();
        let (Some(key), None) = (characters.next(), characters.next()) else {
            return;
        };
        if key.is_ascii_alphanumeric() {
            cx.stop_propagation();
            self.choose(Some(key.to_ascii_uppercase()), window, cx);
        }
    }

    fn keys(&self, keys: impl Iterator<Item = char>, cx: &mut Context<Self>) -> Div {
        let marks = self.marks.read(cx);
        let used = keys
            .map(|key| (key, marks.by_mnemonic(key).is_some()))
            .collect::<Vec<_>>();
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(used.into_iter().map(|(key, used)| {
                Button::new(("mnemonic", key as usize), key.to_string())
                    .toggle_state(used)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose(Some(key), window, cx)),
                    )
            }))
    }
}

impl Render for MnemonicPopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let digits = self.keys('0'..='9', cx);
        let letters = self.keys('A'..='Z', cx);
        v_flex()
            .key_context("FeatherMnemonic menu")
            .track_focus(&self.focus_handle)
            .w(rems(22.))
            .p_3()
            .gap_2()
            .elevation_3(cx)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .child(Label::new("Bookmark Mnemonic"))
            .child(digits)
            .child(letters)
            .child(
                Button::new("no-mnemonic", "Without Mnemonic")
                    .on_click(cx.listener(|this, _, window, cx| this.choose(None, window, cx))),
            )
    }
}
