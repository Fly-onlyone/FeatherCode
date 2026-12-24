//! The bookmarks of a project in their lists. The lines and their descriptions stay in the
//! project's bookmark store; the lists with their order, the mnemonics and the bookmarks of files
//! and folders are saved apart from it, so that an earlier version still reads its bookmarks.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use db::kvp::KeyValueStore;
use editor::{Editor, actions::SelectAll};
use gpui::{
    App, AppContext as _, Context, DismissEvent, Div, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, Global, KeyDownEvent, PromptLevel, Render, Subscription, WeakEntity, Window, rems,
};
use language::{Buffer, BufferEvent};
use menu::{Cancel, Confirm};
use project::{
    Project,
    bookmark_store::{BookmarkStore, BookmarkStoreEvent},
    buffer_store::BufferStoreEvent,
};
use project_panel::ProjectPanel;
use serde::{Deserialize, Serialize};
use text::{Anchor, Point};
use ui::{Checkbox, ToggleState, prelude::*};
use util::{ResultExt as _, paths::natural_sort};
use workspace::{ModalView, Workspace, notifications::NotifyTaskExt as _};

/// The mnemonics and the bookmarks of files, in the form that earlier versions read.
const MARKS_PREFIX: &str = "feather_bookmarks:";
const LISTS_PREFIX: &str = "feather_bookmark_lists:";
/// The name of the list that is made while the folder of the project is not known.
const UNNAMED_LIST: &str = "Bookmarks";

#[derive(Serialize, Deserialize)]
struct SavedMark {
    path: PathBuf,
    /// `None` for a bookmark of a file or a folder.
    row: Option<u32>,
    mnemonic: Option<char>,
}

#[derive(Serialize, Deserialize)]
struct SavedList {
    name: String,
    is_default: bool,
    marks: Vec<SavedMark>,
}

#[derive(Clone)]
pub(crate) struct Mark {
    pub path: PathBuf,
    row: Option<u32>,
    /// Follows the line while its file is edited. It is the anchor of the store's bookmark.
    anchor: Option<(Entity<Buffer>, Anchor)>,
    pub mnemonic: Option<char>,
    /// Saved by another window of the folder, and not seen in the store of this one, which
    /// therefore cannot tell that it is gone.
    is_elsewhere: bool,
}

impl Mark {
    fn new(path: PathBuf, row: Option<u32>, mnemonic: Option<char>) -> Self {
        Self {
            path,
            row,
            anchor: None,
            mnemonic,
            is_elsewhere: false,
        }
    }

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

    fn saved(&self, cx: &App) -> SavedMark {
        SavedMark {
            path: self.path.clone(),
            row: self.row(cx),
            mnemonic: self.mnemonic,
        }
    }
}

