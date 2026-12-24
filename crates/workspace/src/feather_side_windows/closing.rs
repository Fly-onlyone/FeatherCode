//! Closing the windows of a project without losing a text.
//!
//! - A side window that the user closes asks about the texts that no other window of the project
//!   shows. They are never put away in the database without a word.
//! - The main window asks for itself and for its side windows together. All questions come first,
//!   then the files are saved, and only then something is discarded. After a Cancel, or when a file
//!   cannot be saved, no window closes and nothing is discarded.
//! - Where the main window puts its texts away for the next start, its side windows do so too.
//! - A side window that goes away in any other way leaves its texts to the main window.

use super::{SideWindow, SideWindows, saved};
use crate::{
    Event, MultiWorkspace, Pane, SaveIntent, Toast, Workspace, feather_close_questions,
    item::{ItemBufferKind, ItemHandle, SaveOptions},
    notifications::NotificationId,
    pane::{CONFLICT_MESSAGE, DELETED_MESSAGE, dirty_message_for, shows_system_prompts},
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use gpui::{
    AnyWindowHandle, App, AsyncApp, AsyncWindowContext, Entity, EntityId, PromptLevel, Task,
    TaskExt as _, WindowHandle,
};
use project::{DirectoryLister, Project, ProjectPath};
use std::{
    path::PathBuf,
    rc::{Rc, Weak},
};
use util::ResultExt as _;

pub(super) type WindowPane = (AnyWindowHandle, Entity<Pane>);

pub(super) struct Tab {
    pub(super) window: AnyWindowHandle,
    pub(super) pane: Entity<Pane>,
    pub(super) item: Box<dyn ItemHandle>,
}

enum Answer {
    Save,
    /// Save, although the file changed on disk or is gone.
    Overwrite,
    SaveAs(PathBuf),
    Discard,
}

/// One window of a project asks at a time. The questions are over when this is dropped.
struct Questions {
    _alive: Rc<()>,
}

pub(super) struct AskingWindow {
    questions: Weak<()>,
    window: AnyWindowHandle,
}

impl Questions {
    /// `None` while another window of the project asks. That window comes to the front.
    fn begin(main: EntityId, window: AnyWindowHandle, cx: &mut App) -> Option<Self> {
        let asking = &mut SideWindows::state(cx).asking;
        asking.retain(|_, asking| asking.questions.strong_count() > 0);
        if let Some(asking) = asking.get(&main) {
            let window = asking.window;
            cx.defer(move |cx| {
                window
                    .update(cx, |_, window, _| window.activate_window())
                    .log_err();
            });
            return None;
        }
        let alive = Rc::new(());
        asking.insert(
            main,
            AskingWindow {
                questions: Rc::downgrade(&alive),
                window,
            },
        );
        Some(Self { _alive: alive })
    }
}

/// The buffers of a tab with changes that are not saved.
fn unsaved_buffers(item: &dyn ItemHandle, cx: &App) -> Vec<EntityId> {
    let mut buffers = Vec::new();
    item.for_each_project_item(cx, &mut |id, project_item| {
        if project_item.is_dirty() {
            buffers.push(id);
        }
    });
    buffers
}

fn is_file(item: &dyn ItemHandle, cx: &App) -> bool {
    item.buffer_kind(cx) == ItemBufferKind::Singleton
}

/// The buffers that have a tab of their own in these panes.
fn buffers_shown_in(panes: &[WindowPane], cx: &App) -> HashSet<EntityId> {
    let mut buffers = HashSet::default();
    for (_, pane) in panes {
        for item in pane.read(cx).items() {
            if is_file(item.as_ref(), cx) {
                buffers.extend(item.project_item_model_ids(cx));
            }
        }
    }
    buffers
}

/// Whether another window of the project shows everything that is not saved in this tab, so that
/// nothing is lost without the tab.
pub(crate) fn is_in_another_window(item: &dyn ItemHandle, workspace: EntityId, cx: &App) -> bool {
    let panes = SideWindows::panes_of_other_windows(workspace, cx);
    if panes.is_empty() {
        return false;
    }
    let unsaved = unsaved_buffers(item, cx);
    let shown = buffers_shown_in(&panes, cx);
    !unsaved.is_empty() && unsaved.iter().all(|buffer| shown.contains(buffer))
}

fn tabs_in(panes: &[WindowPane], cx: &App) -> Vec<Tab> {
    let mut tabs = Vec::new();
    for (window, pane) in panes {
        tabs.extend(pane.read(cx).items().map(|item| Tab {
            window: *window,
            pane: pane.clone(),
            item: item.boxed_clone(),
        }));
    }
    tabs
}

/// One tab for each text that would be lost with these tabs. `kept` has the tabs and the buffers
/// that are safe.
fn tabs_to_ask_about(tabs: Vec<Tab>, kept: &HashSet<EntityId>, cx: &App) -> Vec<Tab> {
    let mut kept = kept.clone();
    let (files, collections): (Vec<Tab>, Vec<Tab>) = tabs
        .into_iter()
        .filter(|tab| {
            let item = &tab.item;
            item.is_dirty(cx)
                && (item.can_save(cx) || item.can_save_as(cx))
                && !kept.contains(&item.item_id())
        })
        .partition(|tab| is_file(tab.item.as_ref(), cx));
    files
        .into_iter()
        .chain(collections)
        .filter(|tab| {
            let buffers = unsaved_buffers(tab.item.as_ref(), cx);
            if buffers.is_empty() {
                return is_file(tab.item.as_ref(), cx);
            }
            let is_lost = buffers.iter().any(|buffer| !kept.contains(buffer));
            kept.extend(buffers);
            is_lost
        })
        .collect()
}

fn file_name(tab: &Tab, cx: &App) -> String {
    let name = Pane::file_names_for_prompt(&mut std::iter::once(&tab.item), cx);
    if name.is_empty() {
        "untitled".to_string()
    } else {
        name
    }
}

/// Shows the tab that a question is about, and leaves the focus where it is.
fn show_tab(tab: &Tab, cx: &mut AsyncApp) {
    tab.window
        .update(cx, |_, window, cx| {
            tab.pane.update(cx, |pane, cx| {
                if let Some(index) = pane.index_for_item(tab.item.as_ref()) {
                    pane.activate_item(index, false, false, window, cx);
                }
            });
        })
        .log_err();
}

/// The answers to all questions about these tabs. `None` when the user cancelled one.
async fn ask_about(
    tabs: &[Tab],
    asking: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Vec<Answer>>> {
    let mut saves_all = false;
    if tabs.len() > 1 {
        let answer = cx.update(|window, cx| {
            let files = Pane::file_names_for_prompt(&mut tabs.iter().map(|tab| &tab.item), cx);
            window.prompt(
                PromptLevel::Warning,
                "Do you want to save all changes in the following files?",
                Some(&files),
                &["Save all", "Discard all", "Cancel"],
                cx,
            )
        })?;
        match answer.await {
            Ok(0) => saves_all = true,
            Ok(1) => return Ok(Some(tabs.iter().map(|_| Answer::Discard).collect())),
            _ => return Ok(None),
        }
    }
    let mut answers = Vec::with_capacity(tabs.len());
    for tab in tabs {
        match ask_about_tab(tab, saves_all, &answers, asking, cx).await? {
            Some(answer) => answers.push(answer),
            None => return Ok(None),
        }
    }
    Ok(Some(answers))
}

async fn ask_about_tab(
    tab: &Tab,
    saves_all: bool,
    earlier_answers: &[Answer],
    asking: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Answer>> {
    let (can_save, has_conflict, is_deleted) = cx.update(|_, cx| {
        let item = &tab.item;
        (
            item.can_save(cx),
            item.can_save(cx) && item.has_conflict(cx),
            item.has_deleted_file(cx) && is_file(item.as_ref(), cx),
        )
    })?;
    if has_conflict {
        show_tab(tab, cx);
        let (message, answers) = if is_deleted {
            (DELETED_MESSAGE, ["Save", "Close", "Cancel"])
        } else {
            (CONFLICT_MESSAGE, ["Overwrite", "Discard Edits", "Cancel"])
        };
        let answer = cx.update(|window, cx| {
            let file = file_name(tab, cx);
            window.prompt(PromptLevel::Warning, message, Some(&file), &answers, cx)
        })?;
        return Ok(match answer.await {
            Ok(0) => Some(Answer::Overwrite),
            Ok(1) => Some(Answer::Discard),
            _ => None,
        });
    }
    if !saves_all {
        show_tab(tab, cx);
        let answer = cx.update(|window, cx| {
            let path_style = asking.read(cx).path_style(cx);
            window.prompt(
                PromptLevel::Warning,
                &dirty_message_for(
                    tab.item.project_path(cx),
                    path_style,
                    shows_system_prompts(cx),
                ),
                None,
                &["Save", "Don't Save", "Cancel"],
                cx,
            )
        })?;
        match answer.await {
            Ok(0) => {}
            Ok(1) => return Ok(Some(Answer::Discard)),
            _ => return Ok(None),
        }
    }
    if can_save {
        return Ok(Some(Answer::Save));
    }
    show_tab(tab, cx);
    loop {
        let path = cx.update(|window, cx| {
            let name = tab.item.suggested_filename(cx).to_string();
            asking.update(cx, |workspace, cx| {
                let project = workspace.project.clone();
                let lister = if project.read(cx).is_local() {
                    DirectoryLister::Local(project, workspace.app_state.fs.clone())
                } else {
                    DirectoryLister::Project(project)
                };
                workspace.prompt_for_new_path(lister, Some(name), window, cx)
            })
        })?;
        let Some(path) = path.await.ok().flatten().into_iter().flatten().next() else {
            return Ok(None);
        };
        let is_taken = earlier_answers
            .iter()
            .any(|answer| matches!(answer, Answer::SaveAs(earlier) if *earlier == path));
        if !is_taken {
            return Ok(Some(Answer::SaveAs(path)));
        }
        let answer = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Warning,
                "Another text is about to be saved in this file. Choose another name.",
                Some(&path.to_string_lossy()),
                &["OK", "Cancel"],
                cx,
            )
        })?;
        if answer.await != Ok(0) {
            return Ok(None);
        }
    }
}

