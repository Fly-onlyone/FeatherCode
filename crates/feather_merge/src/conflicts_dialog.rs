//! The list of the files with conflicts. It stays open until every file is resolved, and then
//! offers to finish what Git was doing.

use crate::{
    ExtendSelectionDown, ExtendSelectionUp, SelectAllFiles,
    merge_window::{self, MergeTarget, resolve},
    versions::is_edited_by_hand,
};
use anyhow::Result;
use collections::HashSet;
use file_icons::FileIcons;
use git::{
    feather_operations::{GitOperation, OperationOutcome},
    repository::{
        ConflictResolution, ConflictSide, ConflictVersions, ConflictedFile, Conflicts,
        ExpectedFile, RepoPath, ResolveOutcome, SideChange, StagedVersion, UnfinishedOperation,
    },
};
use gpui::{
    AnyElement, App, AsyncApp, ClickEvent, Context, DismissEvent, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, PromptLevel, Render, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, WeakEntity, Window, uniform_list,
};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use notifications::status_toast::StatusToast;
use project::{Project, git_store::Repository};
use std::ops::Range;
use ui::{
    Checkbox, Metrics, ToggleState, Tooltip, WithScrollbar as _, focus_ring_color, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

const MOST_NAMED_FILES: usize = 12;
const STATUS_WIDTH: Rems = rems(9.);

/// The conflicts of one repository. It stays in the list without files while its operation waits.
struct Source {
    repository: Entity<Repository>,
    conflicts: Conflicts,
}

type FileKey = (EntityId, RepoPath);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Folder(SharedString),
    File { source: usize, file: usize },
}

pub struct ConflictsDialog {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    sources: Vec<Source>,
    rows: Vec<Row>,
    selected: HashSet<FileKey>,
    /// The file that the keyboard moves from, and where a selection of several files began.
    cursor: Option<FileKey>,
    anchor: Option<FileKey>,
    is_grouped_by_directory: bool,
    busy: Option<&'static str>,
    pub(crate) notice: Option<(SharedString, Color)>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    reload: Task<()>,
}

