//! The Commit window: the changes of the project in their changelists, the commit message below
//! them, and the shelf in a second tab.

mod amend;
mod checks;
mod file_actions;
mod patches;
mod selection;
mod toolbar;
mod tree;

use self::{
    amend::Amend,
    file_actions::{IgnoreFile, add_copy_path},
    tree::{GroupKey, GroupKind, Rows, collapse_key},
};
use crate::{
    AddToGit, ApplyPatch, ApplyPatchFromClipboard, CollapseSelected, Commit, CommitAndPush,
    CommitAndRebase, CommitSelected, CopyAsPatch, CreatePatch, DeleteFiles, DeleteSelected,
    ExpandSelected, FocusChanges, ImportPatches, MoveToChangelist, NewChangelist, OpenContextMenu,
    OpenSelectedFile, RefreshChanges, RenameSelected, Rollback, SetActiveChangelist, SetAuthor,
    Shelve, ShelveSilently, ShowCommitOptions, ShowCommitOutput, ShowCommitTab, ShowHistory,
    ShowMessageHistory, ShowShelfTab, ShowStashTab, ToggleAmend, ToggleTicked, Unshelve,
    UnshelveSilently,
    changelists::ChangeKind,
    changes::{
        ChangedFile, Changes, ChangesEvent, ChosenChanges, CommitReport, CommitRequest,
        joined_state,
    },
    messages::{CommitChecks, CommitMessages},
    name_modal::NameModal,
    patch::{self, PatchKind},
    shelf::{ShelvedFile, ShelvedList},
    unshelve_modal::{UnshelveModal, UnshelveRequest, UnshelveTarget},
};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent, file_status_label_color};
use file_icons::FileIcons;
use git::{
    repository::{AskPassDelegate, CommitOptions, REMOTE_CANCELLED_BY_USER, RepoPath},
    status::{FileStatus, StatusCode},
};
use git_ui::feather_stash::StashTab;
use git_ui::git_panel::feather_commit_window::{
    CommitWindowSettings, push_in_turn, rebase_into_target, uses_commit_window,
};
use git_ui_core::{askpass_modal::AskPassModal, notifications::open_output};
use gpui::{
    Action, Anchor, AnyElement, AnyWindowHandle, App, AsyncApp, AsyncWindowContext, ClickEvent,
    Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, Pixels, Point, PromptLevel, Render, ScrollStrategy, SharedString, Subscription,
    Task, UniformListScrollHandle, WeakEntity, Window, anchored, deferred, point, px, uniform_list,
};
use language::Buffer;
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::{
    Fs, Project,
    git_store::{Repository, RepositoryId},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use ui::{
    Checkbox, ContextMenu, Disclosure, Metrics, PopoverMenu, PopoverMenuHandle, ToolWindowHeader,
    ToolWindowTab, Tooltip, field_shape, focus_ring_color, prelude::*, tonal_fill,
};
use util::ResultExt as _;
use workspace::{
    HideStatusItem, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};
use zed_actions::{feather_merge::ShowConflicts, git_panel::ToggleFocus};

mod history;

const CONFLICTS: &str = "conflicts";
const UNVERSIONED: &str = "unversioned";
const LAST_COMMIT: &str = "last commit";
const SHELVED_BEFORE: &str = "unshelved";
const SHELF_DELETED: &str = "deleted";
const SAVE_DELAY: Duration = Duration::from_millis(500);
const MAXIMUM_MENU_LINE: usize = 60;
const MAXIMUM_NAMES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTab {
    Commit,
    Shelf,
    Stash,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Row {
    /// A changelist by its identifier, or one of the groups that are not changelists.
    List(String),
    Group(&'static str),
    /// A repository, a module or a folder with changed files.
    Folder {
        key: GroupKey,
        name: SharedString,
    },
    File {
        /// `None` for an unversioned file.
        list: Option<String>,
        path: String,
    },
    Hunk {
        list: Option<String>,
        path: String,
        index: usize,
    },
    Note(SharedString),
    CommittedFile(char, RepoPath),
    Shelved(PathBuf),
    /// A repository, a module or a folder with shelved files.
    ShelvedFolder {
        list: PathBuf,
        key: GroupKey,
        name: SharedString,
    },
    ShelvedFile {
        list: PathBuf,
        /// The path that the user knows the file by.
        path: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub is_error: bool,
    pub text: SharedString,
    pub details: Option<String>,
    /// The checks stopped the commit, and the user can go on. Holds what comes after it then.
    pub commit_anyway: Option<AfterCommit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AfterCommit {
    Nothing,
    Push,
    /// The commit goes into the one that it fixes.
    Rebase,
}

/// The commit that the message in the editor is about, which came with it from the log.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FixupTarget {
    repository: RepositoryId,
    sha: String,
    /// The first line of the message. Once it is another one, this is an ordinary commit.
    subject: String,
}

/// The panel that has the state of the Commit window, and the window that it is in. The panels of a
/// project share this, so that what one of them started ends in the one that took over from it.
#[derive(Clone)]
struct LivePanel(Rc<RefCell<(WeakEntity<CommitPanel>, AnyWindowHandle)>>);

impl LivePanel {
    fn set(&self, panel: WeakEntity<CommitPanel>, window: AnyWindowHandle) {
        *self.0.borrow_mut() = (panel, window);
    }

    fn panel(&self) -> Option<Entity<CommitPanel>> {
        self.0.borrow().0.upgrade()
    }

    fn update<R>(
        &self,
        cx: &mut AsyncApp,
        update: impl FnOnce(&mut CommitPanel, &mut Context<CommitPanel>) -> R,
    ) -> Result<R> {
        let panel = self.panel().context("the Commit window is gone")?;
        Ok(panel.update(cx, update))
    }

    fn update_in<R>(
        &self,
        cx: &mut AsyncApp,
        update: impl FnOnce(&mut CommitPanel, &mut Window, &mut Context<CommitPanel>) -> R,
    ) -> Result<R> {
        let panel = self.panel().context("the Commit window is gone")?;
        let window = self.0.borrow().1;
        window.update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| update(panel, window, cx))
        })
    }
}

/// What moves with the Commit window to another window of the project.
struct HandedOver {
    messages: CommitMessages,
    messages_root: Option<PathBuf>,
    message_list: String,
    message: String,
    tab: PanelTab,
    suggestion: Option<SharedString>,
    amend: Option<Amend>,
    fixup_target: Option<FixupTarget>,
    author: Option<(String, String)>,
    skip_hooks: bool,
    ticked_shelved: HashSet<(PathBuf, String)>,
    collapsed: HashSet<String>,
    expanded: HashSet<(Option<String>, String)>,
    /// What runs goes on, and ends in the panel that takes over.
    busy: Option<&'static str>,
    notice: Option<Notice>,
    check_notes: Vec<String>,
}

struct OpenMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

/// The files of each changelist and the single changes that rows stand for.
struct RowChanges {
    files: BTreeMap<String, Vec<String>>,
    hunks: BTreeSet<(String, usize)>,
}

pub struct CommitPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    pub(crate) changes: Entity<Changes>,
    focus_handle: FocusHandle,
    list_focus_handle: FocusHandle,
    pub(crate) tab: PanelTab,
    pub(crate) rows: Vec<Row>,
    /// How deep each row is.
    levels: Vec<usize>,
    files_of_groups: HashMap<GroupKey, Vec<String>>,
    /// The row that the keyboard moves from.
    pub(crate) selected: Option<usize>,
    /// All selected rows. They count only while `selected` is one of them.
    marked: BTreeSet<usize>,
    /// Where a selection of several rows began.
    anchor: Option<usize>,
    collapsed: HashSet<String>,
    expanded: HashSet<(Option<String>, String)>,
    expanded_shelves: HashSet<PathBuf>,
    ticked_shelved: HashSet<(PathBuf, String)>,
    pub(crate) editor: Entity<Editor>,
    pub(crate) messages: CommitMessages,
    messages_root: Option<PathBuf>,
    /// The changelist whose message is in the editor.
    message_list: String,
    /// What Git proposed for a merge or the like, so that it is proposed only once.
    suggestion: Option<SharedString>,
    amend: Option<Amend>,
    fixup_target: Option<FixupTarget>,
    /// For the next commit only, like skipping the hooks.
    author: Option<(String, String)>,
    skip_hooks: bool,
    /// What the checks before the current commit did.
    check_notes: Vec<String>,
    opening_differences: Task<()>,
    pub(crate) busy: Option<&'static str>,
    pub(crate) notice: Option<Notice>,
    scroll_handle: UniformListScrollHandle,
    menu: Option<OpenMenu>,
    message_history_button: PopoverMenuHandle<ContextMenu>,
    options_button: PopoverMenuHandle<ContextMenu>,
    view_options_button: PopoverMenuHandle<ContextMenu>,
    pub(crate) stash: Entity<StashTab>,
    save_messages: Option<Task<()>>,
    live: LivePanel,
    /// The window that this panel was made in.
    window: AnyWindowHandle,
    /// Another window shows the Commit window, and this panel is only in the dock.
    is_stand_in: bool,
    /// The panel that this one took over from, and that takes over again when this one goes.
    stand_in: Option<WeakEntity<Self>>,
    _subscriptions: Vec<Subscription>,
}

pub fn register(workspace: &mut Workspace) {
    history::register(workspace);
    // These are registered before the Git panel's own, and let them pass when that panel is used.
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        if uses_commit_window(workspace.project().read(cx), cx) {
            workspace.toggle_panel_focus::<CommitPanel>(window, cx);
        } else {
            cx.propagate();
        }
    });
    workspace.register_action(|workspace, _: &git_ui::git_panel::Toggle, window, cx| {
        if !uses_commit_window(workspace.project().read(cx), cx) {
            cx.propagate();
        } else if !workspace.toggle_panel_focus::<CommitPanel>(window, cx) {
            workspace.close_panel::<CommitPanel>(window, cx);
        }
    });
    workspace.register_action(
        |workspace, _: &git_ui::git_panel::FocusEditor, window, cx| {
            start_commit_message(workspace, false, window, cx);
        },
    );
    workspace.register_action(|workspace, _: &git::Commit, window, cx| {
        start_commit_message(workspace, false, window, cx);
    });
    workspace.register_action(|workspace, _: &git::Amend, window, cx| {
        start_commit_message(workspace, true, window, cx);
    });
    // The panel handles these itself when it has the focus.
    workspace.register_action(|workspace, _: &CreatePatch, window, cx| {
        if let Some(panel) = workspace.focus_panel::<CommitPanel>(window, cx) {
            panel.update(cx, |panel, cx| panel.create_patch_of_changes(cx));
        }
    });
    workspace.register_action(|workspace, action: &ApplyPatch, window, cx| {
        if let Some(panel) = workspace.focus_panel::<CommitPanel>(window, cx) {
            panel.update(cx, |panel, cx| panel.apply_patch(action, window, cx));
        }
    });
    workspace.register_action(|workspace, action: &ApplyPatchFromClipboard, window, cx| {
        if let Some(panel) = workspace.focus_panel::<CommitPanel>(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.apply_patch_from_clipboard(action, window, cx)
            });
        }
    });
    crate::git_menu::register(workspace);
}

fn start_commit_message(
    workspace: &mut Workspace,
    is_amended: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !uses_commit_window(workspace.project().read(cx), cx) {
        cx.propagate();
        return;
    }
    if let Some(panel) = workspace.focus_panel::<CommitPanel>(window, cx) {
        panel.update(cx, |panel, cx| {
            panel.set_tab(PanelTab::Commit, cx);
            if !panel.changes.read(cx).has_ticks() {
                panel
                    .changes
                    .update(cx, |changes, cx| changes.tick_active_list(cx));
            }
            if is_amended && panel.amend.is_none() {
                panel.toggle_amend(&ToggleAmend, window, cx);
            }
            panel.editor.focus_handle(cx).focus(window, cx);
        });
    }
}