/// `false` when the user cancelled a question that came up only now.
async fn save(
    tab: &Tab,
    answer: &Answer,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let cx = &mut context_of(tab.window, cx)?;
    let save_intent = match answer {
        // Asks when the file changed on disk since the first question.
        Answer::Save => SaveIntent::SaveAll,
        Answer::Overwrite => SaveIntent::Overwrite,
        Answer::Discard => return Ok(true),
        Answer::SaveAs(path) => {
            let (worktree, path) = project
                .update(cx, |project, cx| {
                    project.find_or_create_worktree(path, true, cx)
                })
                .await?;
            let path = ProjectPath {
                worktree_id: worktree.read_with(cx, |worktree, _| worktree.id()),
                path,
            };
            cx.update(|window, cx| tab.item.save_as(project.clone(), path, window, cx))?
                .await?;
            let options = SaveOptions {
                format: true,
                force_format: false,
                autosave: false,
            };
            cx.update(|window, cx| tab.item.save(options, project.clone(), window, cx))?
                .await?;
            return Ok(true);
        }
    };
    Pane::save_item(
        project.clone(),
        tab.pane.clone(),
        tab.item.as_ref(),
        save_intent,
        cx,
    )
    .await
}

/// Saves first and discards last. `false` when a file was not saved: then nothing is discarded.
/// `closing` has the panes of the windows that close, and `closes_alone` is the workspace of a side
/// window that closes without the others.
async fn carry_out(
    tabs: &[Tab],
    answers: &[Answer],
    closing: &[WindowPane],
    closes_alone: Option<EntityId>,
    project: &Entity<Project>,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    for (tab, answer) in tabs.iter().zip(answers) {
        match save(tab, answer, project, cx).await {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(error) => {
                log::error!("a file was not saved before its window closes: {error:#}");
                let answer = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Critical,
                        &format!("Unable to save file: {error}"),
                        Some(&format!(
                            "{}\nNo window was closed, and nothing was discarded.",
                            file_name(tab, cx)
                        )),
                        &["OK"],
                        cx,
                    )
                })?;
                // Any way to close the message will do.
                answer.await.ok();
                return Ok(false);
            }
        }
    }

    let mut discarded = HashSet::default();
    for (tab, answer) in tabs.iter().zip(answers) {
        if !matches!(answer, Answer::Discard) {
            continue;
        }
        let item = &tab.item;
        let reload = tab.window.update(cx, |_, window, cx| {
            // Another window opened the text while the question was on the screen.
            if closes_alone
                .is_some_and(|workspace| is_in_another_window(item.as_ref(), workspace, cx))
            {
                return None;
            }
            discarded.insert(item.item_id());
            discarded.extend(unsaved_buffers(item.as_ref(), cx));
            (item.can_save(cx) && is_file(item.as_ref(), cx))
                .then(|| item.reload(project.clone(), window, cx))
        })?;
        if let Some(reload) = reload {
            reload.await.log_err();
        }
    }

    // What no file can bring back goes away with its tabs. Otherwise the next question would be
    // about it again, and the next start could show it again.
    let left = cx.update(|_, cx| tabs_in(closing, cx))?;
    for tab in left {
        tab.window
            .update(cx, |_, window, cx| {
                let item = &tab.item;
                let buffers = unsaved_buffers(item.as_ref(), cx);
                let is_discarded = discarded.contains(&item.item_id())
                    || !buffers.is_empty()
                        && buffers.iter().all(|buffer| discarded.contains(buffer));
                if item.is_dirty(cx) && is_discarded {
                    tab.pane.update(cx, |pane, cx| {
                        pane.remove_item(item.item_id(), false, true, window, cx);
                    });
                }
            })
            .log_err();
    }
    Ok(true)
}

