use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use anyhow::{Context as _, Result};
use fs::{Fs, RemoveOptions};
use futures::{FutureExt as _, channel::oneshot, future::LocalBoxFuture};
use gpui::{AsyncApp, Entity, ReadGlobal as _, ScrollHandle, WeakEntity};
use project::{Project, ProjectPath, Worktree, feather_file};
use settings::{Settings as _, SettingsFileWriteObserver, SettingsStore};
use theme_settings::{DEFAULT_IDE_ZOOM, ThemeSettings};
use ui::{TreeViewItem, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::feather_zoom::zoom_actions;

use crate::{ProjectSettingsUpdateQueue, SettingsPage, SettingsWindow};

const FOOTER_GROUP_TAB_INDEX: isize = 6;

struct Category {
    title: &'static str,
    pages: &'static [&'static str],
    /// The category node is its only page, so no separate heading is shown.
    is_page: bool,
}

const CATEGORIES: &[Category] = &[
    Category {
        title: "Appearance & Behavior",
        pages: &["Appearance", "Tool Windows", "System Settings"],
        is_page: false,
    },
    Category {
        title: "Keymap",
        pages: &["Keymap"],
        is_page: true,
    },
    Category {
        title: "Editor",
        pages: &[
            "General",
            "Editor Appearance",
            "Editor Tabs",
            "Font",
            "Color Scheme",
            "Code Style",
            "Inspections",
            "File and Code Templates",
            "Live Templates",
            "File Types",
            "Inlay Hints",
        ],
        is_page: false,
    },
    Category {
        title: "Version Control",
        pages: &["Version Control"],
        is_page: true,
    },
    Category {
        title: "Build, Execution, Deployment",
        pages: &["Debugger"],
        is_page: false,
    },
    Category {
        title: "Languages & Frameworks",
        pages: &["Languages & Tools"],
        is_page: true,
    },
    Category {
        title: "Tools",
        pages: &["Terminal", "AI", "Developer"],
        is_page: false,
    },
    Category {
        title: "Backup and Sync",
        pages: &["Backup and Sync"],
        is_page: true,
    },
];

/// The pages that stand under "General" in the tree, with the names they have there. A page title
/// is unique, so these cannot carry the short name themselves.
const GENERAL_SUB_PAGES: &[(&str, &str)] = &[
    ("Editor Appearance", "Appearance"),
    ("Editor Tabs", "Editor Tabs"),
];

fn sub_page_label(page_title: &str) -> Option<&'static str> {
    GENERAL_SUB_PAGES
        .iter()
        .find_map(|(title, label)| (*title == page_title).then_some(*label))
}