pub(crate) struct BookmarkList {
    pub name: String,
    /// New bookmarks go to the default list.
    pub is_default: bool,
    pub marks: Vec<Mark>,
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
    /// The first folder of the project, under which all of this is saved.
    root: Option<String>,
    root_name: String,
    lists: Vec<BookmarkList>,
    /// The bookmarks of a version without lists were shown by file and line, and stay so.
    orders_by_place: bool,
    buffer_subscriptions: HashMap<EntityId, Subscription>,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<MarksChanged> for Marks {}

#[derive(Default)]
struct AllMarks(HashMap<EntityId, Entity<Marks>>);

impl Global for AllMarks {}

/// The letter that the gutter shows for a line.
pub(crate) fn gutter_mnemonic(
    project: &Entity<Project>,
    path: &Path,
    row: u32,
    cx: &App,
) -> Option<char> {
    cx.try_global::<AllMarks>()?
        .0
        .get(&project.entity_id())?
        .read(cx)
        .mnemonic_at(path, Some(row), cx)
}

/// The anchor of the store's bookmark at a row of an open file.
fn store_anchor(
    store: &Entity<BookmarkStore>,
    buffer: &Entity<Buffer>,
    row: u32,
    cx: &mut App,
) -> Option<Anchor> {
    let snapshot = buffer.read(cx).text_snapshot();
    if row > snapshot.max_point().row {
        return None;
    }
    let anchor = snapshot.anchor_before(Point::new(row, 0));
    store.update(cx, |store, cx| {
        store
            .find_bookmark(buffer, anchor, cx)
            .map(|bookmark| bookmark.anchor)
    })
}

/// The order of "Sort Bookmarks by Type & Name": folders, then files by name, a file before its
/// lines.
fn compare_places(
    first: &Mark,
    second: &Mark,
    is_directory: &dyn Fn(&Path) -> bool,
    cx: &App,
) -> Ordering {
    if first.path == second.path {
        return first.row(cx).cmp(&second.row(cx));
    }
    let name = |mark: &Mark| {
        mark.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    is_directory(&second.path)
        .cmp(&is_directory(&first.path))
        .then_with(|| natural_sort(&name(first), &name(second)))
        .then_with(|| first.path.cmp(&second.path))
}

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
        let store_subscription = cx.subscribe(&store, |this, _, event, cx| match event {
            BookmarkStoreEvent::BookmarksChanged => {
                this.load(cx);
                this.sync(cx);
            }
            BookmarkStoreEvent::BookmarksCleared => {
                this.load(cx);
                this.forget_all(cx);
            }
            BookmarkStoreEvent::LabelChanged => {}
        });
        let buffer_store = project.read(cx).buffer_store().clone();
        let buffer_subscription = cx.subscribe(&buffer_store, |this, _, event, cx| {
            if let BufferStoreEvent::BufferAdded(buffer) = event {
                this.attach(buffer, cx);
            }
        });
        // The first folder may be added after the marks were asked for.
        let project_subscription = cx.subscribe(project, |this, _, event, cx| {
            if let project::Event::WorktreeAdded(_) = event {
                this.load(cx);
            }
        });
        Self {
            // A closed project must not be kept alive by its marks.
            project: project.downgrade(),
            root: None,
            root_name: UNNAMED_LIST.to_string(),
            lists: Vec::new(),
            orders_by_place: false,
            buffer_subscriptions: HashMap::new(),
            _subscriptions: [
                store_subscription,
                buffer_subscription,
                project_subscription,
            ],
        }
    }

    pub fn lists(&self) -> &[BookmarkList] {
        &self.lists
    }