impl CommitPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            // It moves to a window of its own, or back.
            let before = workspace.panel_of_project::<Self>(cx);
            let before = before.map(|before| before.read(cx).live.panel().unwrap_or(before));
            let panel = Self::with_changes(workspace, before.as_ref(), window, cx);
            if let Some(before) = before {
                let handed_over = before.update(cx, |before, cx| before.hand_over(cx));
                panel.update(cx, |panel, cx| {
                    panel.stand_in = Some(before.downgrade());
                    if let Some(handed_over) = handed_over {
                        panel.take_over(handed_over, window, cx);
                    }
                });
            }
            panel
        })
    }

    /// What the user did here and nothing saves. The ticks are in the changes, which both share.
    /// After that this panel only stands for the one in another window.
    fn hand_over(&mut self, cx: &App) -> Option<HandedOver> {
        if self.is_stand_in {
            return None;
        }
        self.is_stand_in = true;
        self.save_messages = None;
        Some(HandedOver {
            messages: std::mem::take(&mut self.messages),
            messages_root: self.messages_root.take(),
            message_list: std::mem::take(&mut self.message_list),
            message: self.message(cx),
            tab: self.tab,
            suggestion: self.suggestion.take(),
            amend: self.amend.take(),
            fixup_target: self.fixup_target.take(),
            author: self.author.take(),
            skip_hooks: self.skip_hooks,
            ticked_shelved: std::mem::take(&mut self.ticked_shelved),
            collapsed: std::mem::take(&mut self.collapsed),
            expanded: std::mem::take(&mut self.expanded),
            busy: self.busy.take(),
            notice: self.notice.take(),
            check_notes: std::mem::take(&mut self.check_notes),
        })
    }

    fn take_over(&mut self, before: HandedOver, window: &mut Window, cx: &mut Context<Self>) {
        self.is_stand_in = false;
        self.live.set(cx.weak_entity(), self.window);
        self.messages = before.messages;
        self.messages_root = before.messages_root;
        self.message_list = before.message_list;
        self.tab = before.tab;
        self.suggestion = before.suggestion;
        self.amend = before.amend;
        self.fixup_target = before.fixup_target;
        self.author = before.author;
        self.skip_hooks = before.skip_hooks;
        self.ticked_shelved = before.ticked_shelved;
        self.collapsed = before.collapsed;
        self.expanded = before.expanded;
        self.busy = before.busy;
        self.notice = before.notice;
        self.check_notes = before.check_notes;
        self.set_message(&before.message, window, cx);
        self.save_messages_later(cx);
        self.changes_changed(window, cx);
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        Self::with_changes(workspace, None, window, cx)
    }

    fn with_changes(
        workspace: &mut Workspace,
        before: Option<&Entity<Self>>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let fs = workspace.app_state().fs.clone();
        let workspace = workspace.weak_handle();
        let before = before.map(|before| {
            let before = before.read(cx);
            (before.changes.clone(), before.live.clone())
        });
        let handle = window.window_handle();
        cx.new(|cx| {
            let (changes, live) = before.unwrap_or_else(|| {
                (
                    cx.new(|cx| Changes::new(project.clone(), cx)),
                    LivePanel(Rc::new(RefCell::new((cx.weak_entity(), handle)))),
                )
            });
            let editor = cx.new(|cx| {
                let mut editor = Editor::auto_height(3, 8, window, cx);
                editor.set_placeholder_text("Commit message", window, cx);
                editor.set_show_wrap_guides(false, cx);
                editor.set_show_indent_guides(false, cx);
                editor.set_use_autoclose(false);
                editor
            });
            let focus_handle = cx.focus_handle();
            let stash = cx.new(|cx| StashTab::new(project.clone(), workspace.clone(), cx));
            let subscriptions = vec![
                // The tab counts them.
                cx.observe(&stash, |_, _, cx| cx.notify()),
                // What the window lists is what is on disk, so what is saved by itself is saved
                // when the user turns to it, as JetBrains IDEs do.
                cx.on_focus_in(&focus_handle, window, |this: &mut Self, window, cx| {
                    let workspace = this.workspace.clone();
                    window.defer(cx, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.save_automatically(window, cx).detach();
                            })
                            .log_err();
                    });
                }),
                cx.observe_in(&changes, window, |this: &mut Self, _, window, cx| {
                    this.changes_changed(window, cx);
                }),
                cx.subscribe(&changes, |this, _, event, cx| match event {
                    ChangesEvent::Problem(text) => this.show_error(text.clone(), cx),
                }),
                // Feather: "Current Changelist" of the TODO tool window lists the active one.
                cx.observe(&changes, |this: &mut Self, changes, cx| {
                    let changes = changes.read(cx);
                    let active = changes.lists().active();
                    let name = SharedString::from(active.name.clone());
                    let files = changes
                        .files_in(&active.id)
                        .filter_map(|file| {
                            file.repository
                                .read(cx)
                                .repo_path_to_project_path(&file.repo_path, cx)
                        })
                        .collect::<Vec<_>>();
                    feather_todo::set_active_changelist(&this.project, name, files, cx);
                }),
                cx.subscribe(&editor, |this, _, event, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.message_edited(cx);
                    }
                }),
                // A window of its own can close before the message is saved.
                cx.on_release(|this: &mut Self, cx| {
                    if this.is_stand_in {
                        return;
                    }
                    if let Some(root) = this.messages_root.as_ref()
                        && this.save_messages.is_some()
                    {
                        let save = this.messages.save(root, cx);
                        cx.background_spawn(async move { save.await.log_err() })
                            .detach();
                    }
                    if let Some(stand_in) = this.stand_in.take().and_then(|panel| panel.upgrade())
                        && let Some(handed_back) = this.hand_over(cx)
                    {
                        let window = stand_in.read(cx).window;
                        this.live.set(stand_in.downgrade(), window);
                        cx.defer(move |cx| {
                            // The window of the project can close with this one.
                            window
                                .update(cx, |_, window, cx| {
                                    stand_in.update(cx, |stand_in, cx| {
                                        stand_in.take_over(handed_back, window, cx)
                                    })
                                })
                                .ok();
                        });
                    }
                }),
                // Another IDE may have written its changelists or its shelf in the meantime.
                cx.observe_window_activation(window, |this, window, cx| {
                    if window.is_window_active() {
                        this.changes
                            .update(cx, |changes, cx| changes.reload_files(cx));
                    }
                }),
            ];
            let mut this = Self {
                workspace,
                project,
                fs,
                changes,
                focus_handle,
                list_focus_handle: cx.focus_handle(),
                tab: PanelTab::Commit,
                rows: Vec::new(),
                levels: Vec::new(),
                files_of_groups: HashMap::default(),
                selected: None,
                marked: BTreeSet::new(),
                anchor: None,
                collapsed: [SHELVED_BEFORE, SHELF_DELETED]
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                expanded: HashSet::default(),
                expanded_shelves: HashSet::default(),
                ticked_shelved: HashSet::default(),
                editor,
                messages: CommitMessages::default(),
                messages_root: None,
                message_list: String::new(),
                suggestion: None,
                amend: None,
                fixup_target: None,
                author: None,
                skip_hooks: false,
                check_notes: Vec::new(),
                opening_differences: Task::ready(()),
                busy: None,
                notice: None,
                scroll_handle: UniformListScrollHandle::new(),
                menu: None,
                message_history_button: PopoverMenuHandle::default(),
                options_button: PopoverMenuHandle::default(),
                view_options_button: PopoverMenuHandle::default(),
                stash,
                save_messages: None,
                live,
                window: handle,
                is_stand_in: false,
                stand_in: None,
                _subscriptions: subscriptions,
            };
            this.changes_changed(window, cx);
            this
        })
    }

    fn changes_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_stand_in {
            return;
        }
        let root = self.changes.read(cx).root().map(Path::to_path_buf);
        if root != self.messages_root
            && let Some(root) = &root
        {
            self.messages = CommitMessages::load(root, cx);
            self.message_list.clear();
        }
        self.messages_root = root;
        self.show_message_of_active_list(window, cx);
        self.rebuild_rows(cx);
    }

    // Message

    fn message(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    fn set_message(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
    }

    /// Each changelist has its own message, and the active one is what gets committed next.
    fn show_message_of_active_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, comment) = {
            let active = self.changes.read(cx).lists().active();
            (active.name.clone(), active.comment.clone())
        };
        if self.amend.is_some() {
            return;
        }
        // The project's file is read after the first message is shown.
        let is_late_comment = self.messages.draft(&name).is_none()
            && !comment.is_empty()
            && self.message(cx).is_empty();
        if self.message_list != name || is_late_comment {
            self.message_list = name;
            // A JetBrains IDE keeps the message in the comment of the list.
            let text = self
                .messages
                .draft(&self.message_list)
                .unwrap_or(&comment)
                .to_string();
            self.set_message(&text, window, cx);
        }
        let suggestion = self
            .project
            .read(cx)
            .active_repository(cx)
            .and_then(|repository| repository.read(cx).merge.message.clone());
        if self.suggestion != suggestion {
            // The message of a merge goes with the merge, unless the user has changed it.
            let message = self.message(cx);
            let is_last_suggestion = self
                .suggestion
                .as_ref()
                .is_some_and(|last| last.trim() == message.trim());
            if message.is_empty() || is_last_suggestion {
                let text = suggestion.clone().unwrap_or_default();
                self.set_message(&text, window, cx);
            }
            self.suggestion = suggestion;
        }
    }

    fn message_edited(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.amend.is_some() || self.message_list.is_empty() {
            return;
        }
        let text = self.message(cx);
        if text.is_empty() && self.messages.draft(&self.message_list).is_none() {
            return;
        }
        if self.messages.set_draft(&self.message_list, &text) {
            self.save_messages_later(cx);
        }
    }

    fn save_messages_later(&mut self, cx: &mut Context<Self>) {
        self.save_messages = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let save = this.read_with(cx, |this, cx| {
                let root = this.messages_root.as_ref()?;
                Some(this.messages.save(root, cx))
            });
            if let Some(Some(save)) = save.log_err() {
                save.await.log_err();
            }
        }));
    }

    // Rows

    pub(crate) fn set_tab(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.selected = None;
            self.marked.clear();
            self.anchor = None;
            if tab == PanelTab::Shelf {
                self.changes
                    .update(cx, |changes, cx| changes.reload_shelf(cx))
                    .detach();
            }
        }
        self.rebuild_rows(cx);
    }

    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let selected_row = self
            .selected
            .and_then(|index| self.rows.get(index))
            .cloned();
        let marked_rows = self.marked_rows();
        let rows = match self.tab {
            PanelTab::Commit => self.change_rows(false, cx),
            PanelTab::Shelf => self.shelf_rows(cx),
            // The list of the stash draws its own rows.
            PanelTab::Stash => Rows::default(),
        };
        self.rows = rows.rows;
        self.levels = rows.levels;
        self.files_of_groups = rows.files_of_groups;
        self.restore_marks(marked_rows);
        self.selected = selected_row
            .and_then(|selected| self.rows.iter().position(|row| *row == selected))
            .or(self
                .selected
                .map(|index| index.min(self.rows.len().saturating_sub(1))))
            .filter(|_| !self.rows.is_empty());
        cx.notify();
    }

    fn shelf_rows(&self, cx: &App) -> Rows {
        let shelved = self.changes.read(cx).shelved();
        let mut rows = Rows::default();
        let is_new = |list: &&ShelvedList| !list.is_deleted && !list.is_unshelved;
        for list in shelved.iter().filter(is_new) {
            self.push_shelved(&mut rows, list, cx);
        }
        let shows_unshelved = self.messages.shows_unshelved();
        let is_old = |list: &&ShelvedList| shows_unshelved && !list.is_deleted && list.is_unshelved;
        let is_deleted = |list: &&ShelvedList| list.is_deleted;
        let groups: [(&'static str, Vec<&ShelvedList>); 2] = [
            (SHELVED_BEFORE, shelved.iter().filter(is_old).collect()),
            (SHELF_DELETED, shelved.iter().filter(is_deleted).collect()),
        ];
        for (group, lists) in groups {
            if lists.is_empty() {
                continue;
            }
            rows.push(0, Row::Group(group));
            if !self.collapsed.contains(group) {
                let first_of_group = rows.levels.len();
                for list in lists {
                    self.push_shelved(&mut rows, list, cx);
                }
                // The lists of a group stand one step inside of it.
                for level in rows.levels.iter_mut().skip(first_of_group) {
                    *level += 1;
                }
            }
        }
        rows
    }

    fn push_shelved(&self, rows: &mut Rows, list: &ShelvedList, cx: &App) {
        rows.push(0, Row::Shelved(list.file.clone()));
        if self.expanded_shelves.contains(&list.file) {
            if let Some(problem) = &list.problem {
                rows.push(1, Row::Note(problem.clone().into()));
            }
            self.push_shelved_files(list, rows, cx);
        }
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected?)
    }

    fn shelved_list<'a>(&self, file: &Path, cx: &'a App) -> Option<&'a ShelvedList> {
        self.changes
            .read(cx)
            .shelved()
            .iter()
            .find(|list| list.file == file)
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.rows.len() {
            self.selected = Some(index);
            self.marked = [index].into();
            self.anchor = Some(index);
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.map_or(0, |index| index + 1), cx);
        self.follow_selection(window, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.map_or(0, |index| index.saturating_sub(1)), cx);
        self.follow_selection(window, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.select(0, cx);
        self.follow_selection(window, cx);
    }

    fn select_last(&mut self, _: &SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.rows.len().saturating_sub(1), cx);
        self.follow_selection(window, cx);
    }

    fn is_open(&self, row: &Row) -> Option<bool> {
        match row {
            Row::List(id) => Some(!self.collapsed.contains(id)),
            Row::Group(group) => Some(!self.collapsed.contains(*group)),
            Row::Folder { key, .. } | Row::ShelvedFolder { key, .. } => {
                Some(!self.collapsed.contains(&collapse_key(key)))
            }
            Row::File { list, path } => Some(self.expanded.contains(&(list.clone(), path.clone()))),
            Row::Shelved(list) => Some(self.expanded_shelves.contains(list)),
            Row::Hunk { .. } | Row::Note(_) | Row::CommittedFile(..) | Row::ShelvedFile { .. } => {
                None
            }
        }
    }

    pub(crate) fn set_open(&mut self, index: usize, is_open: bool, cx: &mut Context<Self>) {
        match self.rows.get(index).cloned() {
            Some(Row::List(id)) => set_contained(&mut self.collapsed, id, !is_open),
            Some(Row::Group(group)) => {
                set_contained(&mut self.collapsed, group.to_string(), !is_open)
            }
            Some(Row::Folder { key, .. } | Row::ShelvedFolder { key, .. }) => {
                set_contained(&mut self.collapsed, collapse_key(&key), !is_open)
            }
            Some(Row::File { list, path }) => {
                if is_open {
                    self.changes
                        .update(cx, |changes, cx| changes.load_lines(&path, cx));
                }
                set_contained(&mut self.expanded, (list, path), is_open);
            }
            Some(Row::Shelved(list)) => {
                set_contained(&mut self.expanded_shelves, list, is_open);
            }
            _ => {}
        }
        self.rebuild_rows(cx);
    }

    fn expand_selected(&mut self, _: &ExpandSelected, _: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        match self.rows.get(index).and_then(|row| self.is_open(row)) {
            Some(false) => self.set_open(index, true, cx),
            _ => self.select(index + 1, cx),
        }
    }

    fn collapse_selected(&mut self, _: &CollapseSelected, _: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        if self.rows.get(index).and_then(|row| self.is_open(row)) == Some(true) {
            self.set_open(index, false, cx);
            return;
        }
        let Some(own_level) = self.levels.get(index).copied() else {
            return;
        };
        let parent = self
            .levels
            .iter()
            .take(index)
            .rposition(|level| *level < own_level);
        if let Some(parent) = parent {
            self.select(parent, cx);
        }
    }

    // Ticks

    fn files_of_group<'a>(&self, row: &Row, cx: &'a App) -> Vec<&'a ChangedFile> {
        let changes = self.changes.read(cx);
        match row {
            Row::List(id) => changes.files_in(id).collect(),
            Row::Group(UNVERSIONED) => changes.unversioned().collect(),
            Row::Folder { key, .. } => self
                .files_of_groups
                .get(key)
                .into_iter()
                .flatten()
                .filter_map(|path| changes.file(path))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// `None` for a row without a checkbox.
    pub(crate) fn tick_of(&self, row: &Row, cx: &App) -> Option<ToggleState> {
        let changes = self.changes.read(cx);
        match row {
            Row::List(_) | Row::Folder { .. } | Row::Group(UNVERSIONED) => {
                let list = list_of_group(row);
                let files = self.files_of_group(row, cx);
                (!files.is_empty()).then(|| {
                    joined_state(
                        files
                            .into_iter()
                            .map(|file| changes.tick_of(&file.path, list)),
                    )
                })
            }
            Row::File { list, path } => Some(changes.tick_of(path, list.as_deref())),
            Row::Hunk { path, index, .. } => Some(changes.tick_of_hunk(path, *index)),
            Row::ShelvedFile { list, path } => Some(
                self.ticked_shelved
                    .contains(&(list.clone(), path.clone()))
                    .into(),
            ),
            Row::ShelvedFolder { list, .. } => {
                Some(joined_state(self.shelved_paths(row).into_iter().map(
                    |path| self.ticked_shelved.contains(&(list.clone(), path)).into(),
                )))
            }
            Row::Group(_) | Row::Note(_) | Row::CommittedFile(..) | Row::Shelved(_) => None,
        }
    }

    fn is_tick_fixed(&self, row: &Row, cx: &App) -> bool {
        let changes = self.changes.read(cx);
        match row {
            Row::File { path, .. } | Row::Hunk { path, .. } => changes.is_forced(path),
            Row::List(_) | Row::Folder { .. } => {
                let files = self.files_of_group(row, cx);
                !files.is_empty() && files.iter().all(|file| changes.is_forced(&file.path))
            }
            _ => false,
        }
    }

    pub(crate) fn toggle_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(state) = self.tick_of(&row, cx) else {
            return;
        };
        if self.is_tick_fixed(&row, cx) {
            return;
        }
        self.set_row_ticked(&row, state != ToggleState::Selected, cx);
    }

    fn set_row_ticked(&mut self, row: &Row, is_ticked: bool, cx: &mut Context<Self>) {
        match row {
            Row::ShelvedFile { list, .. } | Row::ShelvedFolder { list, .. } => {
                for path in self.shelved_paths(row) {
                    set_contained(&mut self.ticked_shelved, (list.clone(), path), is_ticked);
                }
                cx.notify();
            }
            Row::Hunk { path, index, .. } => self.changes.update(cx, |changes, cx| {
                changes.set_hunk_ticked(path, *index, is_ticked, cx)
            }),
            Row::File { list, path } => self.changes.update(cx, |changes, cx| {
                changes.set_ticked(path, list.as_deref(), is_ticked, cx)
            }),
            _ => {
                let list = list_of_group(row).map(str::to_string);
                let paths: Vec<String> = self
                    .files_of_group(row, cx)
                    .into_iter()
                    .map(|file| file.path.clone())
                    .collect();
                self.changes.update(cx, |changes, cx| {
                    for path in paths {
                        changes.set_ticked(&path, list.as_deref(), is_ticked, cx);
                    }
                });
            }
        }
    }

    /// Several rows get a tick when one of them has none, as in a JetBrains IDE.
    fn toggle_ticked(&mut self, _: &ToggleTicked, _: &mut Window, cx: &mut Context<Self>) {
        let rows: Vec<(Row, ToggleState)> = self
            .selected_rows()
            .into_iter()
            .filter(|row| !self.is_tick_fixed(row, cx))
            .filter_map(|row| Some((row.clone(), self.tick_of(row, cx)?)))
            .collect();
        let is_ticked = rows
            .iter()
            .any(|(_, state)| *state != ToggleState::Selected);
        for (row, _) in &rows {
            self.set_row_ticked(row, is_ticked, cx);
        }
    }

    // Notices and tasks

    fn show_error(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(Notice {
            is_error: true,
            text: text.into(),
            details: None,
            commit_anyway: None,
        });
        cx.notify();
    }

    fn show_success(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(Notice {
            is_error: false,
            text: text.into(),
            details: None,
            commit_anyway: None,
        });
        cx.notify();
    }

    /// Runs one task at a time and shows how it ended.
    fn run(&mut self, name: &'static str, task: Task<Result<()>>, cx: &mut Context<Self>) {
        self.busy = Some(name);
        self.notice = None;
        cx.notify();
        let live = self.live.clone();
        cx.spawn(async move |_, cx| {
            let result = task.await;
            live.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(()) => cx.notify(),
                    Err(error) => this.show_error(format!("{error:#}"), cx),
                }
            })
            .log_err();
        })
        .detach();
    }

    /// Waits for all of the tasks, and shows the first error.
    fn run_all(
        &mut self,
        name: &'static str,
        tasks: Vec<Task<Result<()>>>,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn(async move |_, _| {
            let mut result = Ok(());
            for task in tasks {
                result = result.and(task.await);
            }
            result
        });
        self.run(name, task, cx);
    }

    // Commit

    pub(crate) fn commit(&mut self, _: &Commit, window: &mut Window, cx: &mut Context<Self>) {
        self.start_commit(AfterCommit::Nothing, window, cx);
    }

    fn commit_and_push(&mut self, _: &CommitAndPush, window: &mut Window, cx: &mut Context<Self>) {
        self.start_commit(AfterCommit::Push, window, cx);
    }

    pub(crate) fn commit_and_rebase(
        &mut self,
        _: &CommitAndRebase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_commit(AfterCommit::Rebase, window, cx);
    }

    fn start_commit(&mut self, next: AfterCommit, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || (next == AfterCommit::Rebase && self.fixup_target(cx).is_none()) {
            return;
        }
        let message = self.message(cx);
        if message.trim().is_empty() {
            self.show_error("Write a commit message first.", cx);
            self.editor.focus_handle(cx).focus(window, cx);
            return;
        }
        let Some(chosen) = self.chosen_for_commit(cx) else {
            return;
        };
        self.check_notes.clear();
        // Git commits the result of a merge as it is, so the checks must not change it.
        let is_unfinished = self.changes.read(cx).operations().next().is_some();
        if self.messages.checks() != CommitChecks::default() && !is_unfinished {
            self.check_before_commit(chosen, next, cx);
        } else {
            self.commit_ticked(next, window, cx);
        }
    }

    fn chosen_for_commit(&mut self, cx: &mut Context<Self>) -> Option<Vec<ChosenChanges>> {
        let mut chosen = self.changes.read(cx).chosen();
        if chosen.is_empty() && self.is_amending() {
            chosen.extend(self.changes.read(cx).active_repository(cx));
        }
        if chosen.is_empty() {
            self.show_error("Tick the changes to commit first.", cx);
            return None;
        }
        Some(chosen)
    }

    /// Commits without any more checks.
    pub(crate) fn commit_ticked(
        &mut self,
        next: AfterCommit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let message = self.message(cx);
        let Some(chosen) = self.chosen_for_commit(cx) else {
            return;
        };
        let fixup_target = (next == AfterCommit::Rebase)
            .then(|| self.fixup_target(cx).cloned())
            .flatten();
        let ready = match (&fixup_target, next) {
            (Some(target), _) => self.check_fixup_target(target, &chosen, cx),
            // The message became another one while the checks ran.
            (None, AfterCommit::Rebase) => return,
            (None, _) => Task::ready(Ok(())),
        };
        let repositories: Vec<Entity<Repository>> = chosen
            .iter()
            .map(|changes| changes.repository.clone())
            .collect();
        let chosen: Vec<_> = chosen
            .into_iter()
            .map(|changes| (changes, self.askpass_delegate(window, cx)))
            .collect();
        let request = CommitRequest {
            message: message.clone(),
            options: CommitOptions {
                amend: self.is_amending(),
                signoff: self.messages.signs_off(),
                allow_empty: false,
                no_verify: self.skip_hooks,
            },
            author: self.author.clone(),
            target: self
                .amend
                .as_ref()
                .and_then(|amend| amend.target.as_ref())
                .map(|target| target.sha.clone()),
        };
        let changes = self.changes.clone();
        let live = self.live.clone();
        self.busy = Some("Committing…");
        self.notice = None;
        cx.notify();
        cx.spawn(async move |_, cx| {
            let result = match ready.await {
                Ok(()) => {
                    changes
                        .update(cx, |changes, cx| changes.commit(chosen, request, cx))
                        .await
                }
                Err(error) => Err(error),
            };
            live.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(report) => {
                        let sha = report
                            .outcomes
                            .first()
                            .map(|(_, outcome)| outcome.sha.clone());
                        this.committed(&message, report, window, cx);
                        let workspace = this.workspace.clone();
                        if let (Some(target), Some(sha)) = (fixup_target, sha) {
                            if let Some(repository) = repositories.into_iter().next() {
                                workspace
                                    .update(cx, |workspace, cx| {
                                        rebase_into_target(
                                            workspace, repository, target.sha, sha, window, cx,
                                        )
                                    })
                                    .log_err();
                            }
                        } else if next == AfterCommit::Push {
                            workspace
                                .update(cx, |workspace, cx| {
                                    push_in_turn(workspace, repositories, window, cx)
                                })
                                .log_err();
                        }
                    }
                    Err(error) if error.to_string().contains(REMOTE_CANCELLED_BY_USER) => {
                        cx.notify()
                    }
                    Err(error) => {
                        let text = format!("{error:#}");
                        let text = text.trim();
                        let first_line = text.lines().next().unwrap_or("The commit failed.");
                        this.notice = Some(Notice {
                            is_error: true,
                            text: format!("Nothing was committed. {first_line}").into(),
                            details: Some(text.to_string()),
                            commit_anyway: None,
                        });
                        if let Some(notice) = &mut this.notice
                            && text.starts_with("The commit in ")
                        {
                            notice.text = first_line.to_string().into();
                        }
                        cx.notify();
                    }
                }
            })
            .log_err();
        })
        .detach();
    }

    fn committed(
        &mut self,
        message: &str,
        report: CommitReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.messages.remember(message);
        self.skip_hooks = false;
        self.author = None;
        self.fixup_target = None;
        let check_notes = std::mem::take(&mut self.check_notes);
        match self.amend.take() {
            Some(amend) => self.set_message(&amend.previous_text, window, cx),
            None => {
                self.set_message("", window, cx);
                self.messages.set_draft(&self.message_list, "");
            }
        }
        self.save_messages_later(cx);

        let has_several = report.outcomes.len() > 1;
        let committed = report
            .outcomes
            .iter()
            .map(|(name, outcome)| {
                let sha = outcome.sha.get(..8).unwrap_or(&outcome.sha);
                if has_several {
                    format!("{sha} in {name}")
                } else {
                    sha.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let problems: Vec<&str> = report
            .outcomes
            .iter()
            .filter_map(|(_, outcome)| outcome.index_problem.as_deref())
            .collect();
        let details = report
            .outcomes
            .iter()
            .map(|(_, outcome)| outcome.output.as_str())
            .chain(problems.iter().copied())
            .chain(check_notes.iter().map(String::as_str))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.notice = Some(Notice {
            is_error: !problems.is_empty(),
            text: if problems.is_empty() {
                format!("Committed {committed}")
            } else {
                format!(
                    "Committed {committed}, but Git's index could not be updated. Committed files \
                     can still look changed."
                )
            }
            .into(),
            details: (!details.is_empty()).then_some(details),
            commit_anyway: None,
        });
        self.rebuild_rows(cx);
    }

    fn askpass_delegate(&self, window: &mut Window, cx: &mut Context<Self>) -> AskPassDelegate {
        let workspace = self.workspace.clone();
        let window = window.window_handle();
        AskPassDelegate::new_with_cancellation(
            &mut cx.to_async(),
            move |prompt, sender, cancellation, cx| {
                window
                    .update(cx, |_, window, cx| {
                        workspace.update(cx, |workspace, cx| {
                            workspace.toggle_modal(window, cx, |window, cx| {
                                AskPassModal::new(
                                    "git commit".into(),
                                    prompt.into(),
                                    sender,
                                    cancellation,
                                    window,
                                    cx,
                                )
                            });
                        })
                    })
                    .log_err();
            },
        )
    }

    fn show_commit_output(
        &mut self,
        _: &ShowCommitOutput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(details) = self
            .notice
            .as_ref()
            .and_then(|notice| notice.details.clone())
        else {
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                open_output("commit", workspace, &details, window, cx)
            })
            .log_err();
    }

    // Changelists

    /// The changelist that an action works on: the selected one, or the one of the selected file.
    fn selected_list(&self) -> Option<String> {
        list_of_row(self.selected_row()?).cloned()
    }

    fn ask_for_name(
        &self,
        title: &'static str,
        button: &'static str,
        text: &str,
        on_confirm: impl FnOnce(&mut Self, String, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                NameModal::open(
                    workspace,
                    title,
                    button,
                    text,
                    move |name, _, cx| {
                        this.update(cx, |this, cx| on_confirm(this, name, cx))
                            .log_err();
                    },
                    window,
                    cx,
                );
            })
            .log_err();
    }

    fn new_changelist(&mut self, _: &NewChangelist, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_for_name(
            "New Changelist",
            "Create",
            "",
            |this, name, cx| {
                let task = this
                    .changes
                    .update(cx, |changes, cx| changes.create_list(name, cx));
                this.run("Writing the changelists…", task, cx);
            },
            window,
            cx,
        );
    }

    fn rename_selected(&mut self, _: &RenameSelected, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected_row().cloned() {
            Some(Row::List(id)) => {
                let Some(name) = self
                    .changes
                    .read(cx)
                    .lists()
                    .list(&id)
                    .map(|list| list.name.clone())
                else {
                    return;
                };
                self.ask_for_name(
                    "Rename Changelist",
                    "Rename",
                    &name.clone(),
                    move |this, new_name, cx| {
                        let changes = this.changes.clone();
                        let task = changes.update(cx, |changes, cx| {
                            changes.rename_list(id.clone(), new_name.clone(), cx)
                        });
                        let has_new_name = changes
                            .read(cx)
                            .lists()
                            .list(&id)
                            .is_some_and(|list| list.name == new_name);
                        if has_new_name {
                            this.messages.rename_draft(&name, &new_name);
                            if this.message_list == name {
                                this.message_list = new_name;
                            }
                            this.save_messages_later(cx);
                        }
                        this.run("Writing the changelists…", task, cx);
                    },
                    window,
                    cx,
                );
            }
            Some(Row::Shelved(file)) => {
                let Some(list) = self.shelved_list(&file, cx).cloned() else {
                    return;
                };
                self.ask_for_name(
                    "Rename Shelved Changes",
                    "Rename",
                    &list.description.clone(),
                    move |this, name, cx| {
                        let task = this
                            .changes
                            .update(cx, |changes, cx| changes.rename_shelved(list, name, cx));
                        this.run("Writing the shelf…", task, cx);
                    },
                    window,
                    cx,
                );
            }
            _ => {}
        }
    }

    /// Works on every selected row of the same kind as the one with the focus.
    fn delete_selected(&mut self, _: &DeleteSelected, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected_row() {
            Some(Row::List(_)) => {
                let ids: Vec<String> = self
                    .selected_rows()
                    .into_iter()
                    .filter_map(|row| match row {
                        Row::List(id) => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                let mut tasks = Vec::new();
                for id in ids {
                    let lists = self.changes.read(cx).lists();
                    if lists.lists().len() > 1
                        && let Some(list) = lists.list(&id)
                    {
                        self.messages.forget_draft(&list.name);
                    }
                    tasks.push(
                        self.changes
                            .update(cx, |changes, cx| changes.delete_list(id, cx)),
                    );
                }
                self.run_all("Writing the changelists…", tasks, cx);
            }
            Some(Row::File { .. } | Row::Folder { .. }) => {
                self.ask_to_delete(&DeleteFiles, window, cx)
            }
            Some(Row::Shelved(_)) => self.delete_selected_shelves(window, cx),
            _ => {}
        }
    }

    fn delete_selected_shelves(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (deleted, others): (Vec<_>, Vec<_>) = self
            .selected_shelves(cx)
            .into_iter()
            .partition(|list| list.is_deleted);
        if !others.is_empty() {
            let tasks = others
                .into_iter()
                .map(|list| {
                    self.changes.update(cx, |changes, cx| {
                        changes.set_shelved_deleted(list, true, cx)
                    })
                })
                .collect();
            self.run_all("Writing the shelf…", tasks, cx);
            return;
        }
        let question = match deleted.as_slice() {
            [] => return,
            [list] => format!("Delete \"{}\" for good?", list.description),
            lists => format!("Delete {} shelved lists for good?", lists.len()),
        };
        let names = match deleted.as_slice() {
            [_] => String::new(),
            lists => format!(
                "\n{}",
                names_of(lists.iter().map(|list| list.description.as_str()))
            ),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            Some(&format!(
                "These changes cannot be restored afterwards.{names}"
            )),
            &["Delete", "Cancel"],
            cx,
        );
        self.run_after(
            answer,
            move |this, cx| {
                let tasks = deleted
                    .into_iter()
                    .map(|list| {
                        this.changes
                            .update(cx, |changes, cx| changes.delete_shelved_for_good(list, cx))
                    })
                    .collect();
                this.run_all("Writing the shelf…", tasks, cx);
            },
            cx,
        );
    }

    /// Goes on when the first button of a question was pressed.
    fn run_after(
        &self,
        answer: futures::channel::oneshot::Receiver<usize>,
        action: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| action(this, cx)).log_err();
            }
        })
        .detach();
    }

    fn set_active_changelist(
        &mut self,
        _: &SetActiveChangelist,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.selected_list() {
            let task = self
                .changes
                .update(cx, |changes, cx| changes.set_active_list(id, cx));
            self.run("Writing the changelists…", task, cx);
        }
    }

    pub(crate) fn move_selected(&mut self, to: String, cx: &mut Context<Self>) {
        let chosen = self.chosen_changes(cx);
        let tasks = self.move_changes(chosen, to, cx);
        if !tasks.is_empty() {
            self.run_all("Writing the changelists…", tasks, cx);
        }
    }

    /// What the selected rows have in changelists.
    fn chosen_changes(&self, cx: &App) -> RowChanges {
        let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut hunks = BTreeSet::new();
        for row in self.selected_rows() {
            match row {
                Row::List(from)
                | Row::Folder {
                    key:
                        GroupKey {
                            list: Some(from), ..
                        },
                    ..
                } => files.entry(from.clone()).or_default().extend(
                    self.files_of_group(row, cx)
                        .into_iter()
                        .map(|file| file.path.clone()),
                ),
                Row::File {
                    list: Some(from),
                    path,
                } => files.entry(from.clone()).or_default().push(path.clone()),
                Row::Hunk {
                    list: Some(_),
                    path,
                    index,
                } => {
                    hunks.insert((path.clone(), *index));
                }
                _ => {}
            }
        }
        RowChanges { files, hunks }
    }

    fn move_changes(
        &mut self,
        chosen: RowChanges,
        to: String,
        cx: &mut Context<Self>,
    ) -> Vec<Task<Result<()>>> {
        let RowChanges {
            mut files,
            mut hunks,
        } = chosen;
        files.remove(&to);
        // A file whose row is selected goes as a whole, so its lines are not moved once more.
        hunks.retain(|(path, _)| !files.values().any(|paths| paths.contains(path)));
        self.changes.update(cx, |changes, cx| {
            let mut tasks = Vec::new();
            for (from, mut paths) in files {
                paths.sort();
                paths.dedup();
                tasks.push(changes.move_files(paths, &from, to.clone(), cx));
            }
            for (path, index) in hunks {
                tasks.push(changes.move_hunk(&path, index, to.clone(), cx));
            }
            tasks
        })
    }

    /// "Move to Another Changelist" where there is no other one yet: the new list takes the files.
    fn move_to_new_changelist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Read now, because the rows can change while the name is typed.
        let chosen = self.chosen_changes(cx);
        self.ask_for_name(
            "New Changelist",
            "Create",
            "",
            move |this, name, cx| {
                let (created, id) = this.changes.update(cx, |changes, cx| {
                    let is_old = changes
                        .lists()
                        .lists()
                        .iter()
                        .map(|list| list.id.clone())
                        .collect::<HashSet<_>>();
                    let created = changes.create_list(name, cx);
                    let id = changes
                        .lists()
                        .lists()
                        .iter()
                        .find(|list| !is_old.contains(&list.id))
                        .map(|list| list.id.clone());
                    (created, id)
                });
                let mut tasks = vec![created];
                // Without one the name was refused, which `created` says.
                if let Some(id) = id {
                    tasks.extend(this.move_changes(chosen, id, cx));
                }
                this.run_all("Writing the changelists…", tasks, cx);
            },
            window,
            cx,
        );
    }

    /// The changelists that the selected changes can go to.
    fn other_lists(&self, cx: &App) -> Vec<(String, String)> {
        let own: HashSet<&String> = self
            .selected_rows()
            .into_iter()
            .filter_map(list_of_row)
            .collect();
        if own.is_empty() {
            return Vec::new();
        }
        self.changes
            .read(cx)
            .lists()
            .lists()
            .iter()
            .filter(|list| own.len() > 1 || !own.contains(&list.id))
            .map(|list| (list.id.clone(), list.name.clone()))
            .collect()
    }

    fn move_to_changelist(
        &mut self,
        _: &MoveToChangelist,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lists = self.other_lists(cx);
        if lists.is_empty() {
            if self.selected_list().is_some() {
                self.move_to_new_changelist(window, cx);
            }
            return;
        }
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            add_lists(menu.header("Move to Changelist"), lists, this)
        });
        let position = self.position_of_selected();
        self.open_menu(menu, position, window, cx);
    }

    // Files

    /// Escape in the tree goes back to the editor, as in the other tool windows.
    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.focus_center_pane(window, cx))
                .log_err();
        });
    }

    fn open_selected(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        match self.rows.get(index).cloned() {
            Some(Row::File { path, .. } | Row::Hunk { path, .. }) => {
                self.show_file(&path, true, window, cx);
            }
            Some(Row::ShelvedFile { .. } | Row::Shelved(_)) => {
                let files = self.selected_shelved_files(cx);
                self.show_shelved(files, window, cx);
            }
            Some(row) => {
                if let Some(is_open) = self.is_open(&row) {
                    self.set_open(index, !is_open, cx);
                }
            }
            None => {}
        }
    }

    /// Shows shelved changes as a patch in a tab that cannot be edited.
    fn show_shelved(
        &mut self,
        files: Vec<ShelvedFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = match files.as_slice() {
            [file] => format!("{} (shelved)", file.path()),
            _ => "Shelved changes".to_string(),
        };
        let text = files
            .iter()
            .map(shelved_text)
            .collect::<Vec<_>>()
            .join("\n");
        let languages = self.project.read(cx).languages().clone();
        self.workspace
            .update(cx, |workspace, cx| {
                let buffer = cx.new(|cx| {
                    let mut buffer = Buffer::local(text, cx);
                    buffer.set_capability(language::Capability::ReadOnly, cx);
                    buffer
                });
                let language = languages.language_for_name("Diff");
                cx.spawn({
                    let buffer = buffer.downgrade();
                    async move |_, cx| {
                        if let Some(language) = language.await.log_err() {
                            buffer
                                .update(cx, |buffer, cx| buffer.set_language(Some(language), cx))
                                .log_err();
                        }
                    }
                })
                .detach();
                let editor = cx.new(|cx| {
                    let mut editor = Editor::for_buffer(buffer, None, window, cx);
                    editor
                        .buffer()
                        .update(cx, |buffer, cx| buffer.set_title(title, cx));
                    editor.set_read_only(true);
                    editor
                });
                workspace.add_item_to_center(Box::new(editor), window, cx);
            })
            .log_err();
    }

    fn rollback(&mut self, _: &Rollback, window: &mut Window, cx: &mut Context<Self>) {
        // Lines are rolled back in the differences.
        let has_lines = self
            .selected_rows()
            .into_iter()
            .any(|row| matches!(row, Row::Hunk { .. }));
        if !has_lines {
            let paths = self.selected_paths(cx);
            self.ask_to_roll_back(paths, window, cx);
        }
    }

    pub(crate) fn ask_to_roll_back(
        &mut self,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changes = self.changes.read(cx);
        // Git has nothing to bring an unversioned file back to.
        let files: Vec<&ChangedFile> = paths
            .iter()
            .filter_map(|path| changes.file(path))
            .filter(|file| !file.is_unversioned())
            .collect();
        if files.is_empty() {
            if !paths.is_empty() {
                self.show_error(
                    "Only changes of files that Git knows can be rolled back.",
                    cx,
                );
            }
            return;
        }
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let names = names_of(files.iter().map(|file| file.repo_path.as_unix_str()));
        let has_new = files.iter().any(|file| file.kind == ChangeKind::Added);
        let detail = format!(
            "The changes since the last commit are lost{}:\n{names}",
            if has_new {
                ", and new files go to the recycle bin"
            } else {
                ""
            }
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            "Roll back these changes?",
            Some(&detail),
            &["Roll Back", "Cancel"],
            cx,
        );
        self.run_after(
            answer,
            move |this, cx| {
                let task = this
                    .changes
                    .update(cx, |changes, cx| changes.discard(&paths, cx));
                this.run("Rolling back…", task, cx);
            },
            cx,
        );
    }

    // Shelf

    pub(crate) fn shelve(&mut self, _: &Shelve, window: &mut Window, cx: &mut Context<Self>) {
        if self.changes.read(cx).chosen().is_empty() {
            self.show_error("Tick the changes to shelve first.", cx);
            return;
        }
        self.ask_to_shelve(None, window, cx);
    }

    /// Shelves these files as a whole, or what is ticked.
    fn ask_to_shelve(
        &mut self,
        paths: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let name = self
            .message(cx)
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .unwrap_or(&self.message_list)
            .to_string();
        self.ask_for_name(
            "Shelve Changes",
            "Shelve",
            &name,
            move |this, name, cx| match paths {
                None => this.shelve_as(name, cx),
                Some(paths) => {
                    let task = this.changes.update(cx, |changes, cx| {
                        let chosen = changes.whole_files(&paths);
                        changes.shelve(chosen, name, cx)
                    });
                    this.run("Shelving…", task, cx);
                }
            },
            window,
            cx,
        );
    }

    /// Takes the name of the active changelist and asks nothing.
    fn shelve_silently(&mut self, _: &ShelveSilently, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.changes.read(cx).chosen().is_empty() {
            self.show_error("Tick the changes to shelve first.", cx);
            return;
        }
        let name = self.changes.read(cx).lists().active().name.clone();
        self.shelve_as(name, cx);
    }

    pub(crate) fn shelve_as(&mut self, name: String, cx: &mut Context<Self>) {
        let task = self.changes.update(cx, |changes, cx| {
            let chosen = changes.chosen();
            changes.shelve(chosen, name, cx)
        });
        self.run("Shelving…", task, cx);
    }

    /// Asks for the changelist first.
    pub(crate) fn unshelve(&mut self, _: &Unshelve, window: &mut Window, cx: &mut Context<Self>) {
        let parts = self.parts_to_unshelve(cx);
        if parts.is_empty() {
            return;
        }
        let mut lists: Vec<_> = self.changes.read(cx).lists().lists().iter().collect();
        lists.sort_by_key(|list| !list.is_active);
        let lists = lists
            .into_iter()
            .map(|list| (list.id.clone(), list.name.clone()))
            .collect();
        let this = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                UnshelveModal::open(
                    workspace,
                    parts,
                    lists,
                    move |request, _, cx| {
                        this.update(cx, |this, cx| this.unshelve_as(request, cx))
                            .log_err();
                    },
                    window,
                    cx,
                );
            })
            .log_err();
    }

    /// The changes go to the changelist that they came from, or to the active one.
    pub(crate) fn unshelve_silently(
        &mut self,
        _: &UnshelveSilently,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parts = self.parts_to_unshelve(cx);
        let Some((first, _)) = parts.first() else {
            return;
        };
        let lists = self.changes.read(cx).lists();
        let has_one_name = parts
            .iter()
            .all(|(list, _)| list.description == first.description);
        let target = lists
            .lists()
            .iter()
            .find(|other| has_one_name && other.name == first.description)
            .unwrap_or_else(|| lists.active())
            .id
            .clone();
        let request = UnshelveRequest {
            parts: parts
                .into_iter()
                .map(|(list, files)| (list.file, files))
                .collect(),
            target: UnshelveTarget::Existing(target),
            is_removed: true,
        };
        self.unshelve_as(request, cx);
    }

    pub(crate) fn unshelve_as(&mut self, request: UnshelveRequest, cx: &mut Context<Self>) {
        let parts: Option<Vec<_>> = request
            .parts
            .iter()
            .map(|(file, files)| Some((self.shelved_list(file, cx)?.clone(), files.clone())))
            .collect();
        let Some(parts) = parts else {
            self.show_error("These changes are not on the shelf any more.", cx);
            return;
        };
        self.ticked_shelved
            .retain(|(list, _)| !request.parts.iter().any(|(file, _)| file == list));
        let changes = self.changes.clone();
        let task = cx.spawn(async move |_, cx| {
            let target = match request.target {
                UnshelveTarget::Existing(id) => id,
                UnshelveTarget::New(name) => {
                    changes
                        .update(cx, |changes, cx| changes.create_list(name.clone(), cx))
                        .await?;
                    changes
                        .read_with(cx, |changes, _| {
                            let lists = changes.lists().lists();
                            lists
                                .iter()
                                .find(|list| list.name == name.trim())
                                .map(|list| list.id.clone())
                        })
                        .context("The new changelist was not created")?
                }
            };
            changes
                .update(cx, |changes, cx| {
                    changes.unshelve_all(parts, Some(target), request.is_removed, cx)
                })
                .await
        });
        self.run("Unshelving…", task, cx);
    }

    fn restore_shelved(&mut self, lists: Vec<ShelvedList>, cx: &mut Context<Self>) {
        let tasks = lists
            .into_iter()
            .map(|list| {
                self.changes.update(cx, |changes, cx| {
                    changes.set_shelved_deleted(list, false, cx)
                })
            })
            .collect();
        self.run_all("Writing the shelf…", tasks, cx);
    }

    // Menus

    fn position_of_selected(&self) -> Point<Pixels> {
        let state = self.scroll_handle.0.borrow();
        let bounds = state.base_handle.bounds();
        let row_height = state
            .last_item_size
            .map_or(px(24.), |size| size.item.height);
        let row = self.selected.unwrap_or(0) as f32;
        let y = bounds.origin.y + state.base_handle.offset().y + row_height * (row + 1.);
        point(
            bounds.origin.x + px(24.),
            y.max(bounds.origin.y).min(bounds.bottom()),
        )
    }

    fn open_menu(
        &mut self,
        menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_handle = menu.focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&focus_handle, cx));
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    this.list_focus_handle.focus(window, cx);
                }
                this.menu = None;
                cx.notify();
            });
        self.menu = Some(OpenMenu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.position_of_selected();
        self.open_menu_of_selected(position, window, cx);
    }

    fn open_menu_of_selected(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        let this = cx.weak_entity();
        let focus_handle = self.list_focus_handle.clone();
        let lists = self.other_lists(cx);
        let rows: Vec<Row> = self.selected_rows().into_iter().cloned().collect();
        let restored: Vec<ShelvedList> = self
            .selected_shelves(cx)
            .into_iter()
            .filter(|list| list.is_deleted || list.is_unshelved)
            .collect();
        let files = self.selected_files(cx);
        let has_conflicts = files.iter().any(|file| file.status.is_conflicted());
        // The order and the texts are those of a JetBrains IDE.
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.context(focus_handle);
            match row {
                Row::List(_)
                | Row::Folder { .. }
                | Row::Group(UNVERSIONED)
                | Row::File { .. }
                | Row::Hunk { .. } => {
                    let menu = if has_conflicts {
                        let this = this.clone();
                        let files = files.clone();
                        menu.action("Resolve Conflicts…", Box::new(ShowConflicts))
                            .entry("Mark as Resolved", None, move |_, cx| {
                                this.update(cx, |this, cx| this.mark_resolved(files.clone(), cx))
                                    .log_err();
                            })
                    } else {
                        menu
                    };
                    add_file_entries(menu, &rows, &files, lists, this)
                }
                Row::Shelved(_) => {
                    let menu = menu
                        .action("Unshelve…", Box::new(Unshelve))
                        .action("Unshelve Silently", Box::new(UnshelveSilently));
                    let menu = if restored.is_empty() {
                        menu
                    } else {
                        menu.entry("Restore", None, move |_, cx| {
                            this.update(cx, |this, cx| this.restore_shelved(restored.clone(), cx))
                                .log_err();
                        })
                    };
                    menu.action("Show Diff", Box::new(Confirm))
                        .action("Create Patch…", Box::new(CreatePatch))
                        .action("Copy as Patch to Clipboard", Box::new(CopyAsPatch))
                        .action("Import Patches…", Box::new(ImportPatches))
                        .separator()
                        .action_disabled_when(rows.len() > 1, "Rename…", Box::new(RenameSelected))
                        .action("Delete…", Box::new(DeleteSelected))
                }
                Row::ShelvedFile { .. } | Row::ShelvedFolder { .. } => menu
                    .action("Unshelve…", Box::new(Unshelve))
                    .action("Unshelve Silently", Box::new(UnshelveSilently))
                    .action_disabled_when(
                        matches!(row, Row::ShelvedFolder { .. }),
                        "Show Diff",
                        Box::new(Confirm),
                    )
                    .action("Create Patch…", Box::new(CreatePatch))
                    .action("Copy as Patch to Clipboard", Box::new(CopyAsPatch)),
                Row::Group(CONFLICTS) => menu.action("Resolve Conflicts…", Box::new(ShowConflicts)),
                Row::Group(LAST_COMMIT) | Row::Note(_) | Row::CommittedFile(..) => {
                    menu.action("New Changelist…", Box::new(NewChangelist))
                }
                Row::Group(_) => menu.action("Import Patches…", Box::new(ImportPatches)),
            }
        });
        self.open_menu(menu, position, window, cx);
    }

    /// The last messages of the project. One of them goes into the message field.
    fn message_history_menu(
        this: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let messages = this
            .read_with(cx, |this, _| this.messages.history().to_vec())
            .log_err()?;
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            if messages.is_empty() {
                return menu.header("No Commit Messages Yet");
            }
            menu = menu.header("Commit Message History");
            for message in messages {
                let this = this.clone();
                let label = shortened(message.lines().next().unwrap_or_default());
                menu = menu.entry(label, None, move |window, cx| {
                    this.update(cx, |this, cx| {
                        this.set_message(&message, window, cx);
                        this.editor.focus_handle(cx).focus(window, cx);
                    })
                    .log_err();
                });
            }
            menu
        }))
    }

    fn show_message_history(
        &mut self,
        _: &ShowMessageHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let button = (self.tab == PanelTab::Commit).then(|| self.message_history_button.clone());
        self.open_menu_of_button(button, Self::message_history_menu, window, cx);
    }

    fn show_commit_options(
        &mut self,
        _: &ShowCommitOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let button = (self.tab == PanelTab::Commit).then(|| self.options_button.clone());
        self.open_menu_of_button(button, Self::options_menu, window, cx);
    }

    /// `button` is `None` in a tab that does not show it. The menu opens at the list then.
    fn open_menu_of_button(
        &mut self,
        button: Option<PopoverMenuHandle<ContextMenu>>,
        build: fn(WeakEntity<Self>, &mut Window, &mut App) -> Option<Entity<ContextMenu>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        // The menu reads this panel, which is being updated right now.
        window.defer(cx, move |window, cx| {
            if let Some(button) = button {
                button.show(window, cx);
                return;
            }
            if let Some(menu) = build(this.clone(), window, cx) {
                this.update(cx, |this, cx| {
                    let bounds = this.scroll_handle.0.borrow().base_handle.bounds();
                    this.open_menu(menu, bounds.origin, window, cx);
                })
                .log_err();
            }
        });
    }

    fn options_menu(
        this: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let (signs_off, skips_hooks, checks, focus_handle) = this
            .read_with(cx, |this, _| {
                (
                    this.messages.signs_off(),
                    this.skip_hooks,
                    this.messages.checks(),
                    this.list_focus_handle.clone(),
                )
            })
            .log_err()?;
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let sign_off = this.clone();
            let skip_hooks = this.clone();
            let entries = [
                (
                    "Reformat Code",
                    checks.reformats,
                    CommitChecks {
                        reformats: !checks.reformats,
                        ..checks
                    },
                ),
                (
                    "Optimize Imports",
                    checks.organizes_imports,
                    CommitChecks {
                        organizes_imports: !checks.organizes_imports,
                        ..checks
                    },
                ),
                (
                    "Check TODO",
                    checks.looks_for_todos,
                    CommitChecks {
                        looks_for_todos: !checks.looks_for_todos,
                        ..checks
                    },
                ),
            ];
            let menu = menu
                .context(focus_handle)
                .header("Git")
                .action("Author…", Box::new(SetAuthor));
            let menu = menu
                .toggleable_entry(
                    "Sign Off",
                    signs_off,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        sign_off
                            .update(cx, |this, cx| {
                                this.messages.set_signs_off(!signs_off);
                                this.save_messages_later(cx);
                                cx.notify();
                            })
                            .log_err();
                    },
                )
                .toggleable_entry(
                    "Skip Hooks This Time",
                    skips_hooks,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        skip_hooks
                            .update(cx, |this, cx| {
                                this.skip_hooks = !skips_hooks;
                                cx.notify();
                            })
                            .log_err();
                    },
                )
                .separator()
                .header("Commit Checks");
            entries.into_iter().fold(menu, |menu, (label, is_on, new)| {
                let this = this.clone();
                menu.toggleable_entry(label, is_on, IconPosition::Start, None, move |_, cx| {
                    this.update(cx, |this, cx| this.set_checks(new, cx))
                        .log_err();
                })
            })
        }))
    }

    pub(crate) fn set_checks(&mut self, checks: CommitChecks, cx: &mut Context<Self>) {
        self.messages.set_checks(checks);
        self.save_messages_later(cx);
        cx.notify();
    }

    // Drawing

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shelved = self
            .changes
            .read(cx)
            .shelved()
            .iter()
            .filter(|list| !list.is_deleted && !list.is_unshelved)
            .count();
        let tab = |id: &'static str, label: &'static str, count: usize, tab: PanelTab| {
            ToolWindowTab::new(id, label)
                .toggle_state(self.tab == tab)
                .when(count > 0, |this| {
                    this.end_slot(
                        Label::new(count.to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_tab(tab, window, cx);
                }))
        };
        ToolWindowHeader::new("commit-tabs")
            .tab(tab(
                "commit-tab",
                "Commit",
                self.changes.read(cx).count(),
                PanelTab::Commit,
            ))
            .tab(tab("shelf-tab", "Shelf", shelved, PanelTab::Shelf))
            .tab(tab(
                "stash-tab",
                "Stash",
                self.stash.read(cx).count(),
                PanelTab::Stash,
            ))
            // Options and Hide, as every tool window has them.
            .action(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.rows.is_empty();
        v_flex()
            .id("commit-list")
            .key_context("CommitList")
            .debug_selector(|| "commit-list".into())
            .track_focus(&self.list_focus_handle)
            .flex_1()
            // Some rows stay in a short window, where the message gives way.
            .min_h(rems(Metrics::get(cx).row_height.rems().0 * 2.))
            .w_full()
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::extend_selection_up))
            .on_action(cx.listener(Self::extend_selection_down))
            .on_action(cx.listener(Self::select_all_rows))
            .on_action(cx.listener(Self::expand_selected))
            .on_action(cx.listener(Self::collapse_selected))
            .on_action(cx.listener(Self::toggle_ticked))
            .on_action(cx.listener(Self::open_selected))
            .on_action(cx.listener(Self::open_selected_file))
            .on_action(cx.listener(Self::commit_selected))
            .on_action(cx.listener(Self::add_selected))
            .on_action(cx.listener(Self::ask_to_delete))
            .on_action(cx.listener(Self::create_patch))
            .on_action(cx.listener(Self::copy_as_patch))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(Self::unshelve_silently))
            .on_action(cx.listener(Self::open_context_menu))
            .on_action(cx.listener(Self::rename_selected))
            .on_action(cx.listener(Self::delete_selected))
            .on_action(cx.listener(Self::set_active_changelist))
            .on_action(cx.listener(Self::move_to_changelist))
            .on_action(cx.listener(Self::rollback))
            .on_action(cx.listener(Self::unshelve))
            .when(is_empty, |this| {
                this.child(
                    div().px(Metrics::get(cx).header_inset.rems()).py_2().child(
                        Label::new(match self.tab {
                            PanelTab::Commit => "There are no changes.",
                            PanelTab::Shelf => {
                                "The shelf is empty. Tick changes in the Commit tab and shelve them."
                            }
                            PanelTab::Stash => "",
                        })
                        .color(Color::Muted),
                    ),
                )
            })
            .child(
                uniform_list(
                    "commit-rows",
                    self.rows.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        range
                            .filter_map(|index| this.render_row(index, window, cx))
                            .collect()
                    }),
                )
                .track_scroll(&self.scroll_handle)
                .size_full(),
            )
    }

    fn render_row(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let row = self.rows.get(index)?;
        let is_selected = self.is_selected(index);
        let is_focused = self.selected == Some(index) && self.list_focus_handle.is_focused(window);
        let level = self.levels.get(index).copied().unwrap_or_default() as f32;
        let colors = cx.theme().colors();
        let (hover, selection) = (colors.element_hover, colors.element_selected);
        let metrics = Metrics::get(cx);
        // The disclosure has its icon that far inside of it.
        let left = metrics.tree_inset.rems().0 - rems_from_px(4_f32).0
            + level * metrics.tree_indent.rems().0;

        let disclosure = match self.is_open(row) {
            Some(is_open) => Disclosure::new(("commit-row-disclosure", index), is_open)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.set_open(index, !is_open, cx);
                }))
                .into_any_element(),
            None => div().w(rems_from_px(20_f32)).into_any_element(),
        };
        // An empty changelist keeps a box, so that its name is in line with the others.
        let is_empty_list = matches!(row, Row::List(_)) && self.files_of_group(row, cx).is_empty();
        let state = self
            .tick_of(row, cx)
            .or_else(|| is_empty_list.then_some(ToggleState::Unselected));
        let checkbox = state.map(|state| {
            Checkbox::new(("commit-row-checkbox", index), state)
                .disabled(is_empty_list || self.is_tick_fixed(row, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_row(index, cx);
                }))
        });

        Some(
            h_flex()
                .id(("commit-row", index))
                .w_full()
                .h(metrics.row_height.rems())
                .pl(rems(left))
                .pr_2()
                .gap(metrics.row_icon_gap.rems())
                .when(is_selected, |this| this.bg(selection))
                .when(!is_selected, |this| this.hover(|style| style.bg(hover)))
                .border_1()
                .border_color(if is_focused {
                    focus_ring_color(cx)
                } else {
                    gpui::transparent_black()
                })
                .child(disclosure)
                .children(checkbox)
                .child(self.render_row_content(row, cx))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.list_focus_handle.focus(window, cx);
                    let modifiers = event.modifiers();
                    if modifiers.shift {
                        this.extend_selection_to(index, cx);
                        return;
                    }
                    if modifiers.secondary(cx) {
                        this.toggle_selection_of(index, cx);
                        return;
                    }
                    this.select(index, cx);
                    if event.click_count() > 1 {
                        this.open_selected(&Confirm, window, cx);
                    } else {
                        this.follow_selection(window, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        // The menu is about all selected rows when this is one of them.
                        if !this.is_selected(index) {
                            this.select(index, cx);
                        }
                        this.open_menu_of_selected(event.position, window, cx);
                    }),
                )
                .into_any_element(),
        )
    }

    fn render_row_content(&self, row: &Row, cx: &App) -> AnyElement {
        let changes = self.changes.read(cx);
        let icon_gap = Metrics::get(cx).row_icon_gap.rems();
        let title = |text: SharedString, count: usize| {
            h_flex()
                .min_w_0()
                .gap_2()
                .child(Label::new(text).truncate())
                .child(
                    Label::new(match count {
                        1 => "1 file".to_string(),
                        count => format!("{count} files"),
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
        };
        match row {
            Row::List(id) => {
                let Some(list) = changes.lists().list(id) else {
                    return div().into_any_element();
                };
                let count = self
                    .files_of_group(row, cx)
                    .into_iter()
                    .filter(|file| !file.status.is_conflicted())
                    .count();
                title(list.name.clone().into(), count)
                    .when(
                        list.is_active && changes.lists().lists().len() > 1,
                        |this| {
                            this.child(
                                Label::new("Active")
                                    .size(LabelSize::Small)
                                    .color(Color::Accent),
                            )
                        },
                    )
                    .into_any_element()
            }
            Row::Group(CONFLICTS) => {
                let count = changes.conflicted().count();
                title("Merge Conflicts".into(), count)
                    .child(
                        Button::new("resolve-conflicts", "Resolve")
                            .label_size(LabelSize::Small)
                            .color(Color::Accent)
                            .tab_index(0isize)
                            .on_click(|_, window, cx| {
                                cx.stop_propagation();
                                window.dispatch_action(Box::new(ShowConflicts), cx);
                            }),
                    )
                    .into_any_element()
            }
            Row::Group(group) => {
                let shelved = changes.shelved().iter();
                let (text, count) = match *group {
                    UNVERSIONED => ("Unversioned Files", changes.unversioned().count()),
                    LAST_COMMIT => (
                        "In the Last Commit",
                        self.amend.as_ref().map_or(0, |amend| amend.files.len()),
                    ),
                    SHELVED_BEFORE => (
                        "Already Unshelved",
                        shelved
                            .filter(|list| list.is_unshelved && !list.is_deleted)
                            .map(|list| list.files.len())
                            .sum(),
                    ),
                    _ => (
                        "Recently Deleted",
                        shelved
                            .filter(|list| list.is_deleted)
                            .map(|list| list.files.len())
                            .sum(),
                    ),
                };
                title(text.into(), count).into_any_element()
            }
            Row::Folder { key, name } | Row::ShelvedFolder { key, name, .. } => h_flex()
                .min_w_0()
                .gap(icon_gap)
                .child(
                    Icon::new(match key.kind {
                        GroupKind::Repository => IconName::GitBranch,
                        GroupKind::Module => IconName::Box,
                        GroupKind::Folder => IconName::Folder,
                    })
                    .size(IconSize::Small)
                    .color(Color::Muted),
                )
                .child(title(
                    name.clone(),
                    self.files_of_groups.get(key).map_or(0, Vec::len),
                ))
                .into_any_element(),
            Row::File { path, .. } => {
                let Some(file) = changes.file(path) else {
                    return div().into_any_element();
                };
                let grouping = self.messages.grouping();
                let folder = file
                    .repo_path
                    .parent()
                    .map(|folder| folder.as_unix_str().to_string())
                    .filter(|folder| !folder.is_empty() && !grouping.by_folder);
                let folder = if changes.has_several_repositories(cx) && !grouping.by_repository {
                    let name = file.repository.read(cx).display_name();
                    Some(match folder {
                        Some(folder) => format!("{name}/{folder}"),
                        None => name.to_string(),
                    })
                } else {
                    folder
                };
                render_file(
                    file.repo_path.as_std_path(),
                    folder,
                    file_status_label_color(Some(file.status)),
                    icon_gap,
                    cx,
                )
                .when(file.status.is_conflicted(), |this| {
                    this.child(
                        Label::new("Conflict")
                            .size(LabelSize::Small)
                            .color(Color::Conflict),
                    )
                })
                .into_any_element()
            }
            Row::Hunk { path, index, .. } => {
                let hunk = changes.hunks(path).and_then(|hunks| {
                    let hunk = hunks.hunks.get(*index)?;
                    let text = if hunk.new_text.trim_ascii().is_empty() {
                        hunks.old_text(hunk)
                    } else {
                        hunk.new_text.clone()
                    };
                    Some((hunk.clone(), text))
                });
                let Some((hunk, text)) = hunk else {
                    return div().into_any_element();
                };
                let color = if hunk.old.is_empty() {
                    Color::Created
                } else if hunk.new.is_empty() {
                    Color::Deleted
                } else {
                    Color::Modified
                };
                h_flex()
                    .min_w_0()
                    .gap_2()
                    .child(
                        Label::new(lines_label(&hunk.new))
                            .size(LabelSize::Small)
                            .color(color)
                            .flex_none(),
                    )
                    .child(
                        Label::new(first_line(&text))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .buffer_font(cx)
                            .truncate(),
                    )
                    .into_any_element()
            }
            Row::Note(text) => Label::new(text.clone())
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate()
                .into_any_element(),
            Row::CommittedFile(status, path) => {
                let code = match status {
                    'A' => StatusCode::Added,
                    'D' => StatusCode::Deleted,
                    _ => StatusCode::Modified,
                };
                render_file(
                    path.as_std_path(),
                    path.parent()
                        .map(|folder| folder.as_unix_str().to_string())
                        .filter(|folder| !folder.is_empty()),
                    file_status_label_color(Some(FileStatus::index(code))),
                    icon_gap,
                    cx,
                )
                .into_any_element()
            }
            Row::Shelved(file) => {
                let Some(list) = self.shelved_list(file, cx) else {
                    return div().into_any_element();
                };
                title(list.description.clone().into(), list.files.len())
                    .when(list.problem.is_some(), |this| {
                        this.child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        )
                    })
                    .into_any_element()
            }
            Row::ShelvedFile { list, path } => {
                let Some(file) = self
                    .shelved_list(list, cx)
                    .and_then(|list| list.files.iter().find(|file| file.path() == path))
                else {
                    return div().into_any_element();
                };
                let path = Path::new(path);
                let color = match file.kind() {
                    PatchKind::Added => Color::Created,
                    PatchKind::Deleted => Color::Disabled,
                    PatchKind::Modified => Color::Modified,
                };
                render_file(
                    path,
                    path.parent()
                        .map(|folder| folder.to_string_lossy().replace('\\', "/"))
                        .filter(|folder| {
                            !folder.is_empty() && !self.messages.shelf_grouping().by_folder
                        }),
                    color,
                    icon_gap,
                    cx,
                )
                .into_any_element()
            }
        }
    }

    fn render_operations(&self, cx: &App) -> Vec<AnyElement> {
        let changes = self.changes.read(cx);
        changes
            .operations()
            .map(|(id, operation)| {
                let name = changes
                    .has_several_repositories(cx)
                    .then(|| {
                        let repository = self.project.read(cx).repositories(cx).get(&id)?;
                        Some(format!(" in {}", repository.read(cx).display_name()))
                    })
                    .flatten()
                    .unwrap_or_default();
                div()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_1p5()
                    .bg(tonal_fill(cx.theme().status().warning_background, cx))
                    .child(
                        Label::new(format!(
                            "A {}{name} is not finished. Git commits all changes together then.",
                            operation.name()
                        ))
                        .size(LabelSize::Small),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.notice.as_ref()?;
        let status = cx.theme().status();
        let (icon, color, background) = if notice.is_error {
            (IconName::XCircle, Color::Error, status.error_background)
        } else {
            (IconName::Check, Color::Success, status.success_background)
        };
        let has_details = notice.details.is_some();
        let commit_anyway = notice.commit_anyway;
        // Beside the text the buttons would leave it a few words in each line.
        let buttons = (has_details || commit_anyway.is_some()).then(|| {
            h_flex()
                .flex_wrap()
                .justify_end()
                .gap_1p5()
                .when_some(commit_anyway, |this, next| {
                    this.child(
                        Button::new("commit-anyway", "Commit Anyway")
                            .label_size(LabelSize::Small)
                            .tab_index(0isize)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.commit_ticked(next, window, cx)
                            })),
                    )
                })
                .when(has_details, |this| {
                    this.child(
                        Button::new("commit-details", "Show Output")
                            .label_size(LabelSize::Small)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_commit_output(&ShowCommitOutput, window, cx)
                            })),
                    )
                })
        });
        let text = h_flex()
            .items_start()
            .gap_1p5()
            .child(Icon::new(icon).size(IconSize::Small).color(color))
            .child(
                div()
                    .id("commit-notice-text")
                    .flex_1()
                    .min_w_0()
                    .max_h(rems(10.))
                    .overflow_y_scroll()
                    .child(Label::new(notice.text.clone()).size(LabelSize::Small)),
            )
            .child(
                IconButton::new("commit-notice-close", IconName::Close)
                    .icon_size(IconSize::Small)
                    .aria_label("Close")
                    .tab_index(0isize)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.notice = None;
                        cx.notify();
                    })),
            );
        Some(
            v_flex()
                .id("commit-notice")
                .flex_none()
                .px(Metrics::get(cx).header_inset.rems())
                .py_1p5()
                .gap_1()
                .bg(tonal_fill(background, cx))
                .child(text)
                .children(buttons)
                .into_any_element(),
        )
    }

    fn render_message(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.editor.focus_handle(cx).is_focused(window);
        let is_busy = self.busy.is_some();
        let metrics = Metrics::get(cx);
        let this = cx.weak_entity();
        let history = {
            let this = this.clone();
            PopoverMenu::new("commit-history-menu")
                .trigger_with_tooltip(
                    ToolWindowHeader::button("commit-history", IconName::HistoryRerun)
                        .aria_label("Commit Message History")
                        .tab_index(0isize),
                    Tooltip::text("Commit Message History"),
                )
                .menu(move |window, cx| Self::message_history_menu(this.clone(), window, cx))
                .with_handle(self.message_history_button.clone())
                .anchor(Anchor::BottomRight)
        };
        let amended = self.can_choose_amended().then(|| {
            let this = this.clone();
            PopoverMenu::new("amended-commit-menu")
                .trigger_with_tooltip(
                    Button::new("amended-commit", self.amended_label())
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        ),
                    Tooltip::text("Choose the commit to amend"),
                )
                .menu(move |window, cx| Self::amended_commit_menu(this.clone(), window, cx))
                .anchor(Anchor::BottomLeft)
        });
        let author = self.author.as_ref().map(|(name, _)| {
            h_flex()
                .gap_0p5()
                .child(
                    Label::new(format!("By {name}"))
                        .size(LabelSize::Small)
                        .color(Color::Accent)
                        .truncate(),
                )
                .child(
                    IconButton::new("remove-author", IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .aria_label("Remove the author")
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.author = None;
                            cx.notify();
                        })),
                )
        });
        let options = PopoverMenu::new("commit-options-menu")
            .trigger_with_tooltip(
                ToolWindowHeader::button("commit-options", IconName::Settings)
                    .aria_label("Commit Options")
                    .tab_index(0isize),
                Tooltip::text("Commit Options"),
            )
            .menu(move |window, cx| Self::options_menu(this.clone(), window, cx))
            .with_handle(self.options_button.clone())
            .anchor(Anchor::BottomRight);

        v_flex()
            .min_h_0()
            .px(metrics.commit_message_inset_x.rems())
            .py(metrics.commit_message_inset_y.rems())
            .gap(metrics.commit_message_inset_y.rems())
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1()
                            .child(
                                Checkbox::new("commit-amend", self.amend.is_some().into())
                                    .label("Amend")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_amend(&ToggleAmend, window, cx)
                                    })),
                            )
                            .children(amended),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .children(author)
                            .when(self.messages.signs_off(), |this| {
                                this.child(
                                    Label::new("Signed off")
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            })
                            .when(self.skip_hooks, |this| {
                                this.child(
                                    Label::new("Without hooks")
                                        .size(LabelSize::Small)
                                        .color(Color::Warning),
                                )
                            })
                            .child(history)
                            .child(options),
                    ),
            )
            .child(
                field_shape(
                    div()
                        // A grid gives the editor the height of the field, which can be less than
                        // its text needs. The editor scrolls then.
                        .grid()
                        .grid_rows(1)
                        .grid_cols(1)
                        .min_h(rems(2.25))
                        .overflow_hidden()
                        .px(metrics.control_inset.rems())
                        .py(metrics.commit_message_inset_y.rems()),
                    is_focused,
                    cx,
                )
                .debug_selector(|| "commit-message".into())
                .key_context("CommitMessage")
                .child(self.editor.clone()),
            )
            .child(
                h_flex()
                    .debug_selector(|| "commit-buttons".into())
                    .flex_none()
                    .flex_wrap()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new(
                            "commit",
                            if self.is_amending() {
                                "Amend Commit"
                            } else {
                                "Commit"
                            },
                        )
                        .for_dialog()
                        .style(ButtonStyle::Filled)
                        .disabled(is_busy)
                        .loading(self.busy == Some("Committing…"))
                        .tab_index(0isize)
                        .tooltip(|_, cx| {
                            Tooltip::for_action("Commit the ticked changes", &Commit, cx)
                        })
                        .on_click(
                            cx.listener(|this, _, window, cx| this.commit(&Commit, window, cx)),
                        ),
                    )
                    .child(
                        Button::new("commit-and-push", "Commit and Push…")
                            .for_dialog()
                            .disabled(is_busy)
                            .tab_index(0isize)
                            .tooltip(|_, cx| {
                                Tooltip::for_action(
                                    "Commit the ticked changes and push the branch",
                                    &CommitAndPush,
                                    cx,
                                )
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_and_push(&CommitAndPush, window, cx)
                            })),
                    )
                    .children(self.fixup_target(cx).map(|target| {
                        let subject = shortened(&target.subject);
                        Button::new("commit-and-rebase", "Commit and Rebase…")
                            .for_dialog()
                            .disabled(is_busy)
                            .tab_index(0isize)
                            .tooltip(move |_, cx| {
                                Tooltip::with_meta(
                                    "Commit the ticked changes and put them into the commit that \
                                     they fix",
                                    Some(&CommitAndRebase),
                                    subject.clone(),
                                    cx,
                                )
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_and_rebase(&CommitAndRebase, window, cx)
                            }))
                    }))
                    .children(
                        self.busy.map(|busy| {
                            Label::new(busy).size(LabelSize::Small).color(Color::Muted)
                        }),
                    ),
            )
    }

    fn render_shelf_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        h_flex()
            .flex_none()
            .px(metrics.commit_message_inset_x.rems())
            .py(metrics.commit_message_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                Button::new("unshelve", "Unshelve…")
                    .for_dialog()
                    .style(ButtonStyle::Filled)
                    // Without rows the shelf holds nothing to put back.
                    .disabled(self.busy.is_some() || self.rows.is_empty())
                    .tab_index(0isize)
                    .tooltip(|_, cx| {
                        Tooltip::for_action(
                            "Put the ticked files, or all of the selected list, back",
                            &Unshelve,
                            cx,
                        )
                    })
                    .on_click(
                        cx.listener(|this, _, window, cx| this.unshelve(&Unshelve, window, cx)),
                    ),
            )
            .children(
                self.busy
                    .map(|busy| Label::new(busy).size(LabelSize::Small).color(Color::Muted)),
            )
    }
}