/// The names that lead to a page in the tree.
pub(crate) fn page_crumbs(page_title: &'static str) -> Vec<&'static str> {
    let Some(category) = category_position(page_title)
        .and_then(|(category_index, _)| CATEGORIES.get(category_index))
    else {
        return vec![page_title];
    };
    if category.is_page {
        return vec![category.title];
    }
    match sub_page_label(page_title) {
        Some(label) => vec![category.title, "General", label],
        None => vec![category.title, page_title],
    }
}

fn category_position(page_title: &str) -> Option<(usize, usize)> {
    CATEGORIES
        .iter()
        .enumerate()
        .find_map(|(category_index, category)| {
            let page_index = category.pages.iter().position(|page| *page == page_title)?;
            Some((category_index, page_index))
        })
}

pub(crate) fn arrange_pages(mut pages: Vec<SettingsPage>) -> Vec<SettingsPage> {
    // A page that no category lists sorts last, so it stays reachable.
    pages.sort_by_key(|page| category_position(page.title).unwrap_or((usize::MAX, 0)));
    pages
}

pub(crate) fn page_label(page_title: &'static str) -> &'static str {
    if let Some(label) = sub_page_label(page_title) {
        return label;
    }
    category_position(page_title)
        .and_then(|(category_index, _)| CATEGORIES.get(category_index))
        .filter(|category| category.is_page)
        .map_or(page_title, |category| category.title)
}

pub(crate) enum NavRow {
    Category(usize),
    Entry(usize),
}

#[derive(Debug, Clone)]
pub(crate) struct FileWrites {
    /// `None` when the file did not exist.
    pub(crate) original: Option<String>,
    /// `None` when the dialog removed the file.
    pub(crate) written: Option<String>,
    pub(crate) edited_elsewhere: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Restoration {
    Unneeded,
    Keep,
    Revert(Option<String>),
}

impl FileWrites {
    fn new(previous: Option<&str>, new_text: Option<&str>) -> Self {
        Self {
            original: previous.map(ToOwned::to_owned),
            written: new_text.map(ToOwned::to_owned),
            edited_elsewhere: false,
        }
    }

    fn record(&mut self, previous: Option<&str>, new_text: Option<&str>, by_dialog: bool) {
        if previous != self.written.as_deref() {
            self.edited_elsewhere = true;
        }
        if by_dialog {
            self.written = new_text.map(ToOwned::to_owned);
        }
    }

    pub(crate) fn is_changed(&self) -> bool {
        self.original != self.written
    }

    pub(crate) fn restoration(&self, current: Option<&str>) -> Restoration {
        if !self.is_changed() || current == self.original.as_deref() {
            Restoration::Unneeded
        } else if self.edited_elsewhere || current != self.written.as_deref() {
            Restoration::Keep
        } else {
            Restoration::Revert(self.original.clone())
        }
    }
}

struct ProjectFileWrites {
    file: FileWrites,
    created_directory: bool,
    project: WeakEntity<Project>,
    worktree: WeakEntity<Worktree>,
}

#[derive(Default)]
struct WriteLog {
    user: Option<FileWrites>,
    projects: HashMap<ProjectPath, ProjectFileWrites>,
    /// The other files that pages of the dialog write: the keymap, snippets, themes, templates.
    files: BTreeMap<PathBuf, FileWrites>,
}

/// What was written to each settings file since the window opened or since the last Apply.
#[derive(Clone, Default)]
pub(crate) struct SettingsWrites(Rc<RefCell<WriteLog>>);

pub(crate) struct ProjectWrite<'a> {
    pub(crate) project_path: ProjectPath,
    pub(crate) previous_text: Option<&'a str>,
    pub(crate) new_text: &'a str,
    pub(crate) created_directory: bool,
    pub(crate) project: WeakEntity<Project>,
    pub(crate) worktree: WeakEntity<Worktree>,
}

impl SettingsWrites {
    fn record_user(&self, previous: Option<&str>, new_text: &str, by_dialog: bool) {
        let mut log = self.0.borrow_mut();
        match &mut log.user {
            Some(file) => file.record(previous, Some(new_text), by_dialog),
            None if by_dialog => log.user = Some(FileWrites::new(previous, Some(new_text))),
            None => {}
        }
    }

    pub(crate) fn record_project(&self, write: ProjectWrite) {
        let mut log = self.0.borrow_mut();
        match log.projects.get_mut(&write.project_path) {
            Some(existing) => existing
                .file
                .record(write.previous_text, Some(write.new_text), true),
            None => {
                log.projects.insert(
                    write.project_path,
                    ProjectFileWrites {
                        file: FileWrites::new(write.previous_text, Some(write.new_text)),
                        created_directory: write.created_directory,
                        project: write.project,
                        worktree: write.worktree,
                    },
                );
            }
        }
    }

    pub(crate) fn record_file(&self, path: &Path, previous: Option<&str>, new_text: Option<&str>) {
        if previous == new_text {
            return;
        }
        let mut log = self.0.borrow_mut();
        match log.files.get_mut(path) {
            Some(file) => file.record(previous, new_text, true),
            None => {
                log.files
                    .insert(path.to_path_buf(), FileWrites::new(previous, new_text));
            }
        }
    }

    pub(crate) fn has_changes(&self) -> bool {
        let log = self.0.borrow();
        log.user.as_ref().is_some_and(FileWrites::is_changed)
            || log.projects.values().any(|write| write.file.is_changed())
            || log.files.values().any(FileWrites::is_changed)
    }

    pub(crate) fn user(&self) -> Option<FileWrites> {
        self.0.borrow().user.clone()
    }

    /// The text of the user settings file after a part of this dialog's changes was taken back.
    pub(crate) fn set_user_written(&self, text: String) {
        if let Some(user) = &mut self.0.borrow_mut().user {
            user.written = Some(text);
        }
    }

    pub(crate) fn project(&self, project_path: &ProjectPath) -> Option<ProjectWritten> {
        let log = self.0.borrow();
        let write = log.projects.get(project_path)?;
        Some(ProjectWritten {
            file: write.file.clone(),
            project: write.project.clone(),
            worktree: write.worktree.clone(),
        })
    }

    pub(crate) fn changed_files(&self) -> Vec<(PathBuf, FileWrites)> {
        self.0
            .borrow()
            .files
            .iter()
            .filter(|(_, file)| file.is_changed())
            .map(|(path, file)| (path.clone(), file.clone()))
            .collect()
    }

    pub(crate) fn forget_file(&self, path: &Path) {
        self.0.borrow_mut().files.remove(path);
    }
}

pub(crate) struct ProjectWritten {
    pub(crate) file: FileWrites,
    pub(crate) project: WeakEntity<Project>,
    pub(crate) worktree: WeakEntity<Worktree>,
}

#[derive(Default)]
pub(crate) struct DialogState {
    pub(crate) writes: SettingsWrites,
    collapsed_categories: HashSet<usize>,
    notice: Option<SharedString>,
    restoring: bool,
    zoom_actions_before: usize,
    /// The pages that were shown, for the arrows of the banner.
    pub(crate) history: Vec<usize>,
    pub(crate) history_position: usize,
    /// Counts up when files were put back, so that the views that read them start again.
    pub(crate) generation: usize,
    pub(crate) view_scroll: ScrollHandle,
    /// The items that the search matched, by page.
    pub(crate) matches: Vec<Vec<bool>>,
    /// The hit that the search went to.
    pub(crate) current_hit: Option<crate::feather_search_hits::Hit>,
    /// The hits on the page behind a button.
    pub(crate) behind: crate::feather_search_hits::BehindHits,
}

impl DialogState {
    /// The outcome of the last write to a project's settings, which takes the place of any notice
    /// before it.
    pub(crate) fn set_notice(&mut self, notice: Option<SharedString>) {
        self.notice = notice;
    }

    #[cfg(test)]
    pub(crate) fn notice(&self) -> Option<SharedString> {
        self.notice.clone()
    }

    pub(crate) fn observe_user_writes(&mut self, window: &Window, cx: &mut App) {
        self.zoom_actions_before = zoom_actions(cx);
        let settings_window = window.window_handle();
        let writes = self.writes.clone();
        cx.set_global(SettingsFileWriteObserver(Rc::new(
            move |previous: Option<&str>, new_text: &str, cx: &mut App| {
                // The main window stays usable while this dialog is open, and Cancel
                // must not undo what was changed there.
                let by_dialog = cx.active_window() == Some(settings_window);
                writes.record_user(previous, new_text, by_dialog);
            },
        )));
    }

    pub(crate) fn is_restoring(&self) -> bool {
        self.restoring
    }

    pub(crate) fn hides_page(&self, page_title: &str) -> bool {
        category_position(page_title)
            .is_some_and(|(category_index, _)| self.collapsed_categories.contains(&category_index))
    }

    pub(crate) fn reveal_page(&mut self, page_title: &str) {
        if let Some((category_index, _)) = category_position(page_title) {
            self.collapsed_categories.remove(&category_index);
        }
    }
}

pub(crate) fn after_user_writes<T: 'static>(
    cx: &App,
    job: impl 'static + FnOnce(AsyncApp) -> LocalBoxFuture<'static, T>,
) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    SettingsStore::global(cx).run_in_settings_file_queue(move |cx| {
        async move {
            // Sending fails only when the window that waits for it is gone.
            sender.send(job(cx).await).ok();
            Ok(())
        }
        .boxed_local()
    });
    receiver
}