/// The texts that the database keeps for the next start, with the tabs that were added for it.
#[derive(Default)]
struct PutAway {
    added: Vec<(Entity<Pane>, EntityId)>,
}

impl PutAway {
    /// Writes the texts of these windows, each in the place of its window. A text of a side window
    /// that has none gets a tab in the main window. Returns the tabs and buffers that are safe.
    async fn write_texts(
        &mut self,
        main: &Entity<Workspace>,
        closing: &[WindowPane],
        cx: &mut AsyncWindowContext,
    ) -> Result<HashSet<EntityId>> {
        let mut kept = write_own_texts(Some(main), closing, cx).await?;
        let main_window = cx.window_handle();
        let left = cx.update(|_, cx| {
            let mut tabs = tabs_to_ask_about(tabs_in(closing, cx), &kept, cx);
            tabs.retain(|tab| tab.window != main_window);
            tabs
        })?;
        for tab in left {
            let Some((pane, copy)) = copy_into(main, tab.item.as_ref(), false, None, cx).await?
            else {
                continue;
            };
            if write_text(main, copy.as_ref(), cx).await {
                kept.insert(tab.item.item_id());
                cx.update(|_, cx| kept.extend(unsaved_buffers(tab.item.as_ref(), cx)))?;
                self.added.push((pane, copy.item_id()));
            } else {
                remove_copy(&pane, copy.item_id(), cx);
            }
        }
        Ok(kept)
    }