fn set_contained<T: Eq + std::hash::Hash>(set: &mut HashSet<T>, item: T, is_contained: bool) {
    if is_contained {
        set.insert(item);
    } else {
        set.remove(&item);
    }
}

/// The changelist that a row is, or is in.
fn list_of_row(row: &Row) -> Option<&String> {
    match row {
        Row::List(id) => Some(id),
        Row::File { list, .. } | Row::Hunk { list, .. } => list.as_ref(),
        Row::Folder { key, .. } => key.list.as_ref(),
        _ => None,
    }
}

/// The list whose ticks a row with several files is about.
fn list_of_group(row: &Row) -> Option<&str> {
    match row {
        Row::List(id) => Some(id),
        Row::Folder { key, .. } => key.list.as_deref(),
        _ => None,
    }
}

/// The names for a question, one in each line.
fn names_of<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    let mut text = names
        .iter()
        .take(MAXIMUM_NAMES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if names.len() > MAXIMUM_NAMES {
        text.push_str(&format!("\nand {} more", names.len() - MAXIMUM_NAMES));
    }
    text
}

fn add_file_entries(
    menu: ContextMenu,
    rows: &[Row],
    files: &[ChangedFile],
    lists: Vec<(String, String)>,
    this: WeakEntity<CommitPanel>,
) -> ContextMenu {
    let is_list = rows.iter().all(|row| matches!(row, Row::List(_)));
    let is_hunk = rows.iter().any(|row| matches!(row, Row::Hunk { .. }));
    let is_empty = files.is_empty();
    let is_unversioned = !is_empty && files.iter().all(ChangedFile::is_unversioned);
    let has_unversioned = files.iter().any(ChangedFile::is_unversioned);
    let is_deleted = files.iter().all(|file| file.status.is_deleted());
    let has_files = rows.iter().any(|row| matches!(row, Row::File { .. }));
    let single = match files {
        [file] if !is_list => Some(file),
        _ => None,
    };

    let menu = menu.action_disabled_when(
        is_empty,
        if files.len() == 1 {
            "Commit File…"
        } else {
            "Commit Files…"
        },
        Box::new(CommitSelected),
    );
    let menu = if is_unversioned {
        menu
    } else {
        menu.action_disabled_when(is_empty || is_hunk, "Rollback…", Box::new(Rollback))
    };
    let menu = if is_unversioned {
        menu
    } else {
        add_move(menu, lists, this.clone())
    };
    let menu = match single {
        Some(file) => add_copy_path(
            menu.action("Show Diff", Box::new(Confirm))
                .action_disabled_when(is_deleted, "Jump to Source", Box::new(OpenSelectedFile)),
            std::slice::from_ref(file),
        ),
        None if rows.len() > 1 && has_files => {
            add_copy_path(menu.action("Show Diff", Box::new(Confirm)), files)
        }
        None => menu,
    }
    .separator()
    .action_disabled_when(is_empty || is_deleted, "Delete…", Box::new(DeleteFiles));
    let menu = if has_unversioned {
        let to_gitignore = this.clone();
        let to_exclude = this.clone();
        menu.action("Add to VCS", Box::new(AddToGit))
            .submenu("Git Ignore", move |menu, _, _| {
                let to_gitignore = to_gitignore.clone();
                let to_exclude = to_exclude.clone();
                menu.entry("Add to .gitignore…", None, move |window, cx| {
                    to_gitignore
                        .update(cx, |this, cx| {
                            this.ask_to_ignore(IgnoreFile::Gitignore, window, cx)
                        })
                        .log_err();
                })
                .entry("Add to .git/info/exclude…", None, move |window, cx| {
                    to_exclude
                        .update(cx, |this, cx| {
                            this.ask_to_ignore(IgnoreFile::Exclude, window, cx)
                        })
                        .log_err();
                })
            })
    } else {
        menu
    };
    let menu = menu
        .separator()
        .action("New Changelist…", Box::new(NewChangelist));
    let menu = if is_list {
        let has_several = rows.len() > 1;
        menu.action_disabled_when(has_several, "Edit Changelist…", Box::new(RenameSelected))
            .action(
                if has_several {
                    "Delete Changelists"
                } else {
                    "Delete Changelist"
                },
                Box::new(DeleteSelected),
            )
            .action_disabled_when(
                has_several,
                "Set Active Changelist",
                Box::new(SetActiveChangelist),
            )
    } else {
        menu
    };
    let menu = menu
        .action_disabled_when(
            is_empty,
            "Create Patch from Local Changes…",
            Box::new(CreatePatch),
        )
        .action_disabled_when(
            is_empty,
            "Copy as Patch to Clipboard",
            Box::new(CopyAsPatch),
        );
    let menu = if is_hunk {
        menu.action("Shelve Ticked Changes…", Box::new(Shelve))
    } else {
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        menu.item(
            ui::ContextMenuEntry::new("Shelve Changes…")
                .disabled(is_empty)
                .handler(move |window, cx| {
                    this.update(cx, |this, cx| {
                        this.ask_to_shelve(Some(paths.clone()), window, cx)
                    })
                    .log_err();
                }),
        )
    };
    let menu = menu.separator().action("Refresh", Box::new(RefreshChanges));
    match single {
        Some(file) if !file.is_unversioned() => menu
            .separator()
            .action("Show History", Box::new(ShowHistory)),
        _ => menu,
    }
}