pub(crate) fn after_project_writes<T: 'static>(
    cx: &mut App,
    job: impl 'static + FnOnce(AsyncApp) -> LocalBoxFuture<'static, T>,
) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    ProjectSettingsUpdateQueue::run(cx, move |cx| {
        async move {
            // Sending fails only when the window that waits for it is gone.
            sender.send(job(cx).await).ok();
        }
        .boxed_local()
    });
    receiver
}

/// Returns the reason when the file was left as it is.
async fn restore_user_file(
    writes: SettingsWrites,
    keeps_zoom: bool,
    cx: AsyncApp,
) -> Result<Option<String>> {
    let Some(file) = writes.0.borrow_mut().user.take() else {
        return Ok(None);
    };
    let fs = cx.update(|cx| <dyn Fs>::global(cx));
    let path = paths::settings_file().as_path();
    let current = if fs.is_file(path).await {
        Some(fs.load(path).await?)
    } else {
        None
    };

    let original = match file.restoration(current.as_deref()) {
        Restoration::Unneeded => return Ok(None),
        Restoration::Keep => {
            return Ok(Some(
                "The user settings file changed outside this dialog, so it was kept as it is."
                    .to_string(),
            ));
        }
        Restoration::Revert(original) => original,
    };
    let original = if keeps_zoom {
        Some(cx.update(|cx| {
            let percent = ThemeSettings::get_global(cx).ide_zoom_percent();
            SettingsStore::global(cx).new_text_for_update(
                original.unwrap_or_else(|| "{}".to_string()),
                |settings| {
                    settings.theme.ide_zoom = (percent != DEFAULT_IDE_ZOOM).then_some(percent);
                },
            )
        })?)
    } else {
        original
    };
    match &original {
        Some(text) => {
            let resolved_path = fs.canonicalize(path).await?;
            fs.atomic_write(resolved_path, text.clone()).await?;
        }
        None => {
            fs.remove_file(
                path,
                RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                },
            )
            .await?;
        }
    }

    let text = original.unwrap_or_else(|| "{}".to_string());
    cx.update(|cx| {
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(&text, cx).result().log_err();
        })
    });
    Ok(None)
}

