//! The differences of one file in a tab. The one that the Commit window opens has a checkbox for
//! each chunk and each line, which are the same ticks as in the list of changes. It never touches
//! Git's index. The left side is what Git has and cannot be edited, the right side is the file.

use crate::{
    CompareNextFile, ComparePreviousFile, JumpToSource, ToggleChunkIncluded, ToggleFileIncluded,
    ToggleLinesIncluded, ToggleUnchangedLines,
    changes::{ChangedLine, Changes},
    commit_panel::CommitPanel,
};
use anyhow::{Context as _, Result, ensure};
use buffer_diff::{
    BufferDiff, BufferDiffEvent, DiffHunkStatus, DiffViewOptions, HighlightedDifferences,
    IgnoredWhitespace, RestoreDiffOperations,
};
use db::kvp::KeyValueStore;
use editor::{
    Addon, DefaultDiffHunkRenderer, DiffHunkRenderer, DiffStyleControls, Direction, Editor,
    EditorEvent, EditorSettings, GutterChecks, RowInfo, SplittableEditor,
    actions::{GoToHunk, GoToPreviousHunk},
};
use gpui::{
    Anchor as Corner, AnyElement, App, Context, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, MouseButton, Pixels, Render, SharedString, Subscription, Task, TaskExt as _,
    WeakEntity, Window, px,
};
use language::{
    Anchor, Buffer, BufferEvent, BufferId, Capability, HighlightedText, OffsetRangeExt as _, Point,
    ToPoint as _,
};
use multi_buffer::{MultiBuffer, MultiBufferRow, excerpt_context_lines};
use project::{Project, ProjectPath};
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use std::{
    any::{Any, TypeId},
    cell::Cell,
    ops::Range,
    path::Path,
    rc::Rc,
    sync::Arc,
};
use ui::{Checkbox, ContextMenu, Divider, PopoverMenu, ToggleState, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Item, ItemHandle as _, ItemNavHistory, ToolbarItemLocation, Workspace,
    item::{ItemEvent, SaveOptions},
    searchable::SearchableItemHandle,
};

const NAMESPACE: &str = "feather_diff_viewer";
const PREFERENCES: &str = "preferences";
const CHECK_SIZE: Pixels = px(20.);

/// What the user chose last. It holds for every diff that is opened afterwards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Preferences {
    #[serde(default)]
    ignored: Ignored,
    #[serde(default)]
    highlighted: Highlighted,
    /// Without a choice, the setting for the diff of a file decides.
    #[serde(default)]
    shows_whole_file: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Ignored {
    #[default]
    Nothing,
    SurroundingWhitespace,
    Whitespace,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Highlighted {
    Lines,
    #[default]
    Words,
    Characters,
}

impl Ignored {
    const ALL: [Self; 3] = [Self::Nothing, Self::SurroundingWhitespace, Self::Whitespace];

    fn label(self) -> &'static str {
        match self {
            Self::Nothing => "None",
            Self::SurroundingWhitespace => "Trim Whitespaces",
            Self::Whitespace => "Whitespaces",
        }
    }
}

impl Highlighted {
    const ALL: [Self; 3] = [Self::Words, Self::Lines, Self::Characters];

    fn label(self) -> &'static str {
        match self {
            Self::Lines => "Lines",
            Self::Words => "Words",
            Self::Characters => "Characters",
        }
    }
}

impl Preferences {
    fn load(cx: &App) -> Self {
        KeyValueStore::global(cx)
            .scoped(NAMESPACE)
            .read(PREFERENCES)
            .log_err()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).log_err())
            .unwrap_or_default()
    }

    fn view_options(self) -> DiffViewOptions {
        DiffViewOptions {
            ignored_whitespace: match self.ignored {
                Ignored::Nothing => IgnoredWhitespace::None,
                Ignored::SurroundingWhitespace => IgnoredWhitespace::Surrounding,
                Ignored::Whitespace => IgnoredWhitespace::All,
            },
            highlighted: match self.highlighted {
                Highlighted::Lines => HighlightedDifferences::Lines,
                Highlighted::Words => HighlightedDifferences::Words,
                Highlighted::Characters => HighlightedDifferences::Characters,
            },
        }
    }
}

/// What the file on disk is compared with.
#[derive(Clone)]
pub(crate) enum DiffSource {
    /// The last commit. `path` is the one by which the changes know the file.
    LastCommit {
        path: String,
        changes: Entity<Changes>,
        panel: WeakEntity<CommitPanel>,
    },
    /// Any other version, `None` when it does not have the file.
    Version {
        label: SharedString,
        text: Option<Arc<str>>,
    },
}

impl DiffSource {
    fn is_same_file(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::LastCommit { path, .. }, Self::LastCommit { path: other, .. }) => path == other,
            _ => false,
        }
    }
}