fn add_lists(
    menu: ContextMenu,
    lists: Vec<(String, String)>,
    panel: WeakEntity<CommitPanel>,
) -> ContextMenu {
    lists.into_iter().fold(menu, |menu, (id, name)| {
        let panel = panel.clone();
        menu.entry(name, None, move |_, cx| {
            panel
                .update(cx, |panel, cx| panel.move_selected(id.clone(), cx))
                .log_err();
        })
    })
}

fn add_move(
    menu: ContextMenu,
    lists: Vec<(String, String)>,
    panel: WeakEntity<CommitPanel>,
) -> ContextMenu {
    if lists.is_empty() {
        return menu;
    }
    menu.submenu("Move to Another Changelist…", move |menu, _, _| {
        add_lists(menu, lists.clone(), panel.clone())
    })
}

fn render_file(path: &Path, folder: Option<String>, color: Color, icon_gap: Rems, cx: &App) -> Div {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let full_name = SharedString::from(name.clone());
    h_flex()
        .flex_1()
        .min_w_0()
        .gap(icon_gap)
        .children(FileIcons::get_icon(path, cx).map(|icon| {
            div().flex_none().child(
                Icon::from_path(icon)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
        }))
        // A name that is too long loses its middle, so that its end stays readable.
        .child(
            div()
                .id("file-name")
                .min_w_0()
                .tooltip(Tooltip::text(full_name))
                .child(Label::new(name).color(color).truncate_middle()),
        )
        // The folder takes what the name leaves, and so gives way first.
        .children(folder.map(|folder| {
            div().flex_1().min_w_0().child(
                Label::new(folder)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate_start(),
            )
        }))
}

fn lines_label(lines: &Range<usize>) -> String {
    match lines.len() {
        0 => format!("Line {}", lines.start.max(1)),
        1 => format!("Line {}", lines.start + 1),
        _ => format!("Lines {}-{}", lines.start + 1, lines.end),
    }
}

fn first_line(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("(empty lines)");
    shortened(line)
}

fn shortened(line: &str) -> String {
    match line.char_indices().nth(MAXIMUM_MENU_LINE) {
        Some((end, _)) => format!("{}…", line.get(..end).unwrap_or(line)),
        None => line.to_string(),
    }
}

fn shelved_text(file: &ShelvedFile) -> String {
    match file {
        ShelvedFile::Text(file) => patch::write(std::slice::from_ref(file)),
        ShelvedFile::Binary(_) => format!(
            "{}: {} binary file\n",
            file.path(),
            match file.kind() {
                PatchKind::Added => "new",
                PatchKind::Deleted => "deleted",
                PatchKind::Modified => "changed",
            }
        ),
    }
}

impl EventEmitter<PanelEvent> for CommitPanel {}

impl Focusable for CommitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for CommitPanel {
    fn persistent_name() -> &'static str {
        "CommitPanel"
    }

    fn panel_key() -> &'static str {
        "CommitPanel"
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        self.focus_handle_of_tab(cx)
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        CommitWindowSettings::get(cx).dock
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.git_panel.get_or_insert_default().dock = Some(position.into());
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        CommitWindowSettings::get(cx).default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        (self.enabled(cx) && CommitWindowSettings::get(cx).has_button)
            .then_some(IconName::GitCommit)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Commit")
    }

    fn icon_label(&self, _: &Window, cx: &App) -> Option<String> {
        let count = self.changes.read(cx).count();
        (CommitWindowSettings::get(cx).has_count_badge && count > 0).then(|| count.to_string())
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, cx: &App) -> bool {
        self.enabled(cx) && CommitWindowSettings::get(cx).starts_open
    }

    fn activation_priority(&self) -> u32 {
        4
    }

    fn enabled(&self, cx: &App) -> bool {
        uses_commit_window(self.project.read(cx), cx)
    }

    fn hide_button_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.git_panel.get_or_insert_default().button = Some(false);
        }))
    }
}