/// Returns the reason when a file was left as it is.
pub(crate) async fn restore_file(
    path: &Path,
    file: &FileWrites,
    fs: &Arc<dyn Fs>,
) -> Result<Option<String>> {
    let current = if fs.is_file(path).await {
        Some(fs.load(path).await?)
    } else {
        None
    };
    match file.restoration(current.as_deref()) {
        Restoration::Unneeded => {}
        Restoration::Keep => {
            return Ok(Some(format!(
                "{} changed outside this dialog, so it was kept as it is.",
                path.display()
            )));
        }
        Restoration::Revert(Some(original)) => {
            if let Some(parent) = path.parent() {
                fs.create_dir(parent).await?;
            }
            fs.atomic_write(path.to_path_buf(), original).await?;
        }
        Restoration::Revert(None) => {
            fs.remove_file(
                path,
                RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                },
            )
            .await?;
        }
    }
    Ok(None)
}

async fn restore_other_files(writes: SettingsWrites, cx: &AsyncApp) -> Vec<String> {
    let files = std::mem::take(&mut writes.0.borrow_mut().files);
    let fs = cx.update(|cx| <dyn Fs>::global(cx));
    let mut problems = Vec::new();
    let templates = feather_templates::store::TemplateFolder::user().templates_directory();
    let templates_changed = files.keys().any(|path| path.starts_with(&templates));
    for (path, file) in files {
        match restore_file(&path, &file, &fs).await {
            Ok(kept) => problems.extend(kept),
            Err(error) => problems.push(format!("Could not restore {}: {error:#}", path.display())),
        }
    }
    // The menus of New hold the templates.
    if templates_changed {
        cx.update(|cx| feather_templates::refresh_user_templates(fs.clone(), cx).detach());
    }
    problems
}

async fn restore_project_files(writes: SettingsWrites, cx: &mut AsyncApp) -> Vec<String> {
    let files = std::mem::take(&mut writes.0.borrow_mut().projects);
    let mut problems = Vec::new();
    for (project_path, write) in files {
        let name = write
            .worktree
            .read_with(cx, |worktree, _| {
                worktree.root_name().as_unix_str().to_string()
            })
            .unwrap_or_else(|_| "a closed folder".to_string());
        match restore_project_file(&project_path, write, cx).await {
            Ok(true) => {}
            Ok(false) => problems.push(format!(
                "The project settings file of {name} changed outside this dialog, so it was kept as it is."
            )),
            Err(error) => problems.push(format!(
                "Could not restore the project settings file of {name}: {error:#}"
            )),
        }
    }
    problems
}

/// Returns `false` when the file was left as it is because of edits made elsewhere.
async fn restore_project_file(
    project_path: &ProjectPath,
    mut write: ProjectFileWrites,
    cx: &mut AsyncApp,
) -> Result<bool> {
    if !write.file.is_changed() {
        return Ok(true);
    }
    let project = write.project.upgrade().context("the project was closed")?;
    let worktree = write.worktree.upgrade().context("the folder was closed")?;
    let entry_id = worktree.read_with(cx, |worktree, _| {
        worktree
            .entry_for_path(&project_path.path)
            .map(|entry| entry.id)
    });
    let buffer_store = project.read_with(cx, |project, _| project.buffer_store().clone());

    let buffer = if entry_id.is_some() {
        let buffer = buffer_store
            .update(cx, |store, cx| store.open_buffer(project_path.clone(), cx))
            .await?;
        // An edit made on disk a moment ago may not have reached the buffer yet.
        if !buffer.read_with(cx, |buffer, _| buffer.is_dirty()) {
            feather_file::reload_buffer(&project, &buffer, cx).await?;
        }
        write.file.edited_elsewhere |= buffer.read_with(cx, |buffer, _| buffer.has_conflict());
        Some(buffer)
    } else {
        None
    };
    let current = buffer
        .as_ref()
        .map(|buffer| buffer.read_with(cx, |buffer, _| buffer.text()));

    match write.file.restoration(current.as_deref()) {
        Restoration::Unneeded => Ok(true),
        Restoration::Keep => Ok(false),
        Restoration::Revert(Some(original)) => {
            let buffer = buffer.context("the settings file is missing")?;
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(0..buffer.len(), original)], None, cx);
            });
            buffer_store
                .update(cx, |store, cx| store.save_buffer(buffer, cx))
                .await?;
            Ok(true)
        }
        Restoration::Revert(None) => {
            if let Some(entry_id) = entry_id {
                project
                    .update(cx, |project, cx| project.delete_entry(entry_id, cx))
                    .context("the settings file cannot be deleted")?
                    .await?;
            }
            if write.created_directory {
                if project_path.path == feather_file::path() {
                    feather_file::remove_created_gitignore(&project, &worktree, cx).await?;
                }
                remove_created_directory(&project, &worktree, &project_path.path, cx).await;
            }
            Ok(true)
        }
    }
}