    /// Ties the saved rows of an opened file to their lines, so that they follow its edits.
    fn attach(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let Some(store) = self.store(cx) else {
            return;
        };
        let Some(path) = BookmarkStore::abs_path_from_buffer(buffer, cx) else {
            return;
        };
        // The store forgets the rows that a buffer does not have, and the empty buffer of a file
        // that is gone has none.
        if !buffer
            .read(cx)
            .file()
            .is_some_and(|file| file.disk_state().exists())
        {
            return;
        }
        let mut attached = false;
        for mark in self.lists.iter_mut().flat_map(|list| list.marks.iter_mut()) {
            if mark.anchor.is_none()
                && mark.path.as_path() == &*path
                && let Some(row) = mark.row
                && let Some(anchor) = store_anchor(&store, buffer, row, cx)
            {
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
        if self.root.is_some() {
            return;
        }
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let Some(worktree) = project.read(cx).visible_worktrees(cx).next() else {
            return;
        };
        let worktree = worktree.read(cx);
        let root = worktree.abs_path().display().to_string();
        self.root_name = worktree.root_name_str().to_string();

        let store = KeyValueStore::global(cx);
        let read = |prefix: &str| {
            store
                .read_kvp(&format!("{prefix}{root}"))
                .log_err()
                .flatten()
        };
        let marks = read(MARKS_PREFIX)
            .and_then(|text| serde_json::from_str::<Vec<SavedMark>>(&text).log_err())
            .unwrap_or_default();
        let lists = read(LISTS_PREFIX)
            .and_then(|text| serde_json::from_str::<Vec<SavedList>>(&text).log_err());
        self.orders_by_place = lists.is_none();

        // An earlier version writes only the marks, so they say which files are bookmarked and
        // which bookmarks have a mnemonic. The lists add their order.
        let mut marks: BTreeMap<(PathBuf, Option<u32>), Option<char>> = marks
            .into_iter()
            .map(|mark| ((mark.path, mark.row), mark.mnemonic))
            .collect();
        let mut loaded = Vec::new();
        for list in lists.unwrap_or_default() {
            let kept = list
                .marks
                .into_iter()
                .filter_map(|mark| {
                    let known = marks.remove(&(mark.path.clone(), mark.row));
                    if mark.row.is_none() && known.is_none() {
                        return None;
                    }
                    Some(Mark::new(mark.path, mark.row, known.flatten()))
                })
                .collect();
            loaded.push(BookmarkList {
                name: list.name,
                is_default: list.is_default,
                marks: kept,
            });
        }
        // What was set up before the folder was known.
        let added = std::mem::replace(&mut self.lists, loaded);
        let mut unlisted = marks
            .into_iter()
            .map(|((path, row), mnemonic)| Mark::new(path, row, mnemonic))
            .collect::<Vec<_>>();
        for list in added {
            match self.lists.iter_mut().find(|other| other.name == list.name) {
                Some(other) => {
                    other.marks.splice(0..0, list.marks);
                }
                None if list.name == UNNAMED_LIST => unlisted.extend(list.marks),
                None => self.lists.push(BookmarkList {
                    is_default: false,
                    ..list
                }),
            }
        }
        if let Some(list) = self.default_list() {
            list.marks.splice(0..0, unlisted);
        }
        self.root = Some(root);

        let open = project.read(cx).opened_buffers(cx);
        for buffer in open {
            self.attach(&buffer, cx);
        }
        self.sync(cx);
        cx.emit(MarksChanged);
        cx.notify();
    }

    /// Brings the lists in line with the bookmarks of the store, which the editor changes on its
    /// own, such as with F11.
    pub fn sync(&mut self, cx: &mut Context<Self>) {
        if self.root.is_none() {
            return;
        }
        let Some(store) = self.store(cx) else {
            return;
        };
        let mut changed = false;

        for list in &mut self.lists {
            list.marks.retain_mut(|mark| {
                let Some((buffer, anchor)) = mark.anchor.clone() else {
                    return true;
                };
                let found = store.update(cx, |store, cx| {
                    store
                        .find_bookmark(&buffer, anchor, cx)
                        .map(|bookmark| bookmark.anchor)
                });
                let Some(anchor) = found else {
                    changed = true;
                    return false;
                };
                // A renamed file takes its bookmarks along.
                if let Some(path) = BookmarkStore::abs_path_from_buffer(&buffer, cx)
                    && mark.path.as_path() != &*path
                {
                    mark.path = path.to_path_buf();
                    changed = true;
                }
                mark.anchor = Some((buffer, anchor));
                true
            });
        }

        // The rows of the store that no mark has yet.
        let mut free: BTreeMap<PathBuf, BTreeSet<u32>> = store
            .read(cx)
            .all_serialized_bookmarks(cx)
            .into_iter()
            .map(|(path, bookmarks)| {
                (
                    path.to_path_buf(),
                    bookmarks.into_iter().map(|bookmark| bookmark.row).collect(),
                )
            })
            .collect();
        let known_paths: HashSet<PathBuf> = free.keys().cloned().collect();

        // Two bookmarks whose lines have become one are one, which keeps a mnemonic of either.
        let mut mnemonics = HashMap::new();
        for mark in self.lists.iter().flat_map(|list| &list.marks) {
            if mark.anchor.is_some()
                && let (Some(row), Some(mnemonic)) = (mark.row(cx), mark.mnemonic)
            {
                mnemonics
                    .entry((mark.path.clone(), row))
                    .or_insert(mnemonic);
            }
        }
        let mut claimed = HashSet::new();
        for list in &mut self.lists {
            list.marks.retain_mut(|mark| {
                if mark.anchor.is_none() {
                    return true;
                }
                let Some(row) = mark.row(cx) else {
                    return true;
                };
                let place = (mark.path.clone(), row);
                if mark.mnemonic.is_none() {
                    mark.mnemonic = mnemonics.get(&place).copied();
                }
                if !claimed.insert(place) {
                    changed = true;
                    return false;
                }
                if let Some(rows) = free.get_mut(&mark.path) {
                    rows.remove(&row);
                }
                true
            });
        }

        // The marks of files that are not open, by file and in the order of their rows.
        let mut closed: BTreeMap<PathBuf, Vec<(u32, usize, usize)>> = BTreeMap::new();
        for (list_index, list) in self.lists.iter_mut().enumerate() {
            for (mark_index, mark) in list.marks.iter_mut().enumerate() {
                if mark.anchor.is_none()
                    && let Some(row) = mark.row
                {
                    if !mark.is_elsewhere {
                        closed
                            .entry(mark.path.clone())
                            .or_default()
                            .push((row, list_index, mark_index));
                    } else if free
                        .get_mut(&mark.path)
                        .is_some_and(|rows| rows.remove(&row))
                    {
                        mark.is_elsewhere = false;
                    }
                }
            }
        }
        let mut moved = Vec::new();
        let mut gone = HashSet::new();
        for (path, mut marks) in closed {
            marks.sort();
            let mut rows = free.remove(&path).unwrap_or_default();
            // As many as there were: their lines have moved, and they have kept their order. A
            // row that another one had before says nothing then.
            if rows.len() != marks.len() {
                marks.retain(|(row, _, _)| !rows.remove(row));
            }
            for (_, list_index, mark_index) in marks {
                match rows.pop_first() {
                    Some(row) => moved.push((list_index, mark_index, row)),
                    // The store knows the file and has fewer bookmarks in it. Without the file in
                    // the store, nothing is known yet.
                    None if known_paths.contains(&path) => {
                        gone.insert((list_index, mark_index));
                    }
                    None => {}
                }
            }
            free.insert(path, rows);
        }
        for (list_index, mark_index, row) in moved {
            if let Some(mark) = self
                .lists
                .get_mut(list_index)
                .and_then(|list| list.marks.get_mut(mark_index))
                && mark.row != Some(row)
            {
                mark.row = Some(row);
                changed = true;
            }
        }
        if !gone.is_empty() {
            changed = true;
            for (list_index, list) in self.lists.iter_mut().enumerate() {
                let mut mark_index = 0;
                list.marks.retain(|_| {
                    let is_kept = !gone.contains(&(list_index, mark_index));
                    mark_index += 1;
                    is_kept
                });
            }
        }

        let new = free
            .into_iter()
            .flat_map(|(path, rows)| {
                rows.into_iter()
                    .map(move |row| Mark::new(path.clone(), Some(row), None))
            })
            .collect::<Vec<_>>();
        if !new.is_empty() {
            changed = true;
            let orders_by_place = std::mem::take(&mut self.orders_by_place);
            if let Some(list) = self.default_list() {
                list.marks.splice(0..0, new);
                if orders_by_place {
                    list.marks
                        .sort_by(|first, second| compare_places(first, second, &|_| false, cx));
                }
            }
        }

        if let Some(project) = self.project.upgrade() {
            let open = project.read(cx).opened_buffers(cx);
            for buffer in open {
                self.attach(&buffer, cx);
            }
        }
        if changed {
            self.changed(cx);
        }
    }

    /// Removes every bookmark and keeps the lists. The store knows nothing of a file that is not
    /// open, so `sync` would keep its marks, hidden, for a later bookmark at the same line.
    fn forget_all(&mut self, cx: &mut Context<Self>) {
        for list in &mut self.lists {
            list.marks.clear();
        }
        self.changed(cx);
    }

    /// The default list, made when there is none.
    fn default_list(&mut self) -> Option<&mut BookmarkList> {
        if self.lists.is_empty() {
            self.lists.push(BookmarkList {
                name: self.root_name.clone(),
                is_default: true,
                marks: Vec::new(),
            });
        }
        self.ensure_default();
        self.lists.iter_mut().find(|list| list.is_default)
    }

    fn ensure_default(&mut self) {
        if !self.lists.iter().any(|list| list.is_default)
            && let Some(list) = self.lists.first_mut()
        {
            list.is_default = true;
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let marks = self
            .lists
            .iter()
            .flat_map(|list| &list.marks)
            .map(|mark| mark.saved(cx))
            .filter(|mark| mark.mnemonic.is_some() || mark.row.is_none())
            .collect::<Vec<_>>();
        let saved = self
            .lists
            .iter()
            .map(|list| SavedList {
                name: list.name.clone(),
                is_default: list.is_default,
                marks: list.marks.iter().map(|mark| mark.saved(cx)).collect(),
            })
            .collect::<Vec<_>>();
        let (Some(marks), Some(lists)) = (
            serde_json::to_string(&marks).log_err(),
            serde_json::to_string(&saved).log_err(),
        ) else {
            return;
        };
        let store = KeyValueStore::global(cx);
        let key_root = root.clone();
        db::write_and_log(cx, move || async move {
            store
                .write_kvp(format!("{MARKS_PREFIX}{key_root}"), marks)
                .await?;
            store
                .write_kvp(format!("{LISTS_PREFIX}{key_root}"), lists)
                .await?;
            anyhow::Ok(())
        });
        self.tell_other_windows(root, saved, cx);
    }

    /// Hands the lists to the other windows of the folder, whose next save would otherwise put
    /// the old ones back.
    fn tell_other_windows(&self, root: String, saved: Vec<SavedList>, cx: &mut Context<Self>) {
        let id = cx.entity_id();
        let others = cx
            .try_global::<AllMarks>()
            .into_iter()
            .flat_map(|all| all.0.values())
            .filter(|marks| marks.entity_id() != id)
            .cloned()
            .collect::<Vec<_>>();
        if others.is_empty() {
            return;
        }
        cx.defer(move |cx| {
            for other in others {
                other.update(cx, |other, cx| {
                    if other.root.as_ref() == Some(&root) {
                        other.adopt(&saved, cx);
                    }
                });
            }
        });
    }

    /// Takes over what another window of the folder has saved. Nothing is saved from here.
    fn adopt(&mut self, saved: &[SavedList], cx: &mut Context<Self>) {
        let mut own = std::mem::take(&mut self.lists)
            .into_iter()
            .flat_map(|list| list.marks)
            .collect::<Vec<_>>();
        self.lists = saved
            .iter()
            .map(|list| BookmarkList {
                name: list.name.clone(),
                is_default: list.is_default,
                marks: list
                    .marks
                    .iter()
                    .map(|saved| {
                        let position = own
                            .iter()
                            .position(|mark| mark.path == saved.path && mark.row(cx) == saved.row);
                        match position {
                            Some(position) => Mark {
                                mnemonic: saved.mnemonic,
                                ..own.remove(position)
                            },
                            None => Mark {
                                is_elsewhere: saved.row.is_some(),
                                ..Mark::new(saved.path.clone(), saved.row, saved.mnemonic)
                            },
                        }
                    })
                    .collect(),
            })
            .collect();
        // A line that has a bookmark in the store of this window keeps it.
        own.retain(|mark| mark.anchor.is_some());
        if !own.is_empty()
            && let Some(list) = self.default_list()
        {
            list.marks.splice(0..0, own);
        }
        cx.emit(MarksChanged);
        cx.notify();
        cx.refresh_windows();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        cx.emit(MarksChanged);
        cx.notify();
        // The gutter shows the mnemonics.
        cx.refresh_windows();
    }

    fn store(&self, cx: &App) -> Option<Entity<BookmarkStore>> {
        Some(self.project.upgrade()?.read(cx).bookmark_store())
    }

    pub fn by_mnemonic(&self, mnemonic: char) -> Option<&Mark> {
        self.lists
            .iter()
            .flat_map(|list| &list.marks)
            .find(|mark| mark.mnemonic == Some(mnemonic))
    }

    pub fn mnemonic_at(&self, path: &Path, row: Option<u32>, cx: &App) -> Option<char> {
        self.lists
            .iter()
            .flat_map(|list| &list.marks)
            .find(|mark| mark.path == path && mark.row(cx) == row)
            .and_then(|mark| mark.mnemonic)
    }

    /// The list and the place in it of the bookmark of the target.
    fn position_of(&self, target: &MarkTarget, cx: &App) -> Option<(usize, usize)> {
        self.lists
            .iter()
            .enumerate()
            .find_map(|(list_index, list)| {
                let mark_index = list.marks.iter().position(|mark| target.is(mark, cx))?;
                Some((list_index, mark_index))
            })
    }

    /// Another bookmark that has the mnemonic already, as words to ask with.
    fn taken_by(&self, mnemonic: char, target: &MarkTarget, cx: &App) -> Option<String> {
        self.by_mnemonic(mnemonic)
            .filter(|mark| !target.is(mark, cx))
            .map(|mark| MarkTarget::describe(&mark.path, mark.row(cx)))
    }

    /// Gives the target the mnemonic, and takes it from whatever had it. A target without a
    /// bookmark gets one at the top of the default list.
    pub fn set(&mut self, target: &MarkTarget, mnemonic: Option<char>, cx: &mut Context<Self>) {
        let Some(store) = self.store(cx) else {
            return;
        };
        if let Some(mnemonic) = mnemonic {
            for mark in self.lists.iter_mut().flat_map(|list| list.marks.iter_mut()) {
                if mark.mnemonic == Some(mnemonic) {
                    mark.mnemonic = None;
                }
            }
        }
        let (path, row, anchor) = match target {
            MarkTarget::Line { buffer, path, row } => {
                let anchor = buffer
                    .read(cx)
                    .text_snapshot()
                    .anchor_before(Point::new(*row, 0));
                let anchor = store.update(cx, |store, cx| {
                    if store.find_bookmark(buffer, anchor, cx).is_none() {
                        store.toggle_bookmark(buffer.clone(), anchor, String::new(), cx);
                    }
                    store
                        .find_bookmark(buffer, anchor, cx)
                        .map(|bookmark| bookmark.anchor)
                });
                self.watch(buffer, cx);
                (
                    path,
                    Some(*row),
                    anchor.map(|anchor| (buffer.clone(), anchor)),
                )
            }
            MarkTarget::Path(path) => (path, None, None),
        };
        match self.position_of(target, cx) {
            Some((list_index, mark_index)) => {
                if let Some(mark) = self
                    .lists
                    .get_mut(list_index)
                    .and_then(|list| list.marks.get_mut(mark_index))
                {
                    mark.mnemonic = mnemonic;
                    if anchor.is_some() {
                        mark.anchor = anchor;
                    }
                }
            }
            None => {
                let mut mark = Mark::new(path.clone(), row, mnemonic);
                mark.anchor = anchor;
                if let Some(list) = self.default_list() {
                    list.marks.insert(0, mark);
                }
            }
        }
        self.changed(cx);
    }

    /// Removes the bookmark of the target, with its line bookmark.
    pub fn remove(&mut self, target: &MarkTarget, cx: &mut Context<Self>) {
        while let Some((list_index, mark_index)) = self.position_of(target, cx) {
            let Some(list) = self.lists.get_mut(list_index) else {
                break;
            };
            list.marks.remove(mark_index);
        }
        if let MarkTarget::Line { buffer, row, .. } = target
            && let Some(store) = self.store(cx)
        {
            let anchor = buffer
                .read(cx)
                .text_snapshot()
                .anchor_before(Point::new(*row, 0));
            store.update(cx, |store, cx| {
                // Toggling a line without a bookmark would add one.
                if store.find_bookmark(buffer, anchor, cx).is_some() {
                    store.toggle_bookmark(buffer.clone(), anchor, String::new(), cx);
                }
            });
        }
        self.changed(cx);
    }

    /// Whether a list may be called this. `renamed` is the list that is being renamed.
    fn is_free_name(&self, name: &str, renamed: Option<&str>) -> bool {
        !self
            .lists
            .iter()
            .any(|list| list.name == name && renamed != Some(list.name.as_str()))
    }

    /// Returns `false` for a name that is empty or taken.
    pub fn create_list(&mut self, name: &str, is_default: bool, cx: &mut Context<Self>) -> bool {
        let name = name.trim();
        if name.is_empty() || !self.is_free_name(name, None) {
            return false;
        }
        let is_default = is_default || self.lists.is_empty();
        if is_default {
            for list in &mut self.lists {
                list.is_default = false;
            }
        }
        let index = if is_default {
            0
        } else {
            1.min(self.lists.len())
        };
        self.lists.insert(
            index,
            BookmarkList {
                name: name.to_string(),
                is_default,
                marks: Vec::new(),
            },
        );
        self.changed(cx);
        true
    }

    /// Returns `false` for a name that is empty or taken.
    pub fn rename_list(&mut self, old: &str, new: &str, cx: &mut Context<Self>) -> bool {
        let new = new.trim();
        if new.is_empty() || !self.is_free_name(new, Some(old)) {
            return false;
        }
        if let Some(list) = self.lists.iter_mut().find(|list| list.name == old) {
            list.name = new.to_string();
            self.changed(cx);
        }
        true
    }

    /// Removes a list. The caller removes its bookmarks first.
    pub fn delete_list(&mut self, name: &str, cx: &mut Context<Self>) {
        self.lists.retain(|list| list.name != name);
        self.ensure_default();
        self.changed(cx);
    }

    /// The default list is the first one.
    pub fn set_default(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(index) = self.lists.iter().position(|list| list.name == name) else {
            return;
        };
        for list in &mut self.lists {
            list.is_default = false;
        }
        let mut list = self.lists.remove(index);
        list.is_default = true;
        self.lists.insert(0, list);
        self.changed(cx);
    }

    /// Moves a list up or down. The default list stays first.
    pub fn move_list(&mut self, name: &str, down: bool, cx: &mut Context<Self>) {
        let Some(index) = self.lists.iter().position(|list| list.name == name) else {
            return;
        };
        let other = if down {
            index + 1
        } else {
            let Some(other) = index.checked_sub(1) else {
                return;
            };
            other
        };
        let is_fixed = |index: usize| self.lists.get(index).is_none_or(|list| list.is_default);
        if is_fixed(index) || is_fixed(other) {
            return;
        }
        self.lists.swap(index, other);
        self.changed(cx);
    }

    /// Puts the bookmarks of a list in the given order of their present places.
    pub fn arrange(&mut self, name: &str, order: &[usize], cx: &mut Context<Self>) {
        let Some(list) = self.lists.iter_mut().find(|list| list.name == name) else {
            return;
        };
        let arranged = order
            .iter()
            .filter_map(|index| list.marks.get(*index).cloned())
            .collect::<Vec<_>>();
        // An order that does not name every bookmark once would lose some.
        let named = order.iter().collect::<HashSet<_>>().len();
        if arranged.len() != list.marks.len() || named != list.marks.len() {
            return;
        }
        list.marks = arranged;
        self.changed(cx);
    }

    pub fn sort_list(
        &mut self,
        name: &str,
        is_directory: &dyn Fn(&Path) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(list) = self.lists.iter_mut().find(|list| list.name == name) else {
            return;
        };
        list.marks
            .sort_by(|first, second| compare_places(first, second, is_directory, cx));
        self.changed(cx);
    }

    /// Moves the bookmarks at these places of one list to the top of another.
    pub fn move_to_list(&mut self, from: &str, places: &[usize], to: &str, cx: &mut Context<Self>) {
        if from == to || !self.lists.iter().any(|list| list.name == to) {
            return;
        }
        let Some(list) = self.lists.iter_mut().find(|list| list.name == from) else {
            return;
        };
        let mut moved = Vec::new();
        let mut place = 0;
        list.marks.retain(|mark| {
            let is_moved = places.contains(&place);
            place += 1;
            if is_moved {
                moved.push(mark.clone());
            }
            !is_moved
        });
        if let Some(list) = self.lists.iter_mut().find(|list| list.name == to) {
            list.marks.splice(0..0, moved);
        }
        self.changed(cx);
    }

    /// Saved rows are those of the file on disk.
    fn watch(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        self.buffer_subscriptions
            .entry(buffer.entity_id())
            .or_insert_with(|| {
                cx.subscribe(buffer, |this, _, event, cx| {
                    // A file that was changed outside has its lines elsewhere after a reload.
                    if matches!(event, BufferEvent::Saved | BufferEvent::Reloaded) {
                        this.changed(cx);
                    }
                })
            });
    }
}

/// The selected file or folder of the Project window when that has the focus, else the line of the
/// cursor.
fn target_at_focus(workspace: &Workspace, window: &Window, cx: &App) -> Option<MarkTarget> {
    if let Some(panel) = workspace.panel::<ProjectPanel>(cx)
        && panel.focus_handle(cx).contains_focused(window, cx)
    {
        return selected_in_project_panel(workspace, cx);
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

fn selected_in_project_panel(workspace: &Workspace, cx: &App) -> Option<MarkTarget> {
    let panel = workspace.panel::<ProjectPanel>(cx)?;
    let path = panel.read(cx).selected_entry_project_path(cx)?;
    let path = workspace.project().read(cx).absolute_path(&path, cx)?;
    Some(MarkTarget::Path(path))
}

/// F11 in the Project window: sets or removes the bookmark of the selected file or folder.
pub(crate) fn toggle_selected_file(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(target) = selected_in_project_panel(workspace, cx) else {
        return;
    };
    let marks = Marks::of(workspace.project(), cx);
    marks.update(cx, |marks, cx| {
        if marks.position_of(&target, cx).is_some() {
            marks.remove(&target, cx);
        } else {
            marks.set(&target, None, cx);
        }
    });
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

/// Sets that mnemonic on the target, or removes the bookmark that has it there.
pub(crate) fn toggle_target_mnemonic(
    marks: Entity<Marks>,
    target: MarkTarget,
    mnemonic: char,
    window: &mut Window,
    cx: &mut App,
) {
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

/// Ctrl+Shift and a digit.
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
    toggle_target_mnemonic(marks, target, mnemonic, window, cx);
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
    show_mnemonic_popup(workspace, target, window, cx);
}

pub(crate) fn show_mnemonic_popup(
    workspace: &mut Workspace,
    target: MarkTarget,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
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

/// "Create Bookmark List" and "Rename Bookmark List".
pub(crate) struct ListDialog {
    marks: Entity<Marks>,
    pub(crate) name: Entity<Editor>,
    /// The present name of the list, when an existing one is renamed.
    renames: Option<String>,
    use_as_default: bool,
    pub(crate) name_is_taken: bool,
}

impl ModalView for ListDialog {}

impl EventEmitter<DismissEvent> for ListDialog {}

impl Focusable for ListDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

pub(crate) fn show_list_dialog(
    workspace: &mut Workspace,
    renames: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let marks = Marks::of(workspace.project(), cx);
    let suggested = renames.clone().unwrap_or_else(|| {
        let marks = marks.read(cx);
        (1..)
            .map(|number| match number {
                1 => "New List".to_string(),
                number => format!("New List {number}"),
            })
            .find(|name| marks.is_free_name(name, None))
            .unwrap_or_default()
    });
    workspace.toggle_modal(window, cx, move |window, cx| {
        let name = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(suggested, window, cx);
            editor.select_all(&SelectAll, window, cx);
            editor
        });
        ListDialog {
            marks,
            name,
            renames,
            use_as_default: false,
            name_is_taken: false,
        }
    });
}

impl ListDialog {
    fn confirm(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).text(cx);
        if name.trim().is_empty() {
            return;
        }
        let renames = self.renames.clone();
        let use_as_default = self.use_as_default;
        let done = self.marks.update(cx, |marks, cx| match renames {
            Some(old) => marks.rename_list(&old, &name, cx),
            None => marks.create_list(&name, use_as_default, cx),
        });
        if done {
            cx.emit(DismissEvent);
        } else {
            self.name_is_taken = true;
            cx.notify();
        }
    }
}

impl Render for ListDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, button) = match self.renames {
            Some(_) => ("Rename Bookmark List", "Rename"),
            None => ("Create Bookmark List", "Create"),
        };
        v_flex()
            .key_context("FeatherBookmarkList")
            .w(rems(22.))
            .p_3()
            .gap_2()
            .elevation_3(cx)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.confirm(cx)))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keystroke = &event.keystroke;
                if this.renames.is_none() && keystroke.modifiers.alt && keystroke.key == "d" {
                    cx.stop_propagation();
                    this.use_as_default = !this.use_as_default;
                    cx.notify();
                }
            }))
            .child(Label::new(title))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_1()
                    .rounded_sm()
                    .border_color(cx.theme().colors().border)
                    .child(self.name.clone()),
            )
            .when(self.name_is_taken, |this| {
                this.child(
                    Label::new("A list with the specified name already exists")
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
            })
            .when(self.renames.is_none(), |this| {
                this.child(
                    Checkbox::new(
                        "use-as-default-list",
                        ToggleState::from(self.use_as_default),
                    )
                    .label("Use as default list (Alt+D)")
                    .on_click(cx.listener(
                        |this, state: &ToggleState, _, cx| {
                            this.use_as_default = state.selected();
                            cx.notify();
                        },
                    )),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_1()
                    .child(
                        Button::new("cancel-list", "Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("confirm-list", button)
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    ),
            )
    }
}