pub(crate) struct CommitDiff {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    project_path: ProjectPath,
    source: DiffSource,
    buffer: Entity<Buffer>,
    /// The project's own diff with the last commit, which knows when that changes.
    _committed: Option<Entity<BufferDiff>>,
    diff: Entity<BufferDiff>,
    base_text: Option<Arc<str>>,
    editor: Entity<SplittableEditor>,
    preferences: Preferences,
    is_split: Rc<Cell<bool>>,
    /// The user asked for a difference behind the last one, and the next time goes to the next file.
    hint: Option<(Direction, SharedString)>,
    recompute: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the differences of a file, in the tab of the Commit window when it is about the last
/// commit. That tab saves its file before it shows another one.
pub(crate) fn open_diff(
    project_path: ProjectPath,
    source: DiffSource,
    is_focused: bool,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let Some(workspace) = workspace.upgrade() else {
        return Task::ready(Ok(()));
    };
    let replaced = matches!(source, DiffSource::LastCommit { .. })
        .then(|| commit_diff_tab(workspace.read(cx), cx))
        .flatten();
    if let Some(open) = &replaced
        && open.read(cx).source.is_same_file(&source)
    {
        workspace.update(cx, |workspace, cx| {
            workspace.activate_item(open, true, is_focused, window, cx);
        });
        return Task::ready(Ok(()));
    }
    open_in_place_of(
        replaced,
        project_path,
        source,
        is_focused,
        workspace,
        window,
        cx,
    )
}

/// The tab that shows the changes since the last commit.
pub(crate) fn commit_diff_tab(workspace: &Workspace, cx: &App) -> Option<Entity<CommitDiff>> {
    workspace
        .items_of_type::<CommitDiff>(cx)
        .find(|diff| matches!(diff.read(cx).source, DiffSource::LastCommit { .. }))
}

fn open_in_place_of(
    replaced: Option<Entity<CommitDiff>>,
    project_path: ProjectPath,
    source: DiffSource,
    is_focused: bool,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let project = workspace.read(cx).project().clone();
    let saved = replaced
        .as_ref()
        .map(|replaced| replaced.update(cx, |replaced, cx| replaced.save_before_leaving(cx)));
    window.spawn(cx, async move |cx| {
        if let Some(saved) = saved {
            saved.await?;
        }
        let buffer = project
            .update(cx, |project, cx| {
                project.open_buffer(project_path.clone(), cx)
            })
            .await?;
        let committed = match &source {
            DiffSource::LastCommit { .. } => Some(
                project
                    .update(cx, |project, cx| {
                        project.open_uncommitted_diff(buffer.clone(), cx)
                    })
                    .await?,
            ),
            DiffSource::Version { .. } => None,
        };
        let preferences = cx.update(|_, cx| Preferences::load(cx))?;
        let base_text: Option<Arc<str>> = match (&source, &committed) {
            (DiffSource::Version { text, .. }, _) => text.clone(),
            (DiffSource::LastCommit { .. }, Some(committed)) => committed
                .read_with(cx, |committed, cx| committed.base_text_string(cx))
                .map(Arc::from),
            (DiffSource::LastCommit { .. }, None) => None,
        };
        let diff = cx.update(|_, cx| {
            let snapshot = buffer.read(cx).text_snapshot();
            let language = buffer.read(cx).language().cloned();
            let languages = project.read(cx).languages().clone();
            cx.new(|cx| {
                let mut diff = BufferDiff::new(&snapshot, language, Some(languages), cx);
                diff.set_view_options(preferences.view_options());
                diff.set_operations(Arc::new(RestoreDiffOperations));
                diff
            })
        })?;
        let snapshot = buffer.read_with(cx, |buffer, _| buffer.text_snapshot());
        diff.update(cx, |diff, cx| {
            diff.set_base_text(base_text.clone(), snapshot, cx)
        })
        .await;

        workspace.update_in(cx, |workspace, window, cx| {
            let workspace_entity = cx.entity();
            let view = cx.new(|cx| {
                CommitDiff::new(
                    workspace_entity,
                    project,
                    project_path,
                    source,
                    buffer,
                    committed,
                    diff,
                    base_text,
                    preferences,
                    window,
                    cx,
                )
            });
            let pane = replaced
                .as_ref()
                .and_then(|replaced| workspace.pane_for(replaced))
                .unwrap_or_else(|| workspace.active_pane().clone());
            let position = replaced
                .as_ref()
                .and_then(|replaced| pane.read(cx).index_for_item(replaced));
            workspace.add_item(
                pane.clone(),
                Box::new(view),
                position,
                is_focused,
                is_focused,
                window,
                cx,
            );
            if let Some(replaced) = replaced {
                pane.update(cx, |pane, cx| {
                    pane.remove_item(replaced.entity_id(), false, false, window, cx);
                });
            }
        })
    })
}

impl CommitDiff {
    #[allow(clippy::too_many_arguments)]
    fn new(
        workspace: Entity<Workspace>,
        project: Entity<Project>,
        project_path: ProjectPath,
        source: DiffSource,
        buffer: Entity<Buffer>,
        committed: Option<Entity<BufferDiff>>,
        diff: Entity<BufferDiff>,
        base_text: Option<Arc<str>>,
        preferences: Preferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shows_whole_file = Self::shows_whole_file(preferences, cx);
        let multibuffer = cx.new(|cx| {
            let (ranges, context_lines) = if shows_whole_file {
                (vec![Point::zero()..buffer.read(cx).max_point()], 0)
            } else {
                (hunk_ranges(&buffer, &diff, cx), excerpt_context_lines(cx))
            };
            let mut multibuffer = MultiBuffer::without_headers(buffer.read(cx).capability());
            multibuffer.set_excerpts_for_buffer(buffer.clone(), ranges, context_lines, cx);
            multibuffer.add_diff(diff.clone(), cx);
            multibuffer
        });
        // Typing into a deleted file would bring it back without a word.
        let is_deleted = buffer
            .read(cx)
            .file()
            .is_none_or(|file| !file.disk_state().exists());
        let editor = cx.new(|cx| {
            let editor = SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multibuffer,
                project.clone(),
                workspace.clone(),
                window,
                cx,
            );
            editor.set_diff_hunk_renderer(Some(Arc::new(RollbackRenderer)), cx);
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_read_only(is_deleted);
                editor.set_should_serialize(false, cx);
                editor.set_allow_git_diff_scrollbar_markers(shows_whole_file, cx);
                let snapshot = editor.snapshot(window, cx);
                editor.go_to_hunk_before_or_after_position(
                    &snapshot,
                    Point::zero(),
                    Direction::Next,
                    true,
                    window,
                    cx,
                );
            });
            editor
        });

        let mut subscriptions = vec![
            cx.subscribe(&buffer, |this, _, event, cx| {
                if matches!(event, BufferEvent::Edited { .. } | BufferEvent::Reloaded) {
                    this.hint = None;
                    this.recompute(cx);
                }
            }),
            cx.observe(&editor, |_, _, cx| cx.notify()),
            cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                cx.emit(event.clone());
            }),
        ];
        if let Some(committed) = &committed {
            subscriptions.push(cx.subscribe(committed, |this, committed, event, cx| {
                if matches!(
                    event,
                    BufferDiffEvent::BaseTextChanged | BufferDiffEvent::DiffChanged(_)
                ) {
                    let base_text = committed.read(cx).base_text_string(cx).map(Arc::from);
                    if this.base_text != base_text {
                        this.base_text = base_text;
                        this.recompute(cx);
                    }
                }
            }));
        }
        if let DiffSource::LastCommit { path, changes, .. } = &source {
            changes.update(cx, |changes, cx| changes.load_lines(path, cx));
            subscriptions.push(cx.observe(changes, |this, _, cx| {
                this.editor.update(cx, |editor, cx| {
                    editor.update_editors(cx, |_, cx| cx.notify());
                });
                cx.notify();
            }));
        }

        let mut this = Self {
            workspace: workspace.downgrade(),
            project,
            project_path,
            source,
            buffer,
            _committed: committed,
            diff,
            base_text,
            editor,
            preferences,
            is_split: Rc::default(),
            hint: None,
            recompute: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.show_checks(cx);
        this
    }

    fn shows_whole_file(preferences: Preferences, cx: &App) -> bool {
        preferences
            .shows_whole_file
            .unwrap_or_else(|| EditorSettings::get_global(cx).file_diff.show_full_file)
    }

    /// The left editor comes and goes with the width of the tab.
    fn show_checks(&mut self, cx: &mut Context<Self>) {
        let DiffSource::LastCommit { path, changes, .. } = &self.source else {
            return;
        };
        let (left, right, is_split) = {
            let editor = self.editor.read(cx);
            (
                editor.lhs_editor().cloned(),
                editor.rhs_editor().clone(),
                editor.is_split(),
            )
        };
        self.is_split.set(is_split);
        for editor in left.into_iter().chain([right]) {
            if editor.read(cx).addon::<ChecksAddon>().is_some() {
                continue;
            }
            let checks = ChangeChecks {
                editor: editor.entity_id(),
                path: path.clone(),
                changes: changes.clone(),
                buffer: self.buffer.clone(),
                base_text: self.diff.read(cx).base_text_buffer().read(cx).remote_id(),
                is_split: self.is_split.clone(),
            };
            editor.update(cx, |editor, cx| {
                editor.register_addon(ChecksAddon(Rc::new(checks)));
                cx.notify();
            });
        }
    }

    fn recompute(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.buffer.read(cx).text_snapshot();
        let base_text = self.base_text.clone();
        self.recompute = self
            .diff
            .update(cx, |diff, cx| diff.set_base_text(base_text, snapshot, cx));
    }

    fn save_before_leaving(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let buffer = self.buffer.read(cx);
        if !buffer.is_dirty() {
            return Task::ready(Ok(()));
        }
        if buffer.has_conflict() {
            return Task::ready(Err(anyhow::anyhow!(
                "{} has changed on disk since it was opened. Save or reload it first.",
                self.title(cx)
            )));
        }
        let name = self.title(cx);
        let save = self.project.update(cx, |project, cx| {
            project.save_buffer(self.buffer.clone(), cx)
        });
        // Whoever waits can stop waiting, but nothing may stop the writing halfway.
        let (sender, receiver) = futures::channel::oneshot::channel();
        cx.spawn(async move |_, _| {
            let saved = save
                .await
                .with_context(|| format!("{name} could not be saved"));
            sender.send(saved).ok();
        })
        .detach();
        cx.spawn(async move |_, _| receiver.await?)
    }

    fn title(&self, _: &App) -> SharedString {
        self.project_path
            .path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default()
            .into()
    }

    fn set_preferences(
        &mut self,
        change: impl FnOnce(&mut Preferences),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut preferences = self.preferences;
        change(&mut preferences);
        if preferences == self.preferences {
            return;
        }
        let this = cx.entity();
        let (project_path, source) = (self.project_path.clone(), self.source.clone());
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            if let Some(workspace) = workspace.upgrade() {
                this.update(cx, |this, _| this.preferences = preferences);
                let opened = open_with_preferences(
                    this,
                    preferences,
                    project_path,
                    source,
                    workspace.clone(),
                    window,
                    cx,
                );
                show_error_of(opened, workspace.downgrade(), window, cx);
            }
        });
    }

    // Differences and files

    fn go_to_difference(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        let has_moved = editor.update(cx, |editor, cx| {
            let snapshot = editor.snapshot(window, cx);
            let position = editor
                .selections
                .newest::<Point>(&snapshot.display_snapshot)
                .head();
            let buffer = snapshot.buffer_snapshot();
            let has_other = match direction {
                Direction::Next => buffer
                    .diff_hunks()
                    .any(|hunk| hunk.row_range.start.0 > position.row),
                Direction::Prev => buffer
                    .diff_hunks()
                    .any(|hunk| hunk.row_range.start.0 < position.row),
            };
            if has_other {
                editor.go_to_hunk_before_or_after_position(
                    &snapshot, position, direction, false, window, cx,
                );
            }
            has_other
        });
        if has_moved {
            self.hint = None;
            cx.notify();
            return;
        }
        if self
            .hint
            .as_ref()
            .is_some_and(|(hinted, _)| *hinted == direction)
        {
            self.compare_other_file(direction, window, cx);
            return;
        }
        let has_file = self.other_file(direction, cx).is_some();
        let text = match (direction, has_file) {
            (Direction::Next, true) => "Press again to go to the next file",
            (Direction::Prev, true) => "Press again to go to the previous file",
            (Direction::Next, false) => "This is the last difference",
            (Direction::Prev, false) => "This is the first difference",
        };
        self.hint = Some((direction, text.into()));
        cx.notify();
    }

    fn other_file(&self, direction: Direction, cx: &App) -> Option<String> {
        let DiffSource::LastCommit { path, panel, .. } = &self.source else {
            return None;
        };
        let files = panel.upgrade()?.read(cx).files_in_order(cx);
        let position = files.iter().position(|file| file == path)?;
        let other = match direction {
            Direction::Next => position + 1,
            Direction::Prev => position.checked_sub(1)?,
        };
        files.get(other).cloned()
    }

    fn compare_other_file(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.other_file(direction, cx) else {
            return;
        };
        let DiffSource::LastCommit { panel, .. } = &self.source else {
            return;
        };
        let panel = panel.clone();
        // The panel looks at this tab, which is being updated right now.
        window.defer(cx, move |window, cx| {
            panel
                .update(cx, |panel, cx| panel.show_file(&path, true, window, cx))
                .log_err();
        });
    }

    fn jump_to_source(&mut self, _: &JumpToSource, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        let buffer_id = self.buffer.read(cx).remote_id();
        let position = editor.update(cx, |editor, cx| {
            let snapshot = editor.snapshot(window, cx);
            let head = editor.selections.newest_anchor().head();
            let (anchor, buffer) = snapshot.buffer_snapshot().anchor_to_buffer_anchor(head)?;
            // A deleted line has no place in the file.
            (buffer.remote_id() == buffer_id).then(|| anchor.to_point(buffer))
        });
        let project_path = self.project_path.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let opened = workspace.update(cx, |workspace, cx| {
                workspace.open_path(project_path, None, true, window, cx)
            });
            let Some(opened) = opened.log_err() else {
                return;
            };
            window
                .spawn(cx, async move |cx| {
                    let item = opened.await?;
                    if let Some(position) = position
                        && let Some(editor) = item.downcast::<Editor>()
                    {
                        editor.update_in(cx, |editor, window, cx| {
                            editor.go_to_singleton_buffer_point(position, window, cx);
                        })?;
                    }
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
        });
    }

    // Ticks

    fn toggle_file(&mut self, _: &ToggleFileIncluded, _: &mut Window, cx: &mut Context<Self>) {
        if let DiffSource::LastCommit { path, changes, .. } = &self.source {
            changes.update(cx, |changes, cx| {
                if !changes.is_forced(path) {
                    let is_ticked = changes.tick_of(path, None) != ToggleState::Selected;
                    changes.set_ticked(path, None, is_ticked, cx);
                }
            });
        }
    }

    /// The rows of the selection in the side that has the focus.
    fn selected_rows(&self, window: &Window, cx: &mut Context<Self>) -> Vec<RowInfo> {
        let editor = self.editor.read(cx).focused_editor().clone();
        editor.update(cx, |editor, cx| {
            let snapshot = editor.snapshot(window, cx);
            editor
                .selections
                .all::<Point>(&snapshot.display_snapshot)
                .into_iter()
                .flat_map(|selection| {
                    let range = selection.range();
                    // A selection that ends at the start of a line does not hold that line.
                    let is_open = range.end.column == 0 && range.end.row > range.start.row;
                    let count = range.end.row - range.start.row + u32::from(!is_open);
                    snapshot
                        .buffer_snapshot()
                        .row_infos(MultiBufferRow(range.start.row))
                        .take(count as usize)
                        .collect::<Vec<_>>()
                })
                .collect()
        })
    }

    fn checks(&self, cx: &App) -> Option<Rc<ChangeChecks>> {
        let editor = self.editor.read(cx).rhs_editor().read(cx);
        editor.addon::<ChecksAddon>().map(|addon| addon.0.clone())
    }

    fn toggle_chunk(
        &mut self,
        _: &ToggleChunkIncluded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.selected_rows(window, cx);
        if let Some(checks) = self.checks(cx)
            && let Some(line) = rows.iter().find_map(|row| checks.changed_line(row, cx))
        {
            checks.toggle_chunk(line, cx);
        }
    }

    fn toggle_lines(
        &mut self,
        _: &ToggleLinesIncluded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.selected_rows(window, cx);
        let Some(checks) = self.checks(cx) else {
            return;
        };
        let lines: Vec<ChangedLine> = rows
            .iter()
            .filter_map(|row| checks.changed_line(row, cx))
            .collect();
        checks.toggle_lines(&lines, cx);
    }

    // Drawing

    fn render_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let focus_handle = self.focus_handle(cx);
        let button = |id: &'static str,
                      icon: IconName,
                      title: &'static str,
                      action: Box<dyn gpui::Action>| {
            let focus_handle = focus_handle.clone();
            let tooltip_action = action.boxed_clone();
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .aria_label(title)
                .tab_index(0isize)
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in(title, tooltip_action.as_ref(), &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus_handle(cx).focus(window, cx);
                    window.dispatch_action(action.boxed_clone(), cx);
                }))
        };
        let has_files = matches!(self.source, DiffSource::LastCommit { .. });
        let shows_whole_file = Self::shows_whole_file(self.preferences, cx);
        let file_tick = match &self.source {
            DiffSource::LastCommit { path, changes, .. } => {
                let changes = changes.read(cx);
                changes
                    .file(path)
                    .map(|_| (changes.tick_of(path, None), changes.is_forced(path)))
            }
            DiffSource::Version { .. } => None,
        };
        h_flex()
            .id("commit-diff-toolbar")
            .flex_none()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .bg(cx.theme().colors().toolbar_background)
            .child(button(
                "previous-difference",
                IconName::ArrowUp,
                "Previous Difference",
                Box::new(GoToPreviousHunk),
            ))
            .child(button(
                "next-difference",
                IconName::ArrowDown,
                "Next Difference",
                Box::new(GoToHunk),
            ))
            .child(button(
                "jump-to-source",
                IconName::Pencil,
                "Jump to Source",
                Box::new(JumpToSource),
            ))
            .when(has_files, |this| {
                this.child(Divider::vertical())
                    .child(
                        button(
                            "previous-file",
                            IconName::ArrowLeft,
                            "Compare Previous File",
                            Box::new(ComparePreviousFile),
                        )
                        .disabled(self.other_file(Direction::Prev, cx).is_none()),
                    )
                    .child(
                        button(
                            "next-file",
                            IconName::ArrowRight,
                            "Compare Next File",
                            Box::new(CompareNextFile),
                        )
                        .disabled(self.other_file(Direction::Next, cx).is_none()),
                    )
            })
            .child(Divider::vertical())
            .child(DiffStyleControls::new(self.editor.clone()))
            .child(self.render_ignored_picker(cx))
            .child(self.render_highlighted_picker(cx))
            .child(
                button(
                    "unchanged-lines",
                    if shows_whole_file {
                        IconName::ChevronDownUp
                    } else {
                        IconName::ChevronUpDown
                    },
                    "Collapse Unchanged Fragments",
                    Box::new(ToggleUnchangedLines),
                )
                .toggle_state(!shows_whole_file),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .gap_2()
                    .children(self.hint.as_ref().map(|(_, text)| {
                        Label::new(text.clone())
                            .size(LabelSize::Small)
                            .color(Color::Accent)
                    }))
                    .child(
                        Label::new(self.count_label(cx))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .children(file_tick.map(|(state, is_forced)| {
                        Checkbox::new("include-file", state)
                            .label("Include into commit")
                            .label_size(LabelSize::Small)
                            .disabled(is_forced)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_file(&ToggleFileIncluded, window, cx)
                            }))
                    })),
            )
    }

    fn count_label(&self, cx: &App) -> String {
        let count = self
            .editor
            .read(cx)
            .rhs_editor()
            .read(cx)
            .buffer()
            .read(cx)
            .snapshot(cx)
            .diff_hunks()
            .count();
        let differences = match count {
            1 => "1 difference".to_string(),
            count => format!("{count} differences"),
        };
        match &self.source {
            DiffSource::Version { label, .. } => {
                format!("{label} and the local file: {differences}")
            }
            DiffSource::LastCommit { path, changes, .. } => {
                let changes = changes.read(cx);
                let included = changes.hunks(path).map(|hunks| {
                    (0..hunks.hunks.len())
                        .filter(|index| {
                            changes.tick_of_hunk(path, *index) != ToggleState::Unselected
                        })
                        .count()
                });
                match included {
                    Some(included) => format!("{differences}, {included} included"),
                    None => differences,
                }
            }
        }
    }

    fn render_ignored_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let current = self.preferences.ignored;
        PopoverMenu::new("ignored-differences-menu")
            .trigger_with_tooltip(
                picker_button(
                    "ignored-differences",
                    format!("Ignore: {}", current.label()),
                ),
                Tooltip::text("Ignore Differences"),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    Ignored::ALL.into_iter().fold(
                        menu.header("Ignore Differences"),
                        |menu, ignored| {
                            let this = this.clone();
                            menu.toggleable_entry(
                                match ignored {
                                    Ignored::Whitespace => "Ignore Whitespaces",
                                    other => other.label(),
                                },
                                ignored == current,
                                IconPosition::Start,
                                None,
                                move |window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.set_preferences(
                                            |preferences| preferences.ignored = ignored,
                                            window,
                                            cx,
                                        )
                                    })
                                    .log_err();
                                },
                            )
                        },
                    )
                }))
            })
            .anchor(Corner::TopLeft)
    }

    fn render_highlighted_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let current = self.preferences.highlighted;
        PopoverMenu::new("highlighted-differences-menu")
            .trigger_with_tooltip(
                picker_button(
                    "highlighted-differences",
                    format!("Highlight: {}", current.label()),
                ),
                Tooltip::text("Highlighting Differences"),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    Highlighted::ALL.into_iter().fold(
                        menu.header("Highlighting Differences"),
                        |menu, highlighted| {
                            let this = this.clone();
                            menu.toggleable_entry(
                                highlighted.label(),
                                highlighted == current,
                                IconPosition::Start,
                                None,
                                move |window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.set_preferences(
                                            |preferences| preferences.highlighted = highlighted,
                                            window,
                                            cx,
                                        )
                                    })
                                    .log_err();
                                },
                            )
                        },
                    )
                }))
            })
            .anchor(Corner::TopLeft)
    }
}