/// Removes the directory of a deleted settings file, unless something else is in it.
/// The file system decides that, because the worktree can lag behind the disk. A
/// directory on another machine stays, for the same reason.
async fn remove_created_directory(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    file_path: &RelPath,
    cx: &mut AsyncApp,
) {
    let Some(directory) = file_path.parent() else {
        return;
    };
    let Some(path) = worktree.read_with(cx, |worktree, _| {
        worktree.is_local().then(|| worktree.absolutize(directory))
    }) else {
        return;
    };
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let options = RemoveOptions {
        recursive: false,
        ignore_if_not_exists: true,
    };
    if let Err(error) = fs.remove_dir(&path, options).await {
        log::debug!("Keeping the directory {path:?}: {error:#}");
    }
}

impl SettingsWindow {
    pub(crate) fn nav_rows(&self) -> Vec<NavRow> {
        // Collapsed categories have no visible entries but keep their heading, so
        // headings follow the search and file filters rather than the entries.
        let has_heading = |category: &Category| {
            !category.is_page
                && self
                    .pages
                    .iter()
                    .zip(self.hit_table())
                    .any(|(page, filter)| {
                        category.pages.contains(&page.title)
                            && (filter.is_empty() || filter.contains(&true))
                    })
        };

        let mut rows = Vec::new();
        let mut next_category = 0;
        let mut push_headings_up_to = |end: usize, rows: &mut Vec<NavRow>| {
            while next_category < end {
                if CATEGORIES.get(next_category).is_some_and(&has_heading) {
                    rows.push(NavRow::Category(next_category));
                }
                next_category += 1;
            }
        };
        for (entry_index, entry) in self.visible_navbar_entries() {
            let end = self
                .pages
                .get(entry.page_index)
                .and_then(|page| category_position(page.title))
                .map_or(CATEGORIES.len(), |(category_index, _)| category_index + 1);
            push_headings_up_to(end, &mut rows);
            rows.push(NavRow::Entry(entry_index));
        }
        push_headings_up_to(CATEGORIES.len(), &mut rows);
        rows
    }

    pub(crate) fn nav_row_of(&self, entry_index: usize) -> Option<usize> {
        self.nav_rows()
            .iter()
            .position(|row| matches!(row, NavRow::Entry(index) if *index == entry_index))
    }