impl ConflictsDialog {
    /// Shows every conflict of the project, or says that there is none.
    pub fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        let project = workspace.project().clone();
        cx.spawn_in(window, async move |workspace, cx| {
            let sources = read_sources(&project, cx).await;
            workspace.update_in(cx, |workspace, window, cx| match sources {
                Ok(sources) if has_files(&sources) => {
                    Self::open(workspace, project, sources, window, cx);
                }
                Ok(_) => show_toast(workspace, "There are no conflicts.", cx),
                Err(error) => {
                    workspace.show_error(format!("The conflicts cannot be read: {error:#}"), cx);
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Opens the dialog when a job of this window stopped at conflicts.
    pub(crate) fn show_after_job(
        workspace: &mut Workspace,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if let Some(dialog) = workspace.active_modal::<Self>(cx) {
            dialog.update(cx, |dialog, cx| dialog.reload(cx));
            return;
        }
        if !workspace.project().read(cx).is_local() {
            return;
        }
        let project = workspace.project().clone();
        cx.spawn_in(window, async move |workspace, cx| {
            if read_conflicts(&repository, cx).await?.files.is_empty() {
                return Ok(());
            }
            let sources = read_sources(&project, cx).await?;
            workspace.update_in(cx, |workspace, window, cx| {
                if has_files(&sources) {
                    Self::open(workspace, project, sources, window, cx);
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn open(
        workspace: &mut Workspace,
        project: Entity<Project>,
        sources: Vec<Source>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if let Some(dialog) = workspace.active_modal::<Self>(cx) {
            dialog.update(cx, |dialog, cx| dialog.set_sources(sources, cx));
            return;
        }
        let handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, |_, cx| {
            let mut this = Self {
                workspace: handle,
                project,
                sources: Vec::new(),
                rows: Vec::new(),
                selected: HashSet::default(),
                cursor: None,
                anchor: None,
                is_grouped_by_directory: false,
                busy: None,
                notice: None,
                scroll_handle: UniformListScrollHandle::new(),
                focus_handle: cx.focus_handle(),
                reload: Task::ready(()),
            };
            this.set_sources(sources, cx);
            this
        });
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let project = self.project.clone();
        self.reload = cx.spawn(async move |this, cx| {
            let sources = read_sources(&project, cx).await;
            this.update(cx, |this, cx| match sources {
                Ok(sources) => this.set_sources(sources, cx),
                Err(error) => {
                    this.show_problem(format!("The conflicts cannot be read: {error:#}"), cx);
                }
            })
            .ok();
        });
    }

    fn set_sources(&mut self, sources: Vec<Source>, cx: &mut Context<Self>) {
        // An operation that waits for another reason is not the business of this dialog.
        let known: HashSet<EntityId> = self
            .sources
            .iter()
            .map(|source| source.repository.entity_id())
            .collect();
        self.sources = sources
            .into_iter()
            .filter(|source| {
                !source.conflicts.files.is_empty()
                    || (source.conflicts.operation.is_some()
                        && known.contains(&source.repository.entity_id()))
            })
            .collect();
        if self.sources.is_empty() {
            self.workspace
                .update(cx, |workspace, cx| {
                    show_toast(workspace, "All conflicts have been resolved.", cx);
                })
                .log_err();
            cx.emit(DismissEvent);
            return;
        }
        self.rebuild_rows(cx);
    }

    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let has_several_sources = self.has_several_sources();
        let mut rows = Vec::new();
        for (source_index, source) in self.sources.iter().enumerate() {
            let mut files = source
                .conflicts
                .files
                .iter()
                .enumerate()
                .map(|(index, file)| (folder_of(&file.path), index))
                .collect::<Vec<_>>();
            if !self.is_grouped_by_directory {
                rows.extend(files.into_iter().map(|(_, file)| Row::File {
                    source: source_index,
                    file,
                }));
                continue;
            }
            files.sort();
            let name = source.repository.read(cx).display_name();
            let mut last_folder = None;
            for (folder, file) in files {
                if last_folder.as_ref() != Some(&folder) {
                    rows.push(Row::Folder(
                        match (has_several_sources, folder.is_empty()) {
                            (true, true) => name.clone(),
                            (true, false) => format!("{name}/{folder}").into(),
                            (false, true) => name.clone(),
                            (false, false) => folder.clone().into(),
                        },
                    ));
                    last_folder = Some(folder);
                }
                rows.push(Row::File {
                    source: source_index,
                    file,
                });
            }
        }
        self.rows = rows;

        let keys = self.keys();
        self.selected.retain(|key| keys.contains(key));
        for place in [&mut self.cursor, &mut self.anchor] {
            if place.as_ref().is_some_and(|key| !keys.contains(key)) {
                *place = None;
            }
        }
        if self.cursor.is_none()
            && let Some(first) = keys.first()
        {
            self.select_only(first.clone());
        }
        cx.notify();
    }

    fn has_several_sources(&self) -> bool {
        self.sources.len() > 1
    }

    fn file(&self, row: &Row) -> Option<(&Source, &ConflictedFile)> {
        let Row::File { source, file } = row else {
            return None;
        };
        let source = self.sources.get(*source)?;
        Some((source, source.conflicts.files.get(*file)?))
    }

    fn key(&self, row: &Row) -> Option<FileKey> {
        let (source, file) = self.file(row)?;
        Some((source.repository.entity_id(), file.path.clone()))
    }

    /// The files in the order of the list.
    fn keys(&self) -> Vec<FileKey> {
        self.rows.iter().filter_map(|row| self.key(row)).collect()
    }

    fn selected_files(&self) -> Vec<(Entity<Repository>, ConflictedFile)> {
        self.rows
            .iter()
            .filter(|row| {
                self.key(row)
                    .is_some_and(|key| self.selected.contains(&key))
            })
            .filter_map(|row| {
                let (source, file) = self.file(row)?;
                Some((source.repository.clone(), file.clone()))
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn file_names(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|row| Some(self.file(row)?.1.path.as_unix_str().to_string()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    // The selection

    fn select_only(&mut self, key: FileKey) {
        self.selected.clear();
        self.selected.insert(key.clone());
        self.anchor = Some(key.clone());
        self.cursor = Some(key);
    }

    /// Selects from where the selection began to `key`.
    fn select_up_to(&mut self, key: FileKey) {
        let keys = self.keys();
        let position = |key: &FileKey| keys.iter().position(|other| other == key);
        let anchor = self.anchor.as_ref().and_then(position);
        let (Some(anchor), Some(target)) = (anchor, position(&key)) else {
            self.select_only(key);
            return;
        };
        self.selected = keys
            .get(anchor.min(target)..=anchor.max(target))
            .unwrap_or_default()
            .iter()
            .cloned()
            .collect();
        self.cursor = Some(key);
    }

    pub(crate) fn click(&mut self, index: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        let Some(key) = self.rows.get(index).and_then(|row| self.key(row)) else {
            return;
        };
        let modifiers = event.modifiers();
        if modifiers.shift {
            self.select_up_to(key);
        } else if modifiers.secondary(cx) {
            if !self.selected.remove(&key) {
                self.selected.insert(key.clone());
            }
            self.anchor = Some(key.clone());
            self.cursor = Some(key);
        } else {
            self.select_only(key);
        }
        cx.notify();
    }

    fn move_cursor(&mut self, step: isize, extends: bool, cx: &mut Context<Self>) {
        let keys = self.keys();
        let current = self
            .cursor
            .as_ref()
            .and_then(|cursor| keys.iter().position(|key| key == cursor))
            .unwrap_or_default();
        let last = keys.len().saturating_sub(1);
        let Some(key) = keys.get(current.saturating_add_signed(step).min(last)) else {
            return;
        };
        if extends {
            self.select_up_to(key.clone());
        } else {
            self.select_only(key.clone());
        }
        let position = self
            .rows
            .iter()
            .position(|row| self.key(row) == self.cursor);
        if let Some(position) = position {
            self.scroll_handle
                .scroll_to_item(position, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(1, false, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(-1, false, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(isize::MIN, false, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(isize::MAX, false, cx);
    }

    fn extend_up(&mut self, _: &ExtendSelectionUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(-1, true, cx);
    }

    fn extend_down(&mut self, _: &ExtendSelectionDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(1, true, cx);
    }

    pub(crate) fn select_all(
        &mut self,
        _: &SelectAllFiles,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = self.keys().into_iter().collect();
        cx.notify();
    }

    // Resolving

    fn show_problem(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some((text.into(), Color::Error));
        cx.notify();
    }

    pub(crate) fn accept(
        &mut self,
        side: ConflictSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = self.selected_files();
        if self.busy.is_some() || files.is_empty() {
            return;
        }
        self.busy = Some(match side {
            ConflictSide::Yours => "Accepting yours…",
            ConflictSide::Theirs => "Accepting theirs…",
        });
        self.notice = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let mut checked = Vec::new();
                let mut edited = Vec::new();
                for (repository, file) in files {
                    let (expected, is_edited) = check_file(&repository, &file, cx).await?;
                    if is_edited {
                        edited.push(file.path.as_unix_str().to_string());
                    }
                    checked.push((repository, file, expected));
                }
                if !edited.is_empty() {
                    let answer = cx.update(|window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            "Overwrite your edits?",
                            Some(&format!(
                                "These files were edited after the conflict:\n{}\n\nAccepting \
                                 one side as a whole loses these edits.",
                                name_files(&edited)
                            )),
                            &["Discard and Accept", "Cancel"],
                            cx,
                        )
                    })?;
                    if answer.await != Ok(0) {
                        return anyhow::Ok(());
                    }
                }
                for (repository, file, expected) in checked {
                    let name = file.path.as_unix_str().to_string();
                    let resolution = ConflictResolution::Take(side);
                    let outcome = resolve(&repository, file, resolution, expected, cx).await?;
                    anyhow::ensure!(
                        outcome == ResolveOutcome::Resolved,
                        "{name} was changed at the same time. Look at it and try again."
                    );
                }
                Ok(())
            }
            .await;
            this.update(cx, |this, cx| {
                this.busy = None;
                if let Err(error) = result {
                    this.show_problem(format!("{error:#}"), cx);
                }
                this.reload(cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// The file at the cursor, when it is a file with text on both sides as far as the index says.
    fn file_to_merge(&self) -> Option<(&Source, &ConflictedFile)> {
        let cursor = self.cursor.as_ref()?;
        self.rows
            .iter()
            .find(|row| self.key(row).as_ref() == Some(cursor))
            .and_then(|row| self.file(row))
            .filter(|(_, file)| {
                [&file.yours, &file.theirs]
                    .into_iter()
                    .all(|version| version.as_ref().is_some_and(StagedVersion::is_regular_file))
            })
    }

    pub(crate) fn merge(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.is_resolved() {
            self.continue_operation(window, cx);
            return;
        }
        let Some((source, file)) = self.file_to_merge() else {
            self.show_problem(
                "This file can only be taken from one side. Accept yours or theirs.",
                cx,
            );
            return;
        };
        let (yours_title, theirs_title) = titles(&source.conflicts);
        let target = MergeTarget {
            project: self.project.clone(),
            repository: source.repository.clone(),
            file: file.clone(),
            yours_title,
            theirs_title,
        };
        let name = file.path.as_unix_str().to_string();
        self.busy = Some("Loading revisions…");
        self.notice = None;
        cx.notify();
        let this = cx.weak_entity();
        let opened = merge_window::open(
            target,
            move |cx| {
                // The dialog can be closed while the window is still open.
                this.update(cx, |this, cx| this.reload(cx)).ok();
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let result = opened.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(None) => {}
                    Ok(Some(reason)) => {
                        this.notice = Some((
                            format!("{name}: {}", reason.reason()).into(),
                            Color::Warning,
                        ));
                    }
                    Err(error) => {
                        this.show_problem(format!("{name} cannot be merged: {error:#}"), cx);
                        this.reload(cx);
                    }
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    // Finishing

    /// Whether every file is resolved and only the operation itself waits.
    pub(crate) fn is_resolved(&self) -> bool {
        !has_files(&self.sources)
    }

    fn waiting_operation(&self) -> Option<(Entity<Repository>, UnfinishedOperation)> {
        self.sources
            .iter()
            .find_map(|source| Some((source.repository.clone(), source.conflicts.operation?)))
    }

    fn continue_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.is_resolved() {
            return;
        }
        let Some((repository, operation)) = self.waiting_operation() else {
            return;
        };
        self.busy = Some("Continuing…");
        self.notice = None;
        cx.notify();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            Workspace::save_automatically_first(&workspace, cx).await;
            let result = repository
                .update(cx, |repository, cx| {
                    repository.run_git_operation(GitOperation::Continue, cx)
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = None;
                this.report_continued(operation, result, cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn report_continued(
        &mut self,
        operation: UnfinishedOperation,
        result: Result<OperationOutcome>,
        cx: &mut Context<Self>,
    ) {
        let name = operation.name();
        match result {
            Ok(OperationOutcome::Done { .. }) => {
                self.workspace
                    .update(cx, |workspace, cx| {
                        show_toast(workspace, format!("Finished the {name}."), cx);
                    })
                    .log_err();
                if !self.has_several_sources() {
                    cx.emit(DismissEvent);
                    return;
                }
            }
            Ok(OperationOutcome::Stopped { operation, message }) => {
                if operation.conflicted_files.is_empty() {
                    self.show_problem(format!("Git stopped the {name} again: {message}"), cx);
                } else {
                    self.notice = Some((
                        "The next commit has conflicts as well.".into(),
                        Color::Warning,
                    ));
                }
            }
            Ok(OperationOutcome::WouldOverwrite { files, .. }) => self.show_problem(
                format!(
                    "Your uncommitted changes are in the way:\n{}",
                    name_files(&files)
                ),
                cx,
            ),
            Ok(OperationOutcome::StillInConflict { files }) => self.show_problem(
                format!("Some files still have conflicts:\n{}", name_files(&files)),
                cx,
            ),
            Err(error) => {
                self.show_problem(format!("The {name} could not continue: {error:#}"), cx);
            }
        }
        self.reload(cx);
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    // Drawing

    /// The name of a side, when all repositories agree on it.
    fn column_title(&self, title: &'static str, name: fn(&Conflicts) -> &Option<String>) -> String {
        let mut names = self.sources.iter().map(|source| name(&source.conflicts));
        match names.next() {
            Some(Some(first)) if names.all(|name| name.as_ref() == Some(first)) => {
                format!("{title} ({first})")
            }
            _ => title.to_string(),
        }
    }

    fn render_description(&self, cx: &App) -> impl IntoElement {
        let has_several_sources = self.has_several_sources();
        v_flex().children(self.sources.iter().map(|source| {
            let description = match (&source.conflicts.operation, source.conflicts.files.len()) {
                (Some(operation), 0) => format!(
                    "All conflicts have been resolved. The {} can continue.",
                    operation.name()
                ),
                _ => source.conflicts.description.clone(),
            };
            let text = if has_several_sources {
                format!(
                    "{}: {description}",
                    source.repository.read(cx).display_name()
                )
            } else {
                description
            };
            Label::new(text)
        }))
    }

    fn render_header(&self, cx: &App) -> impl IntoElement {
        let title = |text: String| {
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate()
        };
        h_flex()
            .h(Metrics::get(cx).row_height.rems())
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(div().flex_1().child(title("Name".into())))
            .child(div().w(STATUS_WIDTH).child(title(
                self.column_title("Yours", |conflicts| &conflicts.yours),
            )))
            .child(div().w(STATUS_WIDTH).child(title(
                self.column_title("Theirs", |conflicts| &conflicts.theirs),
            )))
    }

    fn render_row(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let metrics = Metrics::get(cx);
        let row = self.rows.get(index)?;
        let (source, file) = match row {
            Row::Folder(folder) => {
                return Some(
                    h_flex()
                        .h(metrics.row_height.rems())
                        .px_2()
                        .gap(metrics.row_icon_gap.rems())
                        .child(
                            Icon::new(IconName::Folder)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(Label::new(folder.clone()).color(Color::Muted).truncate())
                        .into_any_element(),
                );
            }
            Row::File { .. } => self.file(row)?,
        };
        let key = self.key(row)?;
        let is_selected = self.selected.contains(&key);
        let is_focused = self.cursor.as_ref() == Some(&key) && self.focus_handle.is_focused(window);
        let path = file.path.as_std_path();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder = (!self.is_grouped_by_directory)
            .then(|| {
                let folder = folder_of(&file.path);
                if !self.has_several_sources() {
                    return folder;
                }
                let repository = source.repository.read(cx).display_name();
                if folder.is_empty() {
                    repository.to_string()
                } else {
                    format!("{repository}/{folder}")
                }
            })
            .filter(|folder| !folder.is_empty());
        let status = |side: ConflictSide| {
            let (text, color) = match file.change(side) {
                SideChange::Modified => ("Modified", Color::Modified),
                SideChange::Added => ("Added", Color::Created),
                SideChange::Deleted => ("Deleted", Color::Deleted),
                SideChange::Missing => ("Not There", Color::Muted),
            };
            div()
                .w(STATUS_WIDTH)
                .flex_none()
                .child(Label::new(text).size(LabelSize::Small).color(color))
        };
        let colors = cx.theme().colors();
        let (hover, selection) = (colors.element_hover, colors.element_selected);
        Some(
            h_flex()
                .id(("conflicted-file", index))
                .w_full()
                .h(metrics.row_height.rems())
                .px_2()
                .gap_2()
                .when(is_selected, |this| this.bg(selection))
                .when(!is_selected, |this| this.hover(|style| style.bg(hover)))
                .border_1()
                .border_color(if is_focused {
                    focus_ring_color(cx)
                } else {
                    gpui::transparent_black()
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .when(self.is_grouped_by_directory, |this| this.pl_4())
                        .gap(metrics.row_icon_gap.rems())
                        .children(FileIcons::get_icon(path, cx).map(|icon| {
                            div().flex_none().child(
                                Icon::from_path(icon)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                        }))
                        // A name that is too long loses its middle, so that its end stays.
                        .child(
                            div()
                                .id("file-name")
                                .min_w_0()
                                .tooltip(Tooltip::text(SharedString::from(name.clone())))
                                .child(Label::new(name).truncate_middle()),
                        )
                        .children(folder.map(|folder| {
                            div().flex_1().min_w_0().child(
                                Label::new(folder)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate_start(),
                            )
                        })),
                )
                .child(status(ConflictSide::Yours))
                .child(status(ConflictSide::Theirs))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.click(index, event, cx);
                    if event.click_count() > 1 {
                        this.merge(&Confirm, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ConflictsList")
            .track_focus(&self.focus_handle)
            .h(rems(18.))
            .border_1()
            .border_color(cx.theme().colors().border)
            .rounded_sm()
            .overflow_hidden()
            .child(self.render_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "conflicted-files",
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
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
    }

    fn render_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_busy = self.busy.is_some();
        let is_resolved = self.is_resolved();
        let has_selection = !self.selected.is_empty();
        let can_merge = self.file_to_merge().is_some();
        let gap = Metrics::get(cx).dialog_button_gap.rems();
        let primary = if is_resolved {
            let name = match self.waiting_operation() {
                Some((_, UnfinishedOperation::Merge)) => "Continue Merge",
                Some((_, UnfinishedOperation::Rebase)) => "Continue Rebase",
                Some((_, UnfinishedOperation::CherryPick)) => "Continue Cherry-Pick",
                Some((_, UnfinishedOperation::Revert)) | None => "Continue Revert",
            };
            Button::new("continue", name).disabled(is_busy)
        } else {
            Button::new("merge", "Merge…")
                .disabled(is_busy || !can_merge)
                .tooltip(Tooltip::text(if can_merge {
                    "Merge the file from its three versions"
                } else {
                    "This file can only be taken from one side"
                }))
        };
        h_flex()
            .gap(gap)
            .when(!is_resolved, |this| {
                this.child(
                    Button::new("accept-yours", "Accept Yours")
                        .for_dialog()
                        .tab_index(0isize)
                        .disabled(is_busy || !has_selection)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.accept(ConflictSide::Yours, window, cx);
                        })),
                )
                .child(
                    Button::new("accept-theirs", "Accept Theirs")
                        .for_dialog()
                        .tab_index(0isize)
                        .disabled(is_busy || !has_selection)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.accept(ConflictSide::Theirs, window, cx);
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("close", "Close")
                    .for_dialog()
                    .tab_index(0isize)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
            )
            .child(
                primary
                    .for_dialog()
                    .style(ButtonStyle::Filled)
                    .tab_index(0isize)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.merge(&Confirm, window, cx);
                    })),
            )
    }
}

impl EventEmitter<DismissEvent> for ConflictsDialog {}
impl ModalView for ConflictsDialog {}

impl Focusable for ConflictsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConflictsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let is_grouped = self.is_grouped_by_directory;
        let status = self
            .busy
            .map(|busy| (SharedString::from(busy), Color::Muted))
            .or_else(|| self.notice.clone());
        v_flex()
            .key_context("ConflictsDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::merge))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::extend_up))
            .on_action(cx.listener(Self::extend_down))
            .on_action(cx.listener(Self::select_all))
            .elevation_3(cx)
            .w(rems(50.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .child(Headline::new("Conflicts").size(HeadlineSize::XSmall))
            .child(self.render_description(cx))
            .child(self.render_list(window, cx))
            .child(
                Checkbox::new("group-by-directory", ToggleState::from(is_grouped))
                    .label("Group by directory")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.is_grouped_by_directory = state.selected();
                        this.rebuild_rows(cx);
                    })),
            )
            .children(status.map(|(text, color)| {
                div()
                    .id("conflicts-status")
                    .max_h(rems(8.))
                    .overflow_y_scroll()
                    .child(Label::new(text).size(LabelSize::Small).color(color))
            }))
            .child(self.render_buttons(cx))
    }
}

fn has_files(sources: &[Source]) -> bool {
    sources
        .iter()
        .any(|source| !source.conflicts.files.is_empty())
}

async fn read_conflicts(repository: &Entity<Repository>, cx: &mut AsyncApp) -> Result<Conflicts> {
    repository
        .update(cx, |repository, _| {
            repository.feather_job("read conflicts", None, |git, environment| async move {
                git.conflicts(&environment).await
            })
        })
        .await?
}

/// Every repository of the project, also those without conflicts.
async fn read_sources(project: &Entity<Project>, cx: &mut AsyncApp) -> Result<Vec<Source>> {
    let mut repositories = project.read_with(cx, |project, cx| {
        project
            .repositories(cx)
            .values()
            .map(|repository| {
                let path = repository.read(cx).work_directory_abs_path.clone();
                (path, repository.clone())
            })
            .collect::<Vec<_>>()
    });
    repositories.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut sources = Vec::new();
    let mut problem = None;
    for (_, repository) in repositories {
        match read_conflicts(&repository, cx).await {
            Ok(conflicts) => sources.push(Source {
                repository,
                conflicts,
            }),
            // One folder that is no repository any more must not hide the others.
            Err(error) => problem = Some(error),
        }
    }
    match problem {
        Some(problem) if !has_files(&sources) => Err(problem),
        Some(problem) => {
            log::error!("failed to read the conflicts of a repository: {problem:#}");
            Ok(sources)
        }
        None => Ok(sources),
    }
}

/// What the file has to be when it is overwritten, and whether that would lose work.
async fn check_file(
    repository: &Entity<Repository>,
    file: &ConflictedFile,
    cx: &mut AsyncApp,
) -> Result<(ExpectedFile, bool)> {
    let path = file.path.clone();
    repository
        .update(cx, |repository, cx| repository.save_open_files(&[path], cx))
        .await?;
    let file = file.clone();
    let versions = repository
        .update(cx, |repository, _| {
            repository.feather_job("read conflicts", None, move |git, environment| async move {
                git.conflict_versions(&file, &environment).await
            })
        })
        .await??;
    Ok(match versions {
        ConflictVersions::Loaded(contents) => {
            let is_edited = is_edited_by_hand(&contents);
            (ExpectedFile::Content(contents.working_file), is_edited)
        }
        ConflictVersions::TooLong => (ExpectedFile::Anything, false),
    })
}

fn titles(conflicts: &Conflicts) -> (SharedString, SharedString) {
    let theirs = conflicts.theirs.as_deref().unwrap_or("the other side");
    let changes = format!("Changes from {theirs}");
    match conflicts.operation {
        Some(UnfinishedOperation::Merge | UnfinishedOperation::Rebase) => (
            match &conflicts.yours {
                Some(yours) => format!("Your version, branch {yours}").into(),
                None => "Your version".into(),
            },
            changes.into(),
        ),
        Some(UnfinishedOperation::CherryPick) => (
            "Local Changes".into(),
            format!("Changes from cherry-pick {theirs}").into(),
        ),
        Some(UnfinishedOperation::Revert) => {
            ("Local Changes".into(), format!("Version {theirs}").into())
        }
        None => ("Local Changes".into(), changes.into()),
    }
}

fn folder_of(path: &RepoPath) -> String {
    path.parent()
        .map(|folder| folder.as_unix_str().to_string())
        .unwrap_or_default()
}

fn name_files(files: &[String]) -> String {
    let mut names = files
        .iter()
        .take(MOST_NAMED_FILES)
        .cloned()
        .collect::<Vec<_>>();
    if files.len() > MOST_NAMED_FILES {
        names.push(format!("and {} more", files.len() - MOST_NAMED_FILES));
    }
    names.join("\n")
}

fn show_toast(
    workspace: &mut Workspace,
    text: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let toast = StatusToast::new(text, cx, |this, _| {
        this.icon(
            Icon::new(IconName::GitMergeConflict)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
    });
    workspace.toggle_status_toast(toast, cx);
}

#[cfg(test)]
mod tests;