    /// The windows stay open, so the texts are where they were.
    fn take_back(self, cx: &mut AsyncWindowContext) {
        for (pane, item) in self.added {
            remove_copy(&pane, item, cx);
        }
    }
}

/// Writes what is not saved in these windows, each in the place of its own window. `main` is the
/// workspace of a window that is not a side window. Returns the tabs and buffers that are safe.
async fn write_own_texts(
    main: Option<&Entity<Workspace>>,
    panes: &[WindowPane],
    cx: &mut AsyncWindowContext,
) -> Result<HashSet<EntityId>> {
    let mut kept = HashSet::default();
    let tabs = cx.update(|_, cx| {
        let mut tabs = tabs_in(panes, cx);
        tabs.retain(|tab| tab.item.is_dirty(cx));
        tabs
    })?;
    for tab in tabs {
        let workspace = cx
            .update(|_, cx| SideWindows::workspace_in(tab.window.window_id(), cx))?
            .or_else(|| main.cloned());
        let Some(workspace) = workspace else {
            continue;
        };
        if write_text(&workspace, tab.item.as_ref(), cx).await {
            kept.insert(tab.item.item_id());
            cx.update(|_, cx| {
                if is_file(tab.item.as_ref(), cx) {
                    kept.extend(unsaved_buffers(tab.item.as_ref(), cx));
                }
            })?;
        }
    }
    Ok(kept)
}