impl Render for CommitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_repository = !self.project.read(cx).repositories(cx).is_empty();
        let base = v_flex()
            .id("commit-panel")
            .debug_selector(|| "commit-panel".into())
            .key_context("CommitPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().colors().panel_background);
        if !has_repository {
            return base.child(
                v_flex()
                    .track_focus(&self.list_focus_handle)
                    .px(Metrics::get(cx).dialog_inset_x.rems())
                    .py(Metrics::get(cx).dialog_inset_y.rems())
                    .gap(Metrics::get(cx).dialog_button_gap.rems())
                    .items_start()
                    .child(Label::new("This project has no Git repository.").color(Color::Muted))
                    .child(
                        Button::new("commit-init", "Initialize Repository")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(git::Init), cx)
                            }),
                    ),
            );
        }

        if self.tab == PanelTab::Stash {
            return self.render_stash_tab(base, cx);
        }

        base.on_action(cx.listener(Self::commit))
            .on_action(cx.listener(Self::commit_and_push))
            .on_action(cx.listener(Self::commit_and_rebase))
            .on_action(cx.listener(Self::toggle_amend))
            .on_action(cx.listener(Self::new_changelist))
            .on_action(cx.listener(Self::shelve))
            .on_action(cx.listener(Self::shelve_silently))
            .on_action(cx.listener(Self::refresh_changes))
            .on_action(cx.listener(Self::expand_all))
            .on_action(cx.listener(Self::collapse_all))
            .on_action(cx.listener(Self::show_view_options))
            .on_action(cx.listener(Self::apply_patch))
            .on_action(cx.listener(Self::apply_patch_from_clipboard))
            .on_action(cx.listener(Self::import_patches))
            .on_action(cx.listener(Self::ask_for_author))
            .on_action(cx.listener(Self::show_message_history))
            .on_action(cx.listener(Self::show_commit_options))
            .on_action(cx.listener(Self::show_commit_output))
            .on_action(cx.listener(|this, _: &ShowCommitTab, window, cx| {
                this.set_tab(PanelTab::Commit, cx);
                this.list_focus_handle.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowShelfTab, window, cx| {
                this.set_tab(PanelTab::Shelf, cx);
                this.list_focus_handle.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowStashTab, window, cx| {
                this.show_tab(PanelTab::Stash, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusChanges, window, cx| {
                this.list_focus_handle.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::FocusMessage, window, cx| {
                this.set_tab(PanelTab::Commit, cx);
                this.editor.focus_handle(cx).focus(window, cx);
            }))
            .child(self.render_tabs(cx))
            .child(self.render_toolbar(cx))
            .children(self.render_operations(cx))
            .child(self.render_rows(cx))
            .children(self.render_notice(cx))
            .map(|this| match self.tab {
                PanelTab::Commit => this.child(self.render_message(window, cx)),
                PanelTab::Shelf => this.child(self.render_shelf_buttons(cx)),
                PanelTab::Stash => this,
            })
            .children(self.menu.as_ref().map(|menu| {
                deferred(
                    anchored()
                        .position(menu.position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

#[cfg(test)]
pub(crate) mod tests;