fn picker_button(id: &'static str, label: String) -> Button {
    Button::new(id, label)
        .label_size(LabelSize::Small)
        .tab_index(0isize)
        .end_icon(
            Icon::new(IconName::ChevronDown)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
}

/// Shows the file of a tab again, now with other preferences.
fn open_with_preferences(
    replaced: Entity<CommitDiff>,
    preferences: Preferences,
    project_path: ProjectPath,
    source: DiffSource,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    // They are written in the background, so the new tab could read the old ones.
    let store = KeyValueStore::global(cx);
    window.spawn(cx, async move |cx| {
        store
            .scoped(NAMESPACE)
            .write(
                PREFERENCES.to_string(),
                serde_json::to_string(&preferences)?,
            )
            .await?;
        cx.update(|window, cx| {
            open_in_place_of(
                Some(replaced),
                project_path,
                source,
                true,
                workspace,
                window,
                cx,
            )
        })?
        .await
    })
}

pub(crate) fn show_error_of(
    task: Task<Result<()>>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    use workspace::notifications::NotifyTaskExt as _;
    task.detach_and_notify_err(workspace, window, cx);
}

fn hunk_ranges(buffer: &Entity<Buffer>, diff: &Entity<BufferDiff>, cx: &App) -> Vec<Range<Point>> {
    let buffer = buffer.read(cx);
    let ranges: Vec<Range<Point>> = diff
        .read(cx)
        .snapshot(cx)
        .hunks_intersecting_range(
            Anchor::min_for_buffer(buffer.remote_id())..Anchor::max_for_buffer(buffer.remote_id()),
            buffer,
        )
        .map(|hunk| hunk.buffer_range.to_point(buffer))
        .collect();
    if ranges.is_empty() {
        // Nothing would be shown at all.
        vec![Point::zero()..buffer.max_point()]
    } else {
        ranges
    }
}

/// The buttons of a chunk without staging, which the Commit window does not use.
struct RollbackRenderer;

impl DiffHunkRenderer for RollbackRenderer {
    fn render_hunk_controls(
        &self,
        row: u32,
        status: &DiffHunkStatus,
        hunk_range: Range<editor::Anchor>,
        is_created_file: bool,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        DefaultDiffHunkRenderer.render_hunk_controls(
            row,
            status,
            hunk_range,
            is_created_file,
            editor,
            window,
            cx,
        )
    }

    fn render_hunk_as_staged(&self, _: &DiffHunkStatus, _: &App) -> bool {
        false
    }
}

struct ChecksAddon(Rc<ChangeChecks>);

impl Addon for ChecksAddon {
    fn gutter_checks(&self) -> Option<Rc<dyn GutterChecks>> {
        Some(self.0.clone())
    }

    fn to_any(&self) -> &dyn Any {
        self
    }
}

/// The checkboxes of the changes in one of the two editors.
struct ChangeChecks {
    editor: EntityId,
    path: String,
    changes: Entity<Changes>,
    buffer: Entity<Buffer>,
    base_text: BufferId,
    is_split: Rc<Cell<bool>>,
}

impl ChangeChecks {
    /// `None` for a row that is not in the file on disk, which is what Git compares.
    fn line_of(&self, row: &RowInfo, cx: &App) -> Option<ChangedLine> {
        let buffer_id = row.buffer_id?;
        let buffer_row = row.buffer_row?;
        if buffer_id == self.base_text {
            return Some(ChangedLine::Old(buffer_row as usize));
        }
        let buffer = self.buffer.read(cx);
        if buffer_id != buffer.remote_id() {
            return None;
        }
        saved_row(buffer, buffer_row).map(|row| ChangedLine::New(row as usize))
    }

    /// The line of a row that is part of a change. The lines of the changes can be older than the
    /// file for a moment, and nobody may tick a line that is not the one on the screen.
    fn changed_line(&self, row: &RowInfo, cx: &App) -> Option<ChangedLine> {
        let line = self.line_of(row, cx)?;
        let changes = self.changes.read(cx);
        let (index, position) = changes.hunk_at(&self.path, line)?;
        if matches!(line, ChangedLine::New(_)) {
            let hunk = changes.hunks(&self.path)?.hunks.get(index)?;
            let listed = hunk
                .new_text
                .split_inclusive(|byte| *byte == b'\n')
                .nth(position)?;
            let buffer = self.buffer.read(cx);
            let row = row.buffer_row?;
            let shown: String = buffer
                .text_for_range(Point::new(row, 0)..Point::new(row, buffer.line_len(row)))
                .collect();
            if let Ok(listed) = std::str::from_utf8(listed)
                && listed.trim_end_matches(['\r', '\n']) != shown.trim_end_matches('\r')
            {
                return None;
            }
        }
        Some(line)
    }

    fn toggle_chunk(&self, line: ChangedLine, cx: &mut App) {
        self.changes.update(cx, |changes, cx| {
            if changes.is_forced(&self.path) {
                return;
            }
            if let Some((index, _)) = changes.hunk_at(&self.path, line) {
                let is_ticked = changes.tick_of_hunk(&self.path, index) != ToggleState::Selected;
                changes.set_hunk_ticked(&self.path, index, is_ticked, cx);
            }
        });
    }

    /// Ticks the lines, or takes the ticks away when all of them have one.
    fn toggle_lines(&self, lines: &[ChangedLine], cx: &mut App) {
        self.changes.update(cx, |changes, cx| {
            if changes.is_forced(&self.path) {
                return;
            }
            let is_ticked = lines
                .iter()
                .any(|line| changes.is_line_ticked(&self.path, *line) == Some(false));
            for line in lines {
                changes.set_line_ticked(&self.path, *line, is_ticked, cx);
            }
        });
    }
}

/// The row of the file on disk that an edited buffer shows in this row. `None` for a row that is not
/// saved yet.
fn saved_row(buffer: &Buffer, row: u32) -> Option<u32> {
    let mut difference = 0i64;
    for edit in buffer.edits_since::<Point>(buffer.saved_version()) {
        if row < edit.new.start.row {
            break;
        }
        let ends_before_row = edit.new.end.column == 0 && edit.new.end.row > edit.new.start.row;
        if row < edit.new.end.row || (row == edit.new.end.row && !ends_before_row) {
            return None;
        }
        difference = i64::from(edit.old.end.row) - i64::from(edit.new.end.row);
    }
    u32::try_from(i64::from(row) + difference).ok()
}

impl GutterChecks for ChangeChecks {
    fn width(&self, cx: &App) -> Pixels {
        ui::utils::zoomed(CHECK_SIZE, cx) * 2.
    }

    fn render(
        &self,
        row: &RowInfo,
        _: Option<&RowInfo>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let changes = self.changes.read(cx);
        let row_number = row.multibuffer_row?.0;
        let id = |name: &str| SharedString::from(format!("{name}-{:?}-{row_number}", self.editor));
        let base = h_flex()
            .w(self.width(cx))
            .h_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if changes.hunks(&self.path).is_none() {
            // Git takes such a file only as a whole.
            let is_first = row.buffer_row == Some(0) && row.diff_status.is_some();
            if !is_first || changes.is_loading_lines(&self.path) {
                return None;
            }
            changes.file(&self.path)?;
            let state = changes.tick_of(&self.path, None);
            let (changes, path) = (self.changes.clone(), self.path.clone());
            return Some(
                base.child(Checkbox::new(id("commit-diff-file"), state).on_click(
                    move |_, _, cx| {
                        cx.stop_propagation();
                        changes.update(cx, |changes, cx| {
                            changes.set_ticked(&path, None, state != ToggleState::Selected, cx)
                        });
                    },
                ))
                .into_any_element(),
            );
        }

        let line = self.line_of(row, cx)?;
        let (index, position) = changes.hunk_at(&self.path, line)?;
        let is_ticked = changes.is_line_ticked(&self.path, line)?;
        let is_forced = changes.is_forced(&self.path);
        let hunk = changes.hunks(&self.path)?.hunks.get(index)?;
        // A chunk has one checkbox of its own, in the first line that shows it.
        let holds_chunk = position == 0
            && match (line, self.is_split.get()) {
                (ChangedLine::Old(_), false) | (ChangedLine::New(_), true) => true,
                (ChangedLine::Old(_), true) => hunk.new.is_empty(),
                (ChangedLine::New(_), false) => hunk.old.is_empty(),
            };
        let is_only_line = hunk.old.len() + hunk.new.len() == 1;
        let chunk = holds_chunk.then(|| {
            Checkbox::new(
                id("commit-diff-chunk"),
                changes.tick_of_hunk(&self.path, index),
            )
            .disabled(is_forced)
            .tooltip(Tooltip::text("Include the chunk into the commit"))
        });

        let handler = |acts_on_chunk: bool| {
            let (checks, row) = (self.clone_for_handler(), *row);
            move |_: &ToggleState, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                match checks.changed_line(&row, cx) {
                    Some(line) if acts_on_chunk => checks.toggle_chunk(line, cx),
                    Some(line) => checks.toggle_lines(&[line], cx),
                    None => checks.changes.update(cx, |changes, cx| {
                        changes.load_lines(&checks.path, cx);
                    }),
                }
            }
        };
        Some(
            base.child(
                div()
                    .size(ui::utils::zoomed(CHECK_SIZE, cx))
                    .children(chunk.map(|chunk| chunk.on_click(handler(true)))),
            )
            .when(!is_only_line, |this| {
                this.child(
                    Checkbox::new(id("commit-diff-line"), is_ticked.into())
                        .disabled(is_forced)
                        .tooltip(Tooltip::text("Include the line into the commit"))
                        .on_click(handler(false)),
                )
            })
            .into_any_element(),
        )
    }
}