fn remove_copy(pane: &Entity<Pane>, item: EntityId, cx: &mut AsyncWindowContext) {
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.remove_item(item, false, false, window, cx);
        });
    })
    .log_err();
}

pub(super) async fn write_text(
    workspace: &Entity<Workspace>,
    item: &dyn ItemHandle,
    cx: &mut AsyncWindowContext,
) -> bool {
    let writing = workspace.update(cx, |workspace, cx| {
        item.to_serializable_item_handle(cx)?
            .serialize(workspace, true, cx)
    });
    match writing {
        Some(writing) => writing.await.log_err().is_some(),
        None => false,
    }
}

pub(super) fn context_of(window: AnyWindowHandle, cx: &mut AsyncApp) -> Result<AsyncWindowContext> {
    window.update(cx, |_, window, cx| window.to_async(cx))
}

/// Whether a pane has the copy of a tab, or another tab over the same text, and with it everything
/// that is not saved.
pub(super) fn holds_text_of(
    pane: &Entity<Pane>,
    copy: EntityId,
    item: &dyn ItemHandle,
    cx: &App,
) -> bool {
    let unsaved = unsaved_buffers(item, cx);
    if unsaved.is_empty() && item.is_dirty(cx) {
        return false;
    }
    let buffers = item.project_item_model_ids(cx);
    pane.read(cx).items().any(|shown| {
        let shown_buffers = shown.project_item_model_ids(cx);
        let is_same = shown.item_id() == copy
            || is_file(item, cx) && is_file(shown.as_ref(), cx) && shown_buffers == buffers;
        is_same && unsaved.iter().all(|buffer| shown_buffers.contains(buffer))
    })
}