    pub(crate) fn render_category_row(
        &self,
        category_index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let category = CATEGORIES.get(category_index);
        let hits: usize = self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, page)| {
                category.is_some_and(|category| category.pages.contains(&page.title))
            })
            .map(|(page_index, _)| self.hit_count(page_index, None))
            .sum();
        let title = crate::feather_search_hits::counted_label(
            category.map_or("", |category| category.title),
            hits,
        );
        let expanded =
            self.has_query || !self.dialog.collapsed_categories.contains(&category_index);
        let toggle = move |this: &mut Self, cx: &mut Context<Self>| {
            if !this.dialog.collapsed_categories.remove(&category_index) {
                this.dialog.collapsed_categories.insert(category_index);
            }
            cx.notify();
        };

        TreeViewItem::new(("settings-ui-navbar-category", category_index), title)
            .root_item(true)
            .expanded(expanded)
            .on_toggle(cx.listener(move |this, _, _, cx| toggle(this, cx)))
            .on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
            .into_any_element()
    }

    pub(crate) fn indent_nav_row(&self, page_index: usize, row: TreeViewItem) -> AnyElement {
        let under_heading = self
            .pages
            .get(page_index)
            .and_then(|page| category_position(page.title))
            .and_then(|(category_index, _)| CATEGORIES.get(category_index))
            .is_some_and(|category| !category.is_page);
        let under_general = self
            .pages
            .get(page_index)
            .is_some_and(|page| sub_page_label(page.title).is_some());
        div()
            .when(under_heading, |this| this.pl_3())
            .when(under_general, |this| this.pl_6())
            .child(row)
            .into_any_element()
    }

    /// Escape, once no dropdown has taken it.
    pub(crate) fn escape_dialog(
        &mut self,
        _: &menu::Cancel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_bar.read(cx).is_empty(cx) {
            self.cancel_dialog(window, cx);
        } else {
            self.clear_search(window, cx);
        }
    }

    pub(crate) fn apply_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog.notice = None;
        let user = after_user_writes(cx, {
            let writes = self.dialog.writes.clone();
            move |_| {
                async move {
                    let mut log = writes.0.borrow_mut();
                    log.user = None;
                    log.files.clear();
                }
                .boxed_local()
            }
        });
        let projects = after_project_writes(cx, {
            let writes = self.dialog.writes.clone();
            move |_| async move { writes.0.borrow_mut().projects.clear() }.boxed_local()
        });
        cx.spawn(async move |this, cx| {
            user.await.log_err();
            projects.await.log_err();
            this.update(cx, |_, cx| cx.notify()).log_err();
        })
        .detach();
    }

    pub(crate) fn cancel_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.restoring {
            return;
        }
        self.dialog.restoring = true;
        self.dialog.notice = None;
        cx.notify();

        // Who zooms to read a page wants to keep the zoom, so it is no change of the dialog.
        let keeps_zoom = zoom_actions(cx) != self.dialog.zoom_actions_before;
        let user = after_user_writes(cx, {
            let writes = self.dialog.writes.clone();
            move |cx| restore_user_file(writes, keeps_zoom, cx).boxed_local()
        });
        let files = after_user_writes(cx, {
            let writes = self.dialog.writes.clone();
            move |cx| async move { restore_other_files(writes, &cx).await }.boxed_local()
        });
        let projects = after_project_writes(cx, {
            let writes = self.dialog.writes.clone();
            move |mut cx| async move { restore_project_files(writes, &mut cx).await }.boxed_local()
        });

        cx.spawn_in(window, async move |this, cx| {
            let mut problems = Vec::new();
            match user.await {
                Ok(Ok(kept)) => problems.extend(kept),
                Ok(Err(error)) => problems.push(format!(
                    "Could not restore the user settings file: {error:#}"
                )),
                Err(error) => {
                    problems.push(format!("Could not restore the user settings file: {error}"))
                }
            }
            match files.await {
                Ok(file_problems) => problems.extend(file_problems),
                Err(error) => problems.push(format!("Could not restore the other files: {error}")),
            }
            match projects.await {
                Ok(project_problems) => problems.extend(project_problems),
                Err(error) => problems.push(format!(
                    "Could not restore the project settings files: {error}"
                )),
            }
            this.update_in(cx, |this, window, cx| {
                this.dialog.restoring = false;
                if problems.is_empty() {
                    window.remove_window();
                } else {
                    this.dialog.notice = Some(problems.join("\n").into());
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }

    pub(crate) fn render_dialog_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let restoring = self.dialog.restoring;

        h_flex()
            .id("settings-dialog-footer")
            .key_context("SettingsWindow")
            .on_action(cx.listener(Self::escape_dialog))
            // The handlers of the window are on the part above the footer.
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .tab_group()
            .tab_index(FOOTER_GROUP_TAB_INDEX)
            .flex_none()
            .w_full()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().panel_background)
            .child(div().flex_1().min_w_0().when_some(
                self.dialog.notice.clone(),
                |this, notice| {
                    this.child(
                        Label::new(notice)
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                    )
                },
            ))
            .child(
                Button::new("settings-dialog-ok", "OK")
                    .style(ButtonStyle::Filled)
                    .tab_index(0_isize)
                    .disabled(restoring)
                    // Every change is already in its file, so OK only closes. Closing by
                    // the title bar therefore means OK too: only Cancel asks to undo.
                    .on_click(cx.listener(|_, _, window, _| window.remove_window())),
            )
            .child(
                Button::new("settings-dialog-cancel", "Cancel")
                    .style(ButtonStyle::Outlined)
                    .tab_index(0_isize)
                    .disabled(restoring)
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx))),
            )
            .child(
                Button::new("settings-dialog-apply", "Apply")
                    .style(ButtonStyle::Outlined)
                    .tab_index(0_isize)
                    .disabled(restoring || !self.dialog.writes.has_changes())
                    .on_click(cx.listener(|this, _, _, cx| this.apply_dialog(cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU32, sync::Arc};

    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;
    use workspace::AppState;

    use super::*;
    use crate::{ProjectSettingsUpdateEntry, page_data, test::register_settings};

    const INITIAL: &str = "{\n  \"vim_mode\": false\n}\n";

    async fn open_dialog<'a>(
        initial: Option<&str>,
        cx: &'a mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<SettingsWindow>,
        &'a mut VisualTestContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(paths::config_dir().as_path())
            .await
            .expect("config directory");
        if let Some(initial) = initial {
            fs.insert_file(paths::settings_file(), initial.as_bytes().to_vec())
                .await;
        }
        cx.update(|cx| {
            <dyn Fs>::set_global(fs.clone(), cx);
            register_settings(cx);
            let queue = ProjectSettingsUpdateQueue::new(cx);
            cx.set_global(queue);
        });
        let (settings_window, cx) = cx.add_window_view(|window, cx| {
            let mut settings_window = SettingsWindow::test(window, cx);
            settings_window.build_filter_table();
            settings_window.build_navbar(cx);
            settings_window.dialog.observe_user_writes(window, cx);
            window.activate_window();
            settings_window
        });
        cx.run_until_parked();
        (fs, settings_window, cx)
    }

    fn set_vim_mode(enabled: bool, fs: &Arc<FakeFs>, cx: &mut VisualTestContext) {
        let fs: Arc<dyn Fs> = fs.clone();
        cx.update(|_, cx| {
            SettingsStore::global(cx).update_settings_file(fs, move |settings, _| {
                settings.vim_mode = Some(enabled);
            });
        });
        cx.run_until_parked();
    }

    async fn user_file(fs: &Arc<FakeFs>) -> Option<String> {
        fs.load(paths::settings_file()).await.ok()
    }

    async fn edit_elsewhere(text: &str, fs: &Arc<FakeFs>) {
        fs.atomic_write(paths::settings_file().clone(), text.to_string())
            .await
            .expect("external write");
    }

    fn cancel(settings_window: &Entity<SettingsWindow>, cx: &mut VisualTestContext) {
        settings_window.update_in(cx, |settings_window, window, cx| {
            settings_window.cancel_dialog(window, cx);
        });
        cx.run_until_parked();
    }

    fn window_count(cx: &mut VisualTestContext) -> usize {
        cx.read(|cx| cx.windows().len())
    }

    #[gpui::test]
    fn category_tree_covers_every_page_exactly_once(cx: &mut TestAppContext) {
        cx.update(|cx| {
            register_settings(cx);
            let app_state = AppState::test(cx);
            AppState::set_global(app_state, cx);
            let mut pages = crate::feather_pages::regroup(page_data::settings_data(cx))
                .iter()
                .map(|page| page.title)
                .collect::<Vec<_>>();
            let mut listed = CATEGORIES
                .iter()
                .flat_map(|category| category.pages.iter().copied())
                .collect::<Vec<_>>();
            pages.sort_unstable();
            listed.sort_unstable();
            assert_eq!(listed, pages);
            assert!(
                CATEGORIES
                    .iter()
                    .all(|category| !category.is_page || category.pages.len() == 1)
            );
        });
    }

    #[gpui::test]
    async fn tab_goes_through_the_buttons_below(cx: &mut TestAppContext) {
        let (_, _, cx) = open_dialog(Some(INITIAL), cx).await;
        let focused = |cx: &mut VisualTestContext| cx.update(|window, cx| window.focused(cx));
        // The footer is the last group, and Apply has nothing to do yet.
        cx.update(|window, cx| {
            window.blur(cx);
            window.focus_prev(cx);
        });
        cx.run_until_parked();
        let last_button = focused(cx);
        assert!(last_button.is_some());

        cx.dispatch_action(menu::SelectPrevious);
        cx.run_until_parked();
        assert_ne!(focused(cx), last_button);

        cx.dispatch_action(menu::SelectNext);
        cx.run_until_parked();
        assert_eq!(focused(cx), last_button);
    }

    #[gpui::test]
    async fn cancel_restores_the_settings_file(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        set_vim_mode(true, &fs, cx);
        assert!(settings_window.read_with(cx, |this, _| this.dialog.writes.has_changes()));

        cancel(&settings_window, cx);

        assert_eq!(user_file(&fs).await.as_deref(), Some(INITIAL));
        assert_eq!(window_count(cx), 0);
    }

    #[gpui::test]
    async fn cancel_keeps_a_zoom_by_key(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        cx.update(|_, cx| workspace::feather_zoom::init(fs.clone(), cx));
        set_vim_mode(true, &fs, cx);
        cx.dispatch_action(zed_actions::ZoomIdeIn);
        cx.run_until_parked();

        cancel(&settings_window, cx);

        let text = user_file(&fs).await.expect("the settings file");
        let settings: serde_json::Value =
            settings::parse_json_with_comments(&text).expect("settings");
        assert_eq!(settings["vim_mode"], serde_json::json!(false));
        assert_eq!(settings["ide_zoom"], serde_json::json!(110));
    }

    #[gpui::test]
    async fn cancel_removes_a_file_the_dialog_created(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(None, cx).await;
        set_vim_mode(true, &fs, cx);
        assert!(user_file(&fs).await.is_some());

        cancel(&settings_window, cx);

        assert_eq!(user_file(&fs).await, None);
    }

    #[gpui::test]
    async fn cancel_waits_for_pending_writes(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        settings_window.update_in(cx, |settings_window, window, cx| {
            SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), |settings, _| {
                settings.vim_mode = Some(true);
            });
            settings_window.cancel_dialog(window, cx);
        });
        cx.run_until_parked();

        assert_eq!(user_file(&fs).await.as_deref(), Some(INITIAL));
    }

    #[gpui::test]
    async fn cancel_after_apply_keeps_the_applied_part(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        set_vim_mode(true, &fs, cx);
        settings_window.update(cx, |this, cx| this.apply_dialog(cx));
        cx.run_until_parked();
        assert!(!settings_window.read_with(cx, |this, _| this.dialog.writes.has_changes()));
        assert_eq!(window_count(cx), 1);
        let applied = user_file(&fs).await;

        set_vim_mode(false, &fs, cx);
        assert_ne!(user_file(&fs).await, applied);
        cancel(&settings_window, cx);

        assert_eq!(user_file(&fs).await, applied);
    }

    #[gpui::test]
    async fn cancel_keeps_a_file_edited_elsewhere(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        set_vim_mode(true, &fs, cx);
        let foreign = "{ \"tab_size\": 3 }";
        edit_elsewhere(foreign, &fs).await;

        cancel(&settings_window, cx);

        assert_eq!(user_file(&fs).await.as_deref(), Some(foreign));
        assert!(settings_window.read_with(cx, |this, _| this.dialog.notice.is_some()));
        assert_eq!(window_count(cx), 1);

        cancel(&settings_window, cx);
        assert_eq!(user_file(&fs).await.as_deref(), Some(foreign));
        assert_eq!(window_count(cx), 0);
    }

    #[gpui::test]
    async fn an_edit_between_two_writes_is_not_discarded(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        set_vim_mode(true, &fs, cx);
        edit_elsewhere("{ \"tab_size\": 3 }", &fs).await;
        set_vim_mode(false, &fs, cx);
        let current = user_file(&fs).await;

        cancel(&settings_window, cx);

        assert_eq!(user_file(&fs).await, current);
        assert!(settings_window.read_with(cx, |this, _| this.dialog.notice.is_some()));
    }

    #[gpui::test]
    async fn escape_clears_the_search_before_it_cancels(cx: &mut TestAppContext) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        set_vim_mode(true, &fs, cx);
        settings_window.update_in(cx, |this, window, cx| {
            this.search_bar
                .update(cx, |editor, cx| editor.set_text("vim", window, cx));
            this.escape_dialog(&menu::Cancel, window, cx);
        });
        cx.run_until_parked();
        assert!(settings_window.read_with(cx, |this, cx| this.search_bar.read(cx).is_empty(cx)));
        assert_eq!(window_count(cx), 1);

        settings_window.update_in(cx, |this, window, cx| {
            this.escape_dialog(&menu::Cancel, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(user_file(&fs).await.as_deref(), Some(INITIAL));
        assert_eq!(window_count(cx), 0);
    }

    /// Opens the dialog and lets it create `.zed/settings.json` in `/project`.
    /// The project is returned because the files can be restored only while it is open.
    async fn create_project_file(
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<Project>,
        Entity<SettingsWindow>,
        &mut VisualTestContext,
    ) {
        let (fs, settings_window, cx) = open_dialog(Some(INITIAL), cx).await;
        fs.insert_tree("/project", json!({ "src": { "main.rs": "" } }))
            .await;
        let project = Project::test(fs.clone(), ["/project".as_ref()], cx).await;
        let (worktree_id, worktree) = project.read_with(cx, |project, cx| {
            let worktree = project.worktrees(cx).next().expect("one worktree");
            (worktree.read(cx).id(), worktree.downgrade())
        });
        let entry = ProjectSettingsUpdateEntry {
            worktree_id,
            rel_path: RelPath::from_unix_str(".zed/settings.json")
                .expect("valid path")
                .into_arc(),
            settings_window: settings_window.downgrade(),
            project: project.downgrade(),
            worktree,
            update: Box::new(|content, _| {
                content.project.all_languages.defaults.tab_size = NonZeroU32::new(4);
            }),
        };
        cx.update(|_, cx| ProjectSettingsUpdateQueue::enqueue(cx, entry));
        cx.run_until_parked();
        assert!(
            fs.load("/project/.zed/settings.json".as_ref())
                .await
                .is_ok()
        );
        (fs, project, settings_window, cx)
    }

    #[gpui::test]
    async fn cancel_removes_a_created_project_file(cx: &mut TestAppContext) {
        let (fs, _project, settings_window, cx) = create_project_file(cx).await;

        cancel(&settings_window, cx);

        assert!(!fs.is_dir("/project/.zed".as_ref()).await);
        assert_eq!(window_count(cx), 0);
    }

    #[gpui::test]
    async fn cancel_keeps_another_file_beside_a_created_project_file(cx: &mut TestAppContext) {
        let (fs, _project, settings_window, cx) = create_project_file(cx).await;
        // Not run until parked afterwards: the worktree must not have seen the file.
        fs.insert_file("/project/.zed/tasks.json", b"[]".to_vec())
            .await;

        cancel(&settings_window, cx);

        assert!(
            fs.load("/project/.zed/settings.json".as_ref())
                .await
                .is_err()
        );
        assert_eq!(
            fs.load("/project/.zed/tasks.json".as_ref())
                .await
                .ok()
                .as_deref(),
            Some("[]")
        );
        assert_eq!(window_count(cx), 0);
    }
}