impl ChangeChecks {
    fn clone_for_handler(&self) -> Self {
        Self {
            editor: self.editor,
            path: self.path.clone(),
            changes: self.changes.clone(),
            buffer: self.buffer.clone(),
            base_text: self.base_text,
            is_split: self.is_split.clone(),
        }
    }
}

impl EventEmitter<EditorEvent> for CommitDiff {}

impl Focusable for CommitDiff {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for CommitDiff {
    type Event = EditorEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Diff).color(Color::Muted))
    }

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        let name = self.title(cx);
        match &self.source {
            DiffSource::LastCommit { .. } => format!("Commit: {name}").into(),
            DiffSource::Version { label, .. } => format!("{name} ({label})").into(),
        }
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let file = self.buffer.read(cx).file()?;
        Some(file.full_path(cx).to_string_lossy().into_owned().into())
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.deactivated(window, cx));
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<gpui::AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else if type_id == TypeId::of::<SplittableEditor>() {
            None
        } else {
            self.editor.act_as_type(type_id, cx)
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor.clone()))
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        self.editor.for_each_project_item(cx, f)
    }

    fn active_project_path(&self, _: &App) -> Option<ProjectPath> {
        Some(self.project_path.clone())
    }

    fn set_nav_history(
        &mut self,
        nav_history: ItemNavHistory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        editor.update(cx, |editor, _| editor.set_nav_history(Some(nav_history)));
    }

    fn breadcrumb_location(&self, _: &App) -> ToolbarItemLocation {
        ToolbarItemLocation::PrimaryLeft
    }

    fn breadcrumbs(&self, _: &App) -> Option<(Vec<HighlightedText>, Option<gpui::Font>)> {
        Some((
            vec![HighlightedText {
                text: self.project_path.path.as_unix_str().to_string().into(),
                highlights: Vec::new(),
            }],
            None,
        ))
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        editor.update(cx, |editor, cx| {
            editor.added_to_workspace(workspace, window, cx)
        });
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.buffer.read(cx).is_dirty()
    }

    fn has_conflict(&self, cx: &App) -> bool {
        self.buffer.read(cx).has_conflict()
    }

    fn capability(&self, cx: &App) -> Capability {
        self.buffer.read(cx).capability()
    }

    fn can_save(&self, cx: &App) -> bool {
        self.editor.read(cx).rhs_editor().read(cx).can_save(cx)
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.editor
            .update(cx, |editor, cx| editor.save(options, project, window, cx))
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.editor
            .update(cx, |editor, cx| editor.reload(project, window, cx))
    }
}