/// Adds a tab over the same text to a workspace, behind the tab that is shown or in front of it. In
/// `target_pane` it is the last one, and without a pane it goes where files open.
/// `cx` is the window of that workspace. `None` for a tab that cannot be made twice.
pub(super) async fn copy_into(
    workspace: &Entity<Workspace>,
    item: &dyn ItemHandle,
    activates: bool,
    target_pane: Option<Entity<Pane>>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<(Entity<Pane>, Box<dyn ItemHandle>)>> {
    let copy = cx.update(|window, cx| {
        let workspace_id = workspace.read(cx).database_id();
        if item.moves_between_windows(cx) {
            Task::ready(item.view_for_window(workspace.downgrade(), workspace_id, window, cx))
        } else if item.can_split(cx) {
            item.clone_on_split(workspace_id, window, cx)
        } else {
            Task::ready(None)
        }
    })?;
    let Some(copy) = copy.await else {
        return Ok(None);
    };
    cx.update(|window, cx| {
        // The pane can have closed while the copy was made.
        let target_pane = target_pane.filter(|pane| workspace.read(cx).panes.contains(pane));
        let index = target_pane.as_ref().map(|pane| pane.read(cx).items_len());
        let pane = target_pane.unwrap_or_else(|| {
            let workspace = workspace.read(cx);
            workspace
                .last_active_center_pane
                .as_ref()
                .and_then(|pane| pane.upgrade())
                .unwrap_or_else(|| workspace.active_pane.clone())
        });
        pane.update(cx, |pane, cx| {
            pane.add_item_inner(
                copy.boxed_clone(),
                activates,
                activates,
                activates,
                index,
                window,
                cx,
            );
        });
        Some((pane, copy))
    })
}

/// Asks about every text of a project that is not safe, in its main window and in its side windows.
/// `puts_away` is whether the database keeps texts for the next start. After `false` every window
/// stays open, and nothing was discarded.
pub(crate) async fn may_close_family(
    main: &Entity<Workspace>,
    puts_away: bool,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let project = main.read_with(cx, |main, _| main.project.clone());
    if project.read_with(cx, |project, cx| project.is_disconnected(cx)) {
        return Ok(true);
    }
    let window = cx.window_handle();
    let Some(_questions) = cx.update(|_, cx| Questions::begin(main.entity_id(), window, cx))?
    else {
        return Ok(false);
    };
    let mut put_away = PutAway::default();
    let may_close = settle_family(main, &project, puts_away, &mut put_away, cx).await;
    let is_put_away = puts_away && matches!(may_close, Ok(true));
    if !matches!(may_close, Ok(true)) {
        put_away.take_back(cx);
    }
    cx.update(|_, cx| {
        let putting_away = &mut SideWindows::state(cx).putting_away;
        if is_put_away {
            putting_away.insert(main.entity_id());
        } else {
            putting_away.remove(&main.entity_id());
        }
    })?;
    may_close
}

async fn settle_family(
    main: &Entity<Workspace>,
    project: &Entity<Project>,
    puts_away: bool,
    put_away: &mut PutAway,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let main_window = cx.window_handle().downcast::<MultiWorkspace>();
    // The user can type in another window while a question is on the screen, so this goes on until
    // nothing is left to ask.
    loop {
        cx.update(|window, cx| main.update(cx, |main, cx| main.save_automatically(window, cx)))?
            .await;
        let closing =
            cx.update(|_, cx| SideWindows::panes_of_family(main.entity_id(), main_window, cx))?;
        let kept = if puts_away {
            put_away.write_texts(main, &closing, cx).await?
        } else {
            HashSet::default()
        };
        let tabs = cx.update(|_, cx| tabs_to_ask_about(tabs_in(&closing, cx), &kept, cx))?;
        if tabs.is_empty() {
            return Ok(true);
        }
        main.update(cx, |_, cx| cx.emit(Event::Activate));
        let Some(answers) = ask_about(&tabs, main, cx).await? else {
            return Ok(false);
        };
        if !carry_out(&tabs, &answers, &closing, None, project, cx).await? {
            return Ok(false);
        }
    }
}

/// Asks about the texts of a side window that no other window of the project shows. `puts_away` is
/// whether it comes back with its project, so that the database keeps them.
pub(crate) async fn may_close_side_window(
    side: &Entity<Workspace>,
    puts_away: bool,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let window = cx.window_handle();
    let (project, main) = side.read_with(cx, |side, _| {
        let main = side.side_window_of.as_ref().map(|main| main.entity_id());
        (
            side.project.clone(),
            main.unwrap_or(side.weak_self.entity_id()),
        )
    });
    if project.read_with(cx, |project, cx| project.is_disconnected(cx)) {
        return Ok(true);
    }
    let Some(_questions) = cx.update(|_, cx| Questions::begin(main, window, cx))? else {
        return Ok(false);
    };
    let items = side.read_with(cx, |side, cx| {
        side.items(cx)
            .map(|item| item.boxed_clone())
            .collect::<Vec<_>>()
    });
    if !feather_close_questions::may_close_items(&items, cx).await {
        return Ok(false);
    }
    let side_id = side.entity_id();
    loop {
        cx.update(|window, cx| side.update(cx, |side, cx| side.save_automatically(window, cx)))?
            .await;
        let closing = side.read_with(cx, |side, _| {
            side.panes
                .iter()
                .map(|pane| (window, pane.clone()))
                .collect::<Vec<_>>()
        });
        let written = if puts_away {
            write_own_texts(None, &closing, cx).await?
        } else {
            HashSet::default()
        };
        let tabs = cx.update(|_, cx| {
            let others = SideWindows::panes_of_other_windows(side_id, cx);
            let mut kept = buffers_shown_in(&others, cx);
            kept.extend(written);
            tabs_to_ask_about(tabs_in(&closing, cx), &kept, cx)
        })?;
        if tabs.is_empty() {
            return Ok(true);
        }
        let Some(answers) = ask_about(&tabs, side, cx).await? else {
            return Ok(false);
        };
        if !carry_out(&tabs, &answers, &closing, Some(side_id), &project, cx).await? {
            return Ok(false);
        }
    }
}

/// Closes a side window for good. `false` when the user wants to keep it.
pub(crate) async fn close(
    side_window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let (side, mut window_cx) = workspace_and_context(side_window, cx)?;
    if side.read_with(cx, |side, _| side.own_tool_window().is_some()) {
        // It is hidden then, and the main window closes it.
        window_cx.update(|window, cx| {
            side.update(cx, |side, cx| side.hide_own_tool_window(window, cx));
        })?;
        return Ok(false);
    }
    if !may_close_side_window(&side, false, &mut window_cx).await? {
        return Ok(false);
    }
    cx.update(|cx| {
        saved::remove(&side, cx);
        remove_window(side_window, cx)
    })?;
    Ok(true)
}

/// Closes a side window that comes back with its project.
async fn close_until_next_time(
    side_window: WindowHandle<MultiWorkspace>,
    puts_away: bool,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let (side, mut window_cx) = workspace_and_context(side_window, cx)?;
    if !may_close_side_window(&side, puts_away, &mut window_cx).await? {
        return Ok(false);
    }
    window_cx
        .update(|window, cx| side.update(cx, |side, cx| side.flush_serialization(window, cx)))?
        .await;
    cx.update(|cx| remove_window(side_window, cx))?;
    Ok(true)
}

pub(super) fn workspace_and_context(
    side_window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> Result<(Entity<Workspace>, AsyncWindowContext)> {
    side_window.update(cx, |side_window, window, cx| {
        (side_window.workspace().clone(), window.to_async(cx))
    })
}

/// Its texts are settled, so nothing goes to the main window.
pub(super) fn remove_window(side_window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Result<()> {
    SideWindows::forget(side_window.window_id(), cx);
    side_window.update(cx, |_, window, _| window.remove_window())
}

/// Closes the side windows of these projects before the projects close. They were prepared with
/// them, so this asks only about what the user typed since. `false` when one stays open.
async fn close_all(
    side_windows: Vec<(WindowHandle<MultiWorkspace>, bool)>,
    cx: &mut AsyncApp,
) -> bool {
    for (side_window, puts_away) in side_windows {
        match close_until_next_time(side_window, puts_away, cx).await {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                let is_open = cx.update(|cx| super::is_side_window(side_window.window_id(), cx));
                if is_open {
                    log::error!("a side window did not close: {error:#}");
                    return false;
                }
            }
        }
    }
    true
}

fn prepared_windows(
    matches: impl Fn(&SideWindow) -> bool,
    cx: &App,
) -> Vec<(WindowHandle<MultiWorkspace>, bool)> {
    let Some(state) = cx.try_global::<SideWindows>() else {
        return Vec::new();
    };
    state
        .windows
        .iter()
        .filter(|side_window| matches(side_window))
        .map(|side_window| {
            let puts_away = state.putting_away.contains(&side_window.main.entity_id());
            (side_window.window, puts_away)
        })
        .collect()
}

pub(crate) async fn close_side_windows(
    main_window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> bool {
    let side_windows =
        cx.update(|cx| prepared_windows(|side| side.main_window == Some(main_window), cx));
    close_all(side_windows, cx).await
}

/// Closes the side windows of a hidden window, where nobody can answer a question. As in the main
/// window, the database keeps the texts.
pub async fn close_hidden_side_windows(
    main_window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) {
    for side_window in cx.update(|cx| super::side_windows_of(main_window, cx)) {
        close_hidden(side_window, cx)
            .await
            .context("closing a hidden side window")
            .log_err();
    }
}

async fn close_hidden(side_window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()> {
    let (side, mut window_cx) = workspace_and_context(side_window, cx)?;
    let panes = side.read_with(cx, |side, _| {
        side.panes
            .iter()
            .map(|pane| (AnyWindowHandle::from(side_window), pane.clone()))
            .collect::<Vec<_>>()
    });
    write_own_texts(None, &panes, &mut window_cx).await?;
    window_cx
        .update(|window, cx| side.update(cx, |side, cx| side.flush_serialization(window, cx)))?
        .await;
    cx.update(|cx| remove_window(side_window, cx))
}

pub(crate) async fn close_side_windows_of(
    workspaces: &[Entity<Workspace>],
    cx: &mut AsyncApp,
) -> bool {
    let side_windows = cx.update(|cx| {
        prepared_windows(
            |side| {
                workspaces
                    .iter()
                    .any(|main| main.entity_id() == side.main.entity_id())
            },
            cx,
        )
    });
    close_all(side_windows, cx).await
}

/// The main window went away without its side windows. Each of them asks for itself and closes, and
/// stays open when the user cancels. They come back with the project.
pub(super) fn close_orphans(side_windows: Vec<WindowHandle<MultiWorkspace>>, cx: &mut App) {
    if side_windows.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        for side_window in side_windows {
            close_until_next_time(side_window, false, cx)
                .await
                .context("closing a side window without its main window")
                .log_err();
        }
    })
    .detach();
}

/// Something else than this module closed a side window, such as Windows. The main window gets the
/// texts that nobody else shows.
pub(super) fn bring_texts_back(side_window: SideWindow, cx: &mut App) {
    let Some(side) = side_window.workspace.upgrade() else {
        return;
    };
    // The workspace can be in the middle of an update.
    cx.defer(move |cx| {
        // Without its main window it comes back with the project.
        if side_window.main_window.is_some() {
            saved::remove(&side, cx);
        }
        let window = AnyWindowHandle::from(side_window.window);
        let (project, panes) = {
            let side = side.read(cx);
            let panes = side.panes.iter().map(|pane| (window, pane.clone()));
            (side.project.clone(), panes.collect::<Vec<_>>())
        };
        if project.read(cx).is_disconnected(cx) {
            return;
        }
        let others =
            SideWindows::panes_of_family(side_window.main.entity_id(), side_window.main_window, cx);
        let kept = buffers_shown_in(&others, cx);
        let tabs = tabs_to_ask_about(tabs_in(&panes, cx), &kept, cx);
        if tabs.is_empty() {
            return;
        }
        let (Some(main_window), Some(main)) = (side_window.main_window, side_window.main.upgrade())
        else {
            log::error!("a side window closed with changes, and its main window is gone");
            return;
        };
        cx.spawn(async move |cx| {
            let mut cx = main_window.update(cx, |_, window, cx| window.to_async(cx))?;
            for tab in &tabs {
                if copy_into(&main, tab.item.as_ref(), false, None, &mut cx)
                    .await?
                    .is_none()
                {
                    log::error!("a tab with changes cannot be shown in the main window");
                }
            }
            main.update(&mut cx, |main, cx| {
                struct TextsOfClosedWindow;
                cx.emit(Event::Activate);
                main.show_toast(
                    Toast::new(
                        NotificationId::unique::<TextsOfClosedWindow>(),
                        "A window closed with changes that are not saved. They are open here.",
                    ),
                    cx,
                );
            });
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    });
}

/// Saves what the settings save by themselves in the other windows of the project.
pub(crate) fn save_other_windows(
    workspace: EntityId,
    project: &Entity<Project>,
    cx: &mut App,
) -> Vec<Task<Result<()>>> {
    let mut saves = Vec::new();
    for tab in tabs_in(&SideWindows::panes_of_other_windows(workspace, cx), cx) {
        let item = &tab.item;
        if !item.workspace_settings(cx).autosave.should_save_on_close() {
            continue;
        }
        let save = tab.window.update(cx, |_, window, cx| {
            Pane::autosave_item(item.as_ref(), project.clone(), window, cx)
        });
        saves.extend(save.log_err());
    }
    saves
}