impl Render for CommitDiff {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.show_checks(cx);
        v_flex()
            .key_context("CommitDiff")
            .size_full()
            .capture_action(cx.listener(|this, _: &GoToHunk, window, cx| {
                cx.stop_propagation();
                this.go_to_difference(Direction::Next, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &GoToPreviousHunk, window, cx| {
                cx.stop_propagation();
                this.go_to_difference(Direction::Prev, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CompareNextFile, window, cx| {
                this.compare_other_file(Direction::Next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ComparePreviousFile, window, cx| {
                this.compare_other_file(Direction::Prev, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleUnchangedLines, window, cx| {
                let shows_whole_file = Self::shows_whole_file(this.preferences, cx);
                this.set_preferences(
                    |preferences| preferences.shows_whole_file = Some(!shows_whole_file),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(Self::jump_to_source))
            .on_action(cx.listener(Self::toggle_file))
            .on_action(cx.listener(Self::toggle_chunk))
            .on_action(cx.listener(Self::toggle_lines))
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
    }
}

/// Reads a version of a file as an editor shows it.
pub(crate) fn text_of_version(content: Option<Vec<u8>>, path: &Path) -> Result<Option<Arc<str>>> {
    let Some(content) = content else {
        return Ok(None);
    };
    let text = crate::file_text::FileText::decode(&content, None);
    ensure!(
        text.is_some(),
        "{} is not text in this version, so it cannot be compared.",
        path.display()
    );
    Ok(text.map(|text| Arc::from(crate::file_text::with_unix_line_breaks(&text.text))))
}

#[cfg(test)]
impl CommitDiff {
    pub(crate) fn path(&self) -> &str {
        match &self.source {
            DiffSource::LastCommit { path, .. } => path,
            DiffSource::Version { .. } => "",
        }
    }

    pub(crate) fn hint(&self) -> Option<&str> {
        self.hint.as_ref().map(|(_, text)| text.as_ref())
    }

    pub(crate) fn editor(&self) -> &Entity<SplittableEditor> {
        &self.editor
    }

    pub(crate) fn buffer(&self) -> &Entity<Buffer> {
        &self.buffer
    }

    pub(crate) fn difference_count(&self, cx: &App) -> usize {
        self.diff
            .read(cx)
            .snapshot(cx)
            .hunks(self.buffer.read(cx))
            .count()
    }

    pub(crate) fn ignore_whitespace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_preferences(
            |preferences| preferences.ignored = Ignored::Whitespace,
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests;
