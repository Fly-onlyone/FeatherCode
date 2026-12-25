//! The merge window: yours at the left, the result in the middle, theirs at the right. The result
//! starts as the common ancestor, and each change goes into it from one of the sides.

use crate::{
    AcceptLeft, AcceptLeftSide, AcceptRight, AcceptRightSide, Apply, ApplyNonConflicting,
    ApplyNonConflictingLeft, ApplyNonConflictingRight, FocusNextPane, IgnoreLeftSide,
    IgnoreRightSide, NextChange, PreviousChange, ResolveSimpleConflicts,
    scroll_map::ScrollMap,
    three_way::{Chunk, ChunkKind, IgnoredWhitespace, Side, ThreeWay, changed_words},
    versions::{Unmergeable, Versions, is_edited_by_hand},
};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use editor::{
    Anchor, Bias, Editor, EditorEvent, HighlightKey, MultiBufferOffset, RowHighlightOptions,
    ToOffset as _, ToPoint as _,
};
use git::repository::{
    ConflictContents, ConflictResolution, ConflictSide, ConflictVersions, ConflictedFile,
    ExpectedFile, RepoPath, ResolveOutcome,
};
use gpui::{
    AnyElement, App, AsyncApp, AsyncWindowContext, Bounds, ClickEvent, Context, Entity, EntityId,
    FocusHandle, Focusable, Global, Hsla, PathBuilder, Pixels, PromptLevel, Render, SharedString,
    Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, canvas,
    fill, point, px, size,
};
use language::{Buffer, Language, Point, TransactionId, language_settings::SoftWrap};
use menu::Cancel;
use platform_title_bar::PlatformTitleBar;
use project::{Project, git_store::Repository};
use std::{ops::Range, rc::Rc, sync::Arc};
use ui::{ContextMenu, Divider, Metrics, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::client_side_decorations;

/// Between two panes, with room for two small buttons.
const STRIP_WIDTH: Pixels = px(56.);
const LEFT: usize = 0;
const RESULT: usize = 1;
const RIGHT: usize = 2;

pub struct MergeTarget {
    pub project: Entity<Project>,
    pub repository: Entity<Repository>,
    pub file: ConflictedFile,
    pub yours_title: SharedString,
    pub theirs_title: SharedString,
}

impl MergeTarget {
    fn name(&self) -> &str {
        self.file.path.as_unix_str()
    }
}

/// The words of a chunk that differ, as places in the texts.
#[derive(Default)]
struct ChunkWords {
    left: Vec<Range<usize>>,
    base: Vec<Range<usize>>,
    right: Vec<Range<usize>>,
    /// The merged lines of a conflict whose sides changed different words.
    joined: Option<String>,
}

struct Loaded {
    contents: ConflictContents,
    versions: Versions,
    words: Vec<ChunkWords>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChunkState {
    /// Whether a side was taken or ignored.
    handled: [bool; 2],
    /// The text of one side of a conflict is in the result, so the other one goes behind it.
    is_one_side_taken: bool,
}

impl ChunkState {
    const RESOLVED: Self = Self {
        handled: [true; 2],
        is_one_side_taken: false,
    };

    fn is_resolved(self) -> bool {
        self.handled == [true; 2]
    }
}

struct Step {
    index: usize,
    state: ChunkState,
    edit: Option<ChunkEdit>,
}

enum ChunkEdit {
    Replace(String),
    Append(String),
}

/// The states around a transaction of the result, so that undo brings them back with the text.
struct Transition {
    before: Vec<(usize, ChunkState)>,
    after: Vec<(usize, ChunkState)>,
    is_undone: bool,
}

pub struct MergeWindow {
    title_bar: Option<Entity<PlatformTitleBar>>,
    target: MergeTarget,
    contents: ConflictContents,
    versions: Versions,
    words: Vec<ChunkWords>,
    /// Lines that somebody wrote into the conflicted file are not part of any version.
    is_edited_by_hand: bool,
    pub(crate) panes: [Entity<Editor>; 3],
    states: Vec<ChunkState>,
    /// The chunks in the result. They start before and end after what is written at their edges.
    ranges: Vec<Range<Anchor>>,
    transitions: HashMap<TransactionId, Transition>,
    ignored: IgnoredWhitespace,
    highlights_words: bool,
    /// Where a pane was put to follow another one, so that its own event does not go back.
    followed: [Option<f64>; 3],
    is_busy: bool,
    pub(crate) problem: Option<SharedString>,
    on_finish: Rc<dyn Fn(&mut App)>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// The files whose merge window is being loaded, and so is not among the windows yet.
#[derive(Default)]
struct LoadingMerges(HashSet<(EntityId, RepoPath)>);

impl Global for LoadingMerges {}

/// Opens the window, or says why the file can only be taken from one side.
pub fn open(
    target: MergeTarget,
    on_finish: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Task<Result<Option<Unmergeable>>> {
    for window in windows(cx) {
        let is_open = window
            .update(cx, |this, window, _| {
                let is_open =
                    this.target.repository == target.repository && this.target.file == target.file;
                if is_open {
                    window.activate_window();
                }
                is_open
            })
            .log_err();
        if is_open == Some(true) {
            return Task::ready(Ok(None));
        }
    }
    let key = (target.repository.entity_id(), target.file.path.clone());
    if !cx.default_global::<LoadingMerges>().0.insert(key.clone()) {
        return Task::ready(Ok(None));
    }
    cx.spawn(async move |cx| {
        let opened = open_new(target, on_finish, cx).await;
        cx.update(|cx| cx.default_global::<LoadingMerges>().0.remove(&key));
        opened
    })
}

async fn open_new(
    target: MergeTarget,
    on_finish: impl Fn(&mut App) + 'static,
    cx: &mut AsyncApp,
) -> Result<Option<Unmergeable>> {
    let loaded = match load(&target, cx).await? {
        Ok(loaded) => loaded,
        Err(reason) => return Ok(Some(reason)),
    };
    let languages = target
        .project
        .read_with(cx, |project, _| project.languages().clone());
    // A file without a known language is shown as plain text.
    let language = languages
        .load_language_for_file_path(target.file.path.as_std_path())
        .await
        .ok();
    let window = cx.update(|cx| {
        let options = window_options(&target, cx);
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| MergeWindow::new(target, loaded, language, Rc::new(on_finish), window, cx))
        })
    });
    window.await?;
    Ok(None)
}

async fn load(target: &MergeTarget, cx: &mut AsyncApp) -> Result<Result<Loaded, Unmergeable>> {
    let path = target.file.path.clone();
    target
        .repository
        .update(cx, |repository, cx| repository.save_open_files(&[path], cx))
        .await?;
    let file = target.file.clone();
    let versions = target.repository.update(cx, |repository, _| {
        repository.feather_job("read conflicts", None, move |git, environment| async move {
            git.conflict_versions(&file, &environment).await
        })
    });
    let contents = match versions.await?? {
        ConflictVersions::Loaded(contents) => contents,
        ConflictVersions::TooLong => return Ok(Err(Unmergeable::TooLong)),
    };
    if [&target.file.yours, &target.file.theirs]
        .into_iter()
        .flatten()
        .any(|version| !version.is_regular_file())
    {
        return Ok(Err(Unmergeable::NotAFile));
    }
    Ok(cx
        .background_executor()
        .spawn(async move {
            let versions = Versions::new(&contents)?;
            let words = versions
                .three_way
                .chunks
                .iter()
                .map(|chunk| words_of(&versions.three_way, chunk))
                .collect();
            Ok(Loaded {
                contents,
                versions,
                words,
            })
        })
        .await)
}

fn words_of(three_way: &ThreeWay, chunk: &Chunk) -> ChunkWords {
    let mut words = ChunkWords::default();
    if chunk.kind == ChunkKind::Conflict {
        words.joined = three_way.resolve_by_words(chunk);
    }
    let base = three_way.base_text_of(chunk);
    if base.is_empty() {
        return words;
    }
    let shifted = |ranges: Vec<Range<usize>>, start: usize| {
        ranges
            .into_iter()
            .map(move |range| range.start + start..range.end + start)
            .collect::<Vec<_>>()
    };
    let base_start = three_way.base.offsets(&chunk.base).start;
    for side in Side::BOTH {
        let text = three_way.text_of(chunk, side);
        if text.is_empty() || !chunk.is_changed_by(side) {
            continue;
        }
        let (in_base, in_side) = changed_words(base, text);
        let start = three_way.side(side).offsets(chunk.side(side)).start;
        words.base.extend(shifted(in_base, base_start));
        match side {
            Side::Left => words.left = shifted(in_side, start),
            Side::Right => words.right = shifted(in_side, start),
        }
    }
    words
}

fn window_options(target: &MergeTarget, cx: &App) -> WindowOptions {
    let title = format!("Merge Revisions for {}", target.name());
    let display_id = cx.active_display().map(|display| display.id());
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px(12.))),
        }),
        window_background: cx.theme().window_background_appearance(),
        app_id: release_channel::ReleaseChannel::try_global(cx)
            .map(|channel| channel.app_id().to_owned()),
        window_min_size: Some(size(px(800.), px(400.))),
        window_bounds: Some(WindowBounds::centered(
            display_id,
            size(px(1400.), px(850.)),
            cx,
        )),
        display_id,
        ..WindowOptions::default()
    }
}

pub(crate) fn windows(cx: &App) -> Vec<WindowHandle<MergeWindow>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MergeWindow>())
        .collect()
}

/// Whether somebody is merging this file right now.
pub(crate) fn is_open_for(
    repository: &Entity<Repository>,
    file: &ConflictedFile,
    cx: &App,
) -> bool {
    windows(cx).into_iter().any(|window| {
        window
            .read(cx)
            .is_ok_and(|this| this.target.repository == *repository && this.target.file == *file)
    })
}

/// Asks about every merge that is not applied yet. False when the user wants to go on with one.
pub async fn may_quit(cx: &mut AsyncApp) -> bool {
    for window in cx.update(|cx| windows(cx)) {
        let question = window.update(cx, |this, window, cx| {
            this.is_modified(cx).then(|| {
                window.activate_window();
                this.ask_to_leave(window, cx)
            })
        });
        if let Some(Some(question)) = question.log_err()
            && !question.await
        {
            return false;
        }
    }
    true
}

impl MergeWindow {
    fn new(
        target: MergeTarget,
        loaded: Loaded,
        language: Option<Arc<Language>>,
        on_finish: Rc<dyn Fn(&mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Loaded {
            contents,
            versions,
            words,
        } = loaded;
        let three_way = &versions.three_way;
        let panes = [&three_way.left, &three_way.base, &three_way.right].map(|lines| {
            let is_read_only = !std::ptr::eq(lines, &three_way.base);
            new_pane(
                lines.text(),
                is_read_only,
                &target.project,
                language.clone(),
                window,
                cx,
            )
        });
        let [_, result, _] = &panes;
        let snapshot = result.read(cx).buffer().read(cx).snapshot(cx);
        let ranges = three_way
            .chunks
            .iter()
            .map(|chunk| {
                let offsets = three_way.base.offsets(&chunk.base);
                snapshot.anchor_before(MultiBufferOffset(offsets.start))
                    ..snapshot.anchor_after(MultiBufferOffset(offsets.end))
            })
            .collect();

        let mut subscriptions = panes
            .iter()
            .enumerate()
            .map(|(pane, editor)| {
                cx.subscribe_in(
                    editor,
                    window,
                    move |this, _, event: &EditorEvent, window, cx| {
                        this.on_editor_event(pane, event, window, cx);
                    },
                )
            })
            .collect::<Vec<_>>();
        subscriptions.extend(
            panes
                .iter()
                .map(|editor| cx.observe(editor, |_, _, cx| cx.notify())),
        );

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                let may_close = !this.is_busy && !this.is_modified(cx);
                if !may_close {
                    this.cancel(&Cancel, window, cx);
                }
                may_close
            })
            .unwrap_or(true)
        });
        window.focus(&result.focus_handle(cx), cx);
        cx.defer_in(window, |this, window, cx| {
            this.go_to_chunk(0, RESULT, window, cx);
        });

        let mut this = Self {
            title_bar: (!cfg!(target_os = "macos")).then(|| {
                cx.new(|cx| {
                    PlatformTitleBar::new("merge-title-bar", cx).without_system_window_tabs()
                })
            }),
            is_edited_by_hand: is_edited_by_hand(&contents),
            states: vec![ChunkState::default(); versions.three_way.chunks.len()],
            target,
            contents,
            versions,
            words,
            panes,
            ranges,
            transitions: HashMap::default(),
            ignored: IgnoredWhitespace::None,
            highlights_words: true,
            followed: [None; 3],
            is_busy: false,
            problem: None,
            on_finish,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.show_chunks(cx);
        this
    }

    fn result(&self) -> &Entity<Editor> {
        &self.panes[RESULT]
    }

    fn chunks(&self) -> &[Chunk] {
        &self.versions.three_way.chunks
    }

    pub(crate) fn result_text(&self, cx: &App) -> String {
        self.result().read(cx).buffer().read(cx).snapshot(cx).text()
    }

    /// Ignoring whitespace changes what is still open, never what the user has decided already.
    fn kind(&self, index: usize) -> Option<ChunkKind> {
        let chunk = self.chunks().get(index)?;
        let state = self.states.get(index)?;
        Some(if state.handled == [false; 2] {
            self.versions.three_way.kind(chunk, self.ignored)
        } else {
            chunk.kind
        })
    }

    fn is_open(&self, index: usize, side: Side) -> bool {
        let is_handled = self
            .states
            .get(index)
            .is_none_or(|state| state.handled[side.index()]);
        !is_handled
            && self.kind(index).is_some_and(|kind| match kind {
                ChunkKind::OneSide(changed) => changed == side,
                ChunkKind::Same | ChunkKind::Conflict => true,
            })
    }

    fn is_resolved(&self, index: usize) -> bool {
        self.states
            .get(index)
            .is_none_or(|state| state.is_resolved())
    }

    /// The changes and the conflicts that wait for a decision.
    pub(crate) fn open_counts(&self) -> (usize, usize) {
        let mut changes = 0;
        let mut conflicts = 0;
        for index in 0..self.states.len() {
            if self.is_resolved(index) {
                continue;
            }
            if self.kind(index) == Some(ChunkKind::Conflict) {
                conflicts += 1;
            } else {
                changes += 1;
            }
        }
        (changes, conflicts)
    }

    pub(crate) fn is_modified(&self, cx: &App) -> bool {
        self.states
            .iter()
            .any(|state| *state != ChunkState::default())
            || self.result_text(cx) != self.versions.three_way.base.text()
    }

    // Changing the result

    pub(crate) fn accept(
        &mut self,
        index: usize,
        side: Side,
        resolves_conflict: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_open(index, side)
            && let Some(step) = self.step_to_accept(index, side, resolves_conflict)
        {
            self.run(vec![step], window, cx);
        }
    }

    fn step_to_accept(&self, index: usize, side: Side, resolves_conflict: bool) -> Option<Step> {
        let chunk = self.chunks().get(index)?;
        let mut state = *self.states.get(index)?;
        let text = self.versions.three_way.text_of(chunk, side).to_string();
        let edit = if state.is_one_side_taken {
            ChunkEdit::Append(text)
        } else {
            ChunkEdit::Replace(text)
        };
        if self.kind(index)? == ChunkKind::Conflict && !resolves_conflict {
            state.handled[side.index()] = true;
        } else {
            state.handled = [true; 2];
        }
        state.is_one_side_taken = true;
        Some(Step {
            index,
            state,
            edit: Some(edit),
        })
    }

    pub(crate) fn ignore(
        &mut self,
        index: usize,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_open(index, side) {
            return;
        }
        let (Some(kind), Some(state)) = (self.kind(index), self.states.get(index)) else {
            return;
        };
        let mut state = *state;
        if kind == ChunkKind::Conflict {
            state.handled[side.index()] = true;
        } else {
            state.handled = [true; 2];
        }
        self.run(
            vec![Step {
                index,
                state,
                edit: None,
            }],
            window,
            cx,
        );
    }

    /// `None` takes the changes of both sides.
    pub(crate) fn apply_non_conflicting(
        &mut self,
        from: Option<Side>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let steps = (0..self.states.len())
            .filter(|index| !self.is_resolved(*index))
            .filter_map(|index| {
                let side = match self.kind(index)? {
                    ChunkKind::OneSide(side) => side,
                    ChunkKind::Same => from.unwrap_or(Side::Left),
                    ChunkKind::Conflict => return None,
                };
                if from.is_some_and(|from| from != side) {
                    return None;
                }
                self.step_to_accept(index, side, true)
            })
            .collect();
        self.run(steps, window, cx);
    }

    fn simple_conflicts(&self) -> impl Iterator<Item = (usize, &String)> {
        self.words
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                self.states.get(*index) == Some(&ChunkState::default())
                    && self.kind(*index) == Some(ChunkKind::Conflict)
            })
            .filter_map(|(index, words)| Some((index, words.joined.as_ref()?)))
    }

    pub(crate) fn resolve_simple_conflicts(
        &mut self,
        _: &ResolveSimpleConflicts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What the user wrote into a conflict stays.
        let snapshot = self.result().read(cx).buffer().read(cx).snapshot(cx);
        let steps = self
            .simple_conflicts()
            .filter(|(index, _)| {
                self.chunks()
                    .get(*index)
                    .zip(self.ranges.get(*index))
                    .is_some_and(|(chunk, range)| {
                        snapshot.text_for_range(range.clone()).collect::<String>()
                            == self.versions.three_way.base_text_of(chunk)
                    })
            })
            .map(|(index, text)| Step {
                index,
                state: ChunkState::RESOLVED,
                edit: Some(ChunkEdit::Replace(text.clone())),
            })
            .collect::<Vec<_>>();
        if steps.is_empty() {
            self.problem = Some("There are no simple conflicts to resolve.".into());
            cx.notify();
        }
        self.run(steps, window, cx);
    }

    /// Runs steps in the order of their chunks as one transaction.
    fn run(&mut self, steps: Vec<Step>, window: &mut Window, cx: &mut Context<Self>) {
        if steps.is_empty() || self.is_busy {
            return;
        }
        self.problem = None;
        let snapshot = self.result().read(cx).buffer().read(cx).snapshot(cx);
        let mut edits = Vec::new();
        let mut before = Vec::new();
        let mut after = Vec::new();
        for step in steps {
            let (Some(state), Some(range)) =
                (self.states.get_mut(step.index), self.ranges.get(step.index))
            else {
                continue;
            };
            before.push((step.index, *state));
            after.push((step.index, step.state));
            *state = step.state;
            let range = range.start.to_offset(&snapshot)..range.end.to_offset(&snapshot);
            match step.edit {
                Some(ChunkEdit::Replace(text)) => edits.push((range, text)),
                Some(ChunkEdit::Append(text)) => {
                    let written = snapshot.text_for_range(range.clone()).collect::<String>();
                    let needs_break =
                        !text.is_empty() && !written.is_empty() && !written.ends_with('\n');
                    let separator = if needs_break { "\n" } else { "" };
                    edits.push((range.end..range.end, format!("{separator}{text}")));
                }
                None => {}
            }
        }
        let changes_text = edits
            .iter()
            .any(|(range, text)| !range.is_empty() || !text.is_empty());

        let transaction = self.result().clone().update(cx, |editor, cx| {
            // Typing right before or after must not become one step of the undo history with this.
            editor.finalize_last_transaction(cx);
            let transaction = editor.transact(window, cx, |editor, _, cx| {
                editor.buffer().clone().update(cx, |buffer, cx| {
                    if changes_text {
                        buffer.edit(edits, None, cx);
                    } else {
                        // The history drops a transaction without an edit, and an ignored change
                        // could not be undone then.
                        let end = buffer.len(cx);
                        buffer.edit([(end..end, " ")], None, cx);
                        buffer.edit([(end..end + 1_usize, "")], None, cx);
                    }
                });
            });
            editor.finalize_last_transaction(cx);
            transaction
        });
        if let Some(transaction) = transaction {
            self.transitions.insert(
                transaction,
                Transition {
                    before,
                    after,
                    is_undone: false,
                },
            );
        }
        self.show_chunks(cx);
    }

    fn on_editor_event(
        &mut self,
        pane: usize,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            EditorEvent::ScrollPositionChanged { .. } => self.follow(pane, window, cx),
            EditorEvent::Edited { transaction_id } if pane == RESULT => {
                self.restore_states(*transaction_id, false, cx);
            }
            EditorEvent::TransactionUndone { transaction_id } if pane == RESULT => {
                self.restore_states(*transaction_id, true, cx);
            }
            EditorEvent::BufferEdited if pane == RESULT => self.show_chunks(cx),
            _ => {}
        }
    }

    /// An undone transaction comes as edited first and as undone then, a repeated one only as
    /// edited.
    fn restore_states(
        &mut self,
        transaction: TransactionId,
        is_undone: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(transition) = self.transitions.get_mut(&transaction) else {
            return;
        };
        if transition.is_undone == is_undone {
            return;
        }
        transition.is_undone = is_undone;
        let states = if is_undone {
            &transition.before
        } else {
            &transition.after
        };
        for (index, state) in states {
            if let Some(current) = self.states.get_mut(*index) {
                *current = *state;
            }
        }
        self.show_chunks(cx);
    }

    // Moving

    /// The lines of a chunk in the three panes.
    fn rows(&self, index: usize, cx: &App) -> Option<[Range<usize>; 3]> {
        let chunk = self.chunks().get(index)?;
        let range = self.ranges.get(index)?;
        let snapshot = self.result().read(cx).buffer().read(cx).snapshot(cx);
        let start = range.start.to_point(&snapshot);
        let end = range.end.to_point(&snapshot);
        let after_line = |point: Point| point.row as usize + usize::from(point.column > 0);
        let result = if start >= end {
            after_line(start)..after_line(start)
        } else {
            start.row as usize..after_line(end)
        };
        Some([chunk.left.clone(), result, chunk.right.clone()])
    }

    fn scroll_map(&self, from: usize, to: usize, cx: &App) -> ScrollMap {
        ScrollMap::new(
            (0..self.states.len())
                .filter_map(|index| self.rows(index, cx))
                .map(|rows| (rows[from].clone(), rows[to].clone())),
        )
    }

    /// Scrolls the other panes so that the same lines are at the same height.
    fn follow(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (top, height) = self.panes[pane].clone().update(cx, |editor, cx| {
            (
                editor.scroll_position(cx).y,
                editor.visible_line_count().unwrap_or_default(),
            )
        });
        if let Some(followed) = self.followed[pane].take()
            && (followed - top).abs() < 0.01
        {
            return;
        }
        // The lines in the upper third match. At the start of the file that would hide lines.
        let reference = (height / 3.).min(top);
        for other in [LEFT, RESULT, RIGHT] {
            if other == pane {
                continue;
            }
            let target = self.scroll_map(pane, other, cx).map(top + reference) - reference;
            self.followed[other] = self.panes[other].clone().update(cx, |editor, cx| {
                let current = editor.scroll_position(cx);
                editor.set_scroll_position(point(current.x, target.max(0.)), window, cx);
                let reached = editor.scroll_position(cx).y;
                ((reached - current.y).abs() > f64::EPSILON).then_some(reached)
            });
        }
        cx.notify();
    }

    fn focused_pane(&self, window: &Window, cx: &App) -> usize {
        self.panes
            .iter()
            .position(|editor| editor.focus_handle(cx).is_focused(window))
            .unwrap_or(RESULT)
    }

    fn cursor_row(&self, pane: usize, cx: &mut Context<Self>) -> usize {
        self.panes[pane].clone().update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row as usize
        })
    }

    fn go_to_chunk(
        &mut self,
        index: usize,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rows) = self.rows(index, cx) else {
            return;
        };
        let row = rows[pane].start as u32;
        self.panes[pane].clone().update(cx, |editor, cx| {
            editor.go_to_singleton_buffer_point(Point::new(row, 0), window, cx);
        });
    }

    /// Goes to a change that is still open, and starts again at the other end.
    fn go_to_open_chunk(&mut self, is_forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane(window, cx);
        let cursor = self.cursor_row(pane, cx);
        let open = (0..self.states.len())
            .filter(|index| !self.is_resolved(*index))
            .filter_map(|index| Some((index, self.rows(index, cx)?[pane].start)))
            .collect::<Vec<_>>();
        let next = if is_forward {
            open.iter()
                .find(|(_, row)| *row > cursor)
                .or_else(|| open.first())
        } else {
            open.iter()
                .rfind(|(_, row)| *row < cursor)
                .or_else(|| open.last())
        };
        if let Some((index, _)) = next {
            self.go_to_chunk(*index, pane, window, cx);
        }
    }

    fn chunk_at_cursor(&self, window: &Window, cx: &mut Context<Self>) -> Option<usize> {
        let pane = self.focused_pane(window, cx);
        let cursor = self.cursor_row(pane, cx);
        (0..self.states.len()).find(|index| {
            self.rows(*index, cx).is_some_and(|rows| {
                rows[pane].contains(&cursor)
                    || (rows[pane].is_empty() && rows[pane].start == cursor)
            })
        })
    }

    fn accept_at_cursor(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.chunk_at_cursor(window, cx) {
            let pane = self.focused_pane(window, cx);
            self.accept(index, side, false, window, cx);
            // The new text moved the cursor behind it, and the other side of a conflict is next.
            self.go_to_chunk(index, pane, window, cx);
        }
    }

    fn ignore_at_cursor(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.chunk_at_cursor(window, cx) {
            self.ignore(index, side, window, cx);
        }
    }

    // Finishing

    /// Asks each question in turn and goes on when all are confirmed.
    fn confirm(
        &mut self,
        questions: Vec<Question>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if questions.is_empty() {
            then(self, window, cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            for question in questions {
                if !question.ask(cx).await? {
                    return Ok(());
                }
            }
            this.update_in(cx, then)
        })
        .detach_and_log_err(cx);
    }

    fn question_about_edits(&self) -> Option<Question> {
        self.is_edited_by_hand.then(|| Question {
            title: format!("Overwrite your edits in {}?", self.target.name()),
            detail: "The file was edited after the conflict. The versions in this window do not \
                     have these edits."
                .into(),
            yes: "Overwrite",
            no: "Continue Merge",
        })
    }

    pub(crate) fn apply(&mut self, _: &Apply, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let (changes, conflicts) = self.open_counts();
        let mut questions = Vec::new();
        if changes + conflicts > 0 {
            questions.push(Question {
                title: "Apply Changes".into(),
                detail: format!(
                    "{} left unprocessed. Save changes and mark the conflict resolved anyway?",
                    count_sentence(changes, conflicts)
                ),
                yes: "Apply Changes and Mark Resolved",
                no: "Continue Merge",
            });
        }
        questions.extend(self.question_about_edits());
        self.confirm(questions, window, cx, |this, window, cx| {
            match this.versions.form.encode(&this.result_text(cx)) {
                Ok(content) => {
                    this.finish(ConflictResolution::Merged(content), false, window, cx);
                }
                Err(error) => {
                    this.problem = Some(format!("{error:#}").into());
                    cx.notify();
                }
            }
        });
    }

    pub(crate) fn accept_side(
        &mut self,
        side: ConflictSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy {
            return;
        }
        let button = match side {
            ConflictSide::Yours => "Accept Left",
            ConflictSide::Theirs => "Accept Right",
        };
        let mut questions = Vec::new();
        if self.is_modified(cx) {
            questions.push(Question {
                title: button.into(),
                detail: format!(
                    "There are unsaved changes in the result. Discard changes and {} anyway?",
                    button.to_lowercase()
                ),
                yes: "Discard Changes",
                no: "Continue Merge",
            });
        }
        questions.extend(self.question_about_edits());
        self.confirm(questions, window, cx, move |this, window, cx| {
            this.finish(ConflictResolution::Take(side), false, window, cx);
        });
    }

    fn finish(
        &mut self,
        resolution: ConflictResolution,
        overwrites_other_changes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.problem = None;
        cx.notify();
        let repository = self.target.repository.clone();
        let file = self.target.file.clone();
        let expected = if overwrites_other_changes {
            ExpectedFile::Anything
        } else {
            ExpectedFile::Content(self.contents.working_file.clone())
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = resolve(&repository, file, resolution.clone(), expected, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                match result {
                    Ok(ResolveOutcome::Resolved) => {
                        (this.on_finish)(cx);
                        window.remove_window();
                    }
                    Ok(ResolveOutcome::WorkingFileChanged) => {
                        this.ask_about_other_changes(resolution, window, cx);
                    }
                    Err(error) => this.problem = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn ask_about_other_changes(
        &mut self,
        resolution: ConflictResolution,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let question = Question {
            title: format!("Overwrite {}?", self.target.name()),
            detail: "The file was changed after this window opened. Overwriting it loses these \
                     changes."
                .into(),
            yes: "Overwrite",
            no: "Continue Merge",
        };
        self.confirm(vec![question], window, cx, move |this, window, cx| {
            this.finish(resolution, true, window, cx);
        });
    }

    fn ask_to_leave(&self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        let answer = window.prompt(
            PromptLevel::Warning,
            "Cancel File Merge",
            Some("Are you sure you want to exit without applying changes?"),
            &["Exit Without Applying", "Continue Merge"],
            cx,
        );
        cx.background_spawn(async move { answer.await == Ok(0) })
    }

    pub(crate) fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        if !self.is_modified(cx) {
            window.remove_window();
            return;
        }
        let answer = self.ask_to_leave(window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if answer.await {
                cx.update(|window, _| window.remove_window())?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    // Drawing

    /// Colors the lines and the words of the chunks that are still open.
    fn show_chunks(&mut self, cx: &mut Context<Self>) {
        let mut lines: [Vec<(Range<usize>, ChangeColor)>; 3] = Default::default();
        let mut words: [Vec<Range<usize>>; 3] = Default::default();
        let three_way = &self.versions.three_way;
        let snapshot = self.result().read(cx).buffer().read(cx).snapshot(cx);
        for (index, chunk) in three_way.chunks.iter().enumerate() {
            if self.is_resolved(index) {
                continue;
            }
            let Some(range) = self.ranges.get(index) else {
                continue;
            };
            let color = self.color(index);
            let in_result = range.start.to_offset(&snapshot).0..range.end.to_offset(&snapshot).0;
            for (side, pane) in [(Side::Left, LEFT), (Side::Right, RIGHT)] {
                if self.is_open(index, side) {
                    lines[pane].push((three_way.side(side).offsets(chunk.side(side)), color));
                }
            }
            let is_untouched = snapshot.text_for_range(range.clone()).collect::<String>()
                == three_way.base_text_of(chunk);
            if let Some(chunk_words) = self.words.get(index).filter(|_| self.highlights_words) {
                for (side, pane, ranges) in [
                    (Side::Left, LEFT, &chunk_words.left),
                    (Side::Right, RIGHT, &chunk_words.right),
                ] {
                    if self.is_open(index, side) {
                        words[pane].extend(ranges.iter().cloned());
                    }
                }
                if is_untouched {
                    let base_start = three_way.base.offsets(&chunk.base).start;
                    words[RESULT].extend(chunk_words.base.iter().map(|word| {
                        word.start - base_start + in_result.start
                            ..word.end - base_start + in_result.start
                    }));
                }
            }
            lines[RESULT].push((in_result, color));
        }
        words[RESULT].sort_by_key(|range| (range.start, range.end));

        for ((editor, lines), words) in self.panes.iter().zip(lines).zip(words) {
            editor.update(cx, |editor, cx| {
                editor.clear_row_highlights::<ConflictLines>();
                editor.clear_row_highlights::<ModifiedLines>();
                editor.clear_row_highlights::<AddedLines>();
                editor.clear_row_highlights::<DeletedLines>();
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let anchors = |range: Range<usize>| {
                    snapshot.anchor_before(MultiBufferOffset(range.start))
                        ..snapshot.anchor_before(MultiBufferOffset(range.end))
                };
                for (range, color) in lines {
                    if !range.is_empty() {
                        color.highlight(editor, anchors(range), cx);
                    }
                }
                let words = words.into_iter().map(anchors).collect::<Vec<_>>();
                editor.highlight_background(
                    HighlightKey::FeatherMergeWords,
                    &words,
                    |_, theme| theme.status().modified.opacity(0.3),
                    cx,
                );
                cx.notify();
            });
        }
        cx.notify();
    }

    fn color(&self, index: usize) -> ChangeColor {
        let Some(chunk) = self.chunks().get(index) else {
            return ChangeColor::Modified;
        };
        let side = match self.kind(index) {
            Some(ChunkKind::OneSide(side)) => side,
            Some(ChunkKind::Same) => Side::Left,
            Some(ChunkKind::Conflict) | None => return ChangeColor::Conflict,
        };
        if chunk.base.is_empty() {
            ChangeColor::Added
        } else if chunk.side(side).is_empty() {
            ChangeColor::Deleted
        } else {
            ChangeColor::Modified
        }
    }

    /// Where the lines of the chunks are in a pane, from its top edge.
    fn places(
        &self,
        pane: usize,
        rows: &[(usize, [Range<usize>; 3])],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> PanePlaces {
        self.panes[pane].clone().update(cx, |editor, cx| {
            let line_height = editor
                .style(cx)
                .text
                .line_height_in_pixels(window.rem_size());
            let top = editor.scroll_position(cx).y;
            let height = editor.visible_line_count().unwrap_or_default();
            let snapshot = editor.display_snapshot(cx);
            let last_row = snapshot.buffer_snapshot().max_point().row as usize;
            let place = |row: usize| {
                let line = Point::new(row.min(last_row) as u32, 0);
                let display_row = snapshot.point_to_display_point(line, Bias::Left).row().0;
                // The line after the last one, for a text without a line break at its end.
                let display_row = display_row as usize + row.saturating_sub(last_row);
                line_height * ((display_row as f64 - top) as f32)
            };
            PanePlaces {
                height: line_height * (height as f32),
                chunks: rows
                    .iter()
                    .map(|(_, rows)| place(rows[pane].start)..place(rows[pane].end))
                    .collect(),
            }
        })
    }

    fn render_pane(
        &self,
        pane: usize,
        title: SharedString,
        boundaries: Vec<(Pixels, Hsla)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_result = pane == RESULT;
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                h_flex()
                    .h(Metrics::get(cx).row_height.rems())
                    .flex_none()
                    .px_2()
                    .gap_1p5()
                    .when(!is_result, |this| {
                        this.child(
                            Icon::new(IconName::Lock)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(Label::new(title).size(LabelSize::Small).truncate()),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.panes[pane].clone())
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                for (place, color) in boundaries {
                                    let line = Bounds::new(
                                        point(bounds.left(), bounds.top() + place - px(1.)),
                                        size(bounds.size.width, px(2.)),
                                    );
                                    window.paint_quad(fill(line, color));
                                }
                            },
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    ),
            )
    }

    /// The strip between a side and the result, with the shapes that join their lines.
    fn render_strip(
        &self,
        side: Side,
        rows: &[(usize, [Range<usize>; 3])],
        side_places: &PanePlaces,
        result_places: &PanePlaces,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (left_places, right_places) = match side {
            Side::Left => (side_places, result_places),
            Side::Right => (result_places, side_places),
        };
        let mut shapes = Vec::new();
        let mut buttons: Vec<AnyElement> = Vec::new();
        for (position, (index, _)) in rows.iter().enumerate() {
            let (Some(left), Some(right), Some(place)) = (
                left_places.chunks.get(position),
                right_places.chunks.get(position),
                side_places.chunks.get(position),
            ) else {
                continue;
            };
            if !self.is_open(*index, side) {
                continue;
            }
            let is_visible = |place: &Range<Pixels>, places: &PanePlaces| {
                place.end >= px(0.) && place.start <= places.height
            };
            if is_visible(left, left_places) || is_visible(right, right_places) {
                shapes.push((left.clone(), right.clone(), self.color(*index).strip(cx)));
            }
            if is_visible(place, side_places) {
                buttons.push(self.render_chunk_buttons(*index, side, place.start, cx));
            }
        }
        v_flex()
            .w(ui::utils::zoomed(STRIP_WIDTH, cx))
            .h_full()
            .flex_none()
            .child(div().h(Metrics::get(cx).row_height.rems()).flex_none())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(cx.theme().colors().editor_gutter_background)
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                for (left, right, color) in shapes {
                                    paint_shape(bounds, left, right, color, window);
                                }
                            },
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .children(buttons),
            )
    }

    fn render_chunk_buttons(
        &self,
        index: usize,
        side: Side,
        place: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_conflict = self.kind(index) == Some(ChunkKind::Conflict);
        let is_appended = self
            .states
            .get(index)
            .is_some_and(|state| state.is_one_side_taken);
        let icon = match side {
            _ if is_appended => IconName::ArrowDown,
            Side::Left => IconName::ArrowRight,
            Side::Right => IconName::ArrowLeft,
        };
        let (accept_name, ignore_name) = match side {
            Side::Left => ("accept-left-chunk", "ignore-left-chunk"),
            Side::Right => ("accept-right-chunk", "ignore-right-chunk"),
        };
        let accept = IconButton::new((accept_name, index), icon)
            .icon_size(IconSize::Small)
            .aria_label("Accept")
            .tooltip(move |_, cx| {
                let title = if is_appended { "Append" } else { "Accept" };
                if is_conflict {
                    Tooltip::with_meta(title, None, "Ctrl+click to resolve conflict", cx)
                } else {
                    Tooltip::simple(title, cx)
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let resolves_conflict = event.modifiers().secondary(cx);
                this.accept(index, side, resolves_conflict, window, cx);
            }));
        let ignore = IconButton::new((ignore_name, index), IconName::Close)
            .icon_size(IconSize::Small)
            .aria_label("Ignore")
            .tooltip(Tooltip::text("Ignore"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.ignore(index, side, window, cx);
            }));
        let buttons = h_flex().absolute().top(place).gap_0p5();
        match side {
            Side::Left => buttons.left_0().child(ignore).child(accept),
            Side::Right => buttons.right_0().child(accept).child(ignore),
        }
        .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (changes, conflicts) = self.open_counts();
        let is_done = changes + conflicts == 0;
        let has_simple_conflicts = self.simple_conflicts().next().is_some();
        let apply_button = |id: &'static str, label: &'static str, tooltip: &'static str| {
            Button::new(id, label)
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .disabled(changes == 0)
                .tooltip(Tooltip::text(tooltip))
        };
        let this = cx.weak_entity();
        let ignored = self.ignored;
        let ignore_menu = PopoverMenu::new("merge-ignore")
            .trigger(
                Button::new(
                    "merge-ignore-button",
                    format!("Ignore: {}", ignored_name(ignored)),
                )
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for choice in [
                        IgnoredWhitespace::None,
                        IgnoredWhitespace::Trimmed,
                        IgnoredWhitespace::All,
                    ] {
                        let this = this.clone();
                        menu = menu.toggleable_entry(
                            ignored_name(choice),
                            choice == ignored,
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                this.update(cx, |this, cx| {
                                    this.ignored = choice;
                                    this.show_chunks(cx);
                                })
                                .log_err();
                            },
                        );
                    }
                    menu
                }))
            });
        let this = cx.weak_entity();
        let highlights_words = self.highlights_words;
        let highlight_menu = PopoverMenu::new("merge-highlight")
            .trigger(
                Button::new(
                    "merge-highlight-button",
                    if highlights_words {
                        "Highlight Words"
                    } else {
                        "Highlight Lines"
                    },
                )
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for (label, choice) in [("Highlight Lines", false), ("Highlight Words", true)] {
                        let this = this.clone();
                        menu = menu.toggleable_entry(
                            label,
                            choice == highlights_words,
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                this.update(cx, |this, cx| {
                                    this.highlights_words = choice;
                                    this.show_chunks(cx);
                                })
                                .log_err();
                            },
                        );
                    }
                    menu
                }))
            });

        h_flex()
            .flex_none()
            .flex_wrap()
            .px(Metrics::get(cx).header_inset.rems())
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                IconButton::new("previous-change", IconName::ArrowUp)
                    .icon_size(IconSize::Small)
                    .aria_label("Previous Difference")
                    .tab_index(0isize)
                    .disabled(is_done)
                    .tooltip(Tooltip::for_action_title(
                        "Previous Difference",
                        &PreviousChange,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.go_to_open_chunk(false, window, cx);
                    })),
            )
            .child(
                IconButton::new("next-change", IconName::ArrowDown)
                    .icon_size(IconSize::Small)
                    .aria_label("Next Difference")
                    .tab_index(0isize)
                    .disabled(is_done)
                    .tooltip(Tooltip::for_action_title("Next Difference", &NextChange))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.go_to_open_chunk(true, window, cx);
                    })),
            )
            .child(Divider::vertical())
            .child(
                Label::new("Apply non-conflicting changes:")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                apply_button(
                    "apply-left",
                    "Left",
                    "Apply Non-Conflicting Changes from the Left Side",
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.apply_non_conflicting(Some(Side::Left), window, cx);
                })),
            )
            .child(
                apply_button("apply-all", "All", "Apply All Non-Conflicting Changes").on_click(
                    cx.listener(|this, _, window, cx| {
                        this.apply_non_conflicting(None, window, cx);
                    }),
                ),
            )
            .child(
                apply_button(
                    "apply-right",
                    "Right",
                    "Apply Non-Conflicting Changes from the Right Side",
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.apply_non_conflicting(Some(Side::Right), window, cx);
                })),
            )
            .child(Divider::vertical())
            .child(
                Button::new("resolve-simple", "Resolve Simple Conflicts")
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .disabled(!has_simple_conflicts)
                    .tooltip(Tooltip::text(
                        "Join changes of different words in the same lines",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.resolve_simple_conflicts(&ResolveSimpleConflicts, window, cx);
                    })),
            )
            .child(Divider::vertical())
            .child(ignore_menu)
            .child(highlight_menu)
            .child(div().flex_1())
            .child(
                Label::new(if is_done {
                    "All changes have been processed".to_string()
                } else {
                    count_label(changes, conflicts)
                })
                .size(LabelSize::Small)
                .color(if is_done {
                    Color::Success
                } else {
                    Color::Muted
                }),
            )
    }

    /// What the user should know about the file, and what went wrong.
    fn render_notes(&self, cx: &App) -> impl IntoElement {
        let mut notes: Vec<(SharedString, Color)> = Vec::new();
        if let Some(problem) = &self.problem {
            notes.push((problem.clone(), Color::Error));
        }
        if !self.versions.has_base {
            notes.push((
                "Both sides added this file. The result starts with the lines they have in common."
                    .into(),
                Color::Muted,
            ));
        }
        if self.is_edited_by_hand {
            notes.push((
                "The file was edited after the conflict. These edits are not shown here.".into(),
                Color::Warning,
            ));
        }
        if self.versions.has_mixed_line_breaks {
            let label = self.versions.form.line_ending.label();
            notes.push((
                format!("The file mixes line separators. The result gets {label} everywhere.")
                    .into(),
                Color::Warning,
            ));
        }
        v_flex()
            .flex_none()
            .children(notes.into_iter().map(|(note, color)| {
                div()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_0p5()
                    .child(Label::new(note).size(LabelSize::Small).color(color))
            }))
    }

    fn render_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        h_flex()
            .flex_none()
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                Button::new("accept-left", "Accept Left")
                    .for_dialog()
                    .tab_index(0isize)
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.accept_side(ConflictSide::Yours, window, cx);
                    })),
            )
            .child(
                Button::new("accept-right", "Accept Right")
                    .for_dialog()
                    .tab_index(0isize)
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.accept_side(ConflictSide::Theirs, window, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("cancel-merge", "Cancel")
                    .for_dialog()
                    .tab_index(0isize)
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel(&Cancel, window, cx);
                    })),
            )
            .child(
                Button::new("apply-merge", "Apply")
                    .for_dialog()
                    .style(ButtonStyle::Filled)
                    .tab_index(0isize)
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.apply(&Apply, window, cx);
                    })),
            )
    }
}

impl Focusable for MergeWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.result().focus_handle(cx)
    }
}

impl Render for MergeWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);
        if let Some(title_bar) = &self.title_bar {
            let title = format!("Merge Revisions for {}", self.target.name());
            title_bar.update(cx, |title_bar, _| {
                title_bar.set_children([h_flex()
                    .pl_2()
                    .child(Label::new(title).size(LabelSize::Small))
                    .into_any_element()]);
            });
        }

        let rows = (0..self.states.len())
            .filter(|index| !self.is_resolved(*index))
            .filter_map(|index| Some((index, self.rows(index, cx)?)))
            .collect::<Vec<_>>();
        let places = [LEFT, RESULT, RIGHT].map(|pane| self.places(pane, &rows, window, cx));
        // A change without lines in a pane shows as a line between two others.
        let boundaries = [LEFT, RESULT, RIGHT].map(|pane| {
            rows.iter()
                .zip(&places[pane].chunks)
                .filter(|((index, rows), _)| {
                    rows[pane].is_empty()
                        && match pane {
                            LEFT => self.is_open(*index, Side::Left),
                            RIGHT => self.is_open(*index, Side::Right),
                            _ => true,
                        }
                })
                .map(|((index, _), place)| (place.start, self.color(*index).strip(cx)))
                .collect::<Vec<_>>()
        });
        let [left_lines, result_lines, right_lines] = boundaries;
        let [left_places, result_places, right_places] = &places;
        let yours_title = self.target.yours_title.clone();
        let theirs_title = self.target.theirs_title.clone();

        client_side_decorations(
            v_flex()
                .key_context("FeatherMerge")
                .track_focus(&self.focus_handle)
                .size_full()
                .font(ui_font)
                .bg(cx.theme().colors().background)
                .text_color(cx.theme().colors().text)
                .on_action(cx.listener(Self::cancel))
                .on_action(cx.listener(Self::apply))
                .on_action(cx.listener(Self::resolve_simple_conflicts))
                .on_action(cx.listener(|this, _: &workspace::CloseWindow, window, cx| {
                    this.cancel(&Cancel, window, cx);
                }))
                .on_action(cx.listener(|this, _: &AcceptLeft, window, cx| {
                    this.accept_side(ConflictSide::Yours, window, cx);
                }))
                .on_action(cx.listener(|this, _: &AcceptRight, window, cx| {
                    this.accept_side(ConflictSide::Theirs, window, cx);
                }))
                .on_action(cx.listener(|this, _: &NextChange, window, cx| {
                    this.go_to_open_chunk(true, window, cx);
                }))
                .on_action(cx.listener(|this, _: &PreviousChange, window, cx| {
                    this.go_to_open_chunk(false, window, cx);
                }))
                .on_action(cx.listener(|this, _: &AcceptLeftSide, window, cx| {
                    this.accept_at_cursor(Side::Left, window, cx);
                }))
                .on_action(cx.listener(|this, _: &AcceptRightSide, window, cx| {
                    this.accept_at_cursor(Side::Right, window, cx);
                }))
                .on_action(cx.listener(|this, _: &IgnoreLeftSide, window, cx| {
                    this.ignore_at_cursor(Side::Left, window, cx);
                }))
                .on_action(cx.listener(|this, _: &IgnoreRightSide, window, cx| {
                    this.ignore_at_cursor(Side::Right, window, cx);
                }))
                .on_action(cx.listener(|this, _: &ApplyNonConflicting, window, cx| {
                    this.apply_non_conflicting(None, window, cx);
                }))
                .on_action(
                    cx.listener(|this, _: &ApplyNonConflictingLeft, window, cx| {
                        this.apply_non_conflicting(Some(Side::Left), window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &ApplyNonConflictingRight, window, cx| {
                        this.apply_non_conflicting(Some(Side::Right), window, cx);
                    }),
                )
                .on_action(cx.listener(|this, _: &FocusNextPane, window, cx| {
                    let next = (this.focused_pane(window, cx) + 1) % this.panes.len();
                    window.focus(&this.panes[next].focus_handle(cx), cx);
                }))
                .children(self.title_bar.clone())
                .child(self.render_toolbar(cx))
                .child(self.render_notes(cx))
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .items_stretch()
                        .child(self.render_pane(LEFT, yours_title, left_lines, cx))
                        .child(self.render_strip(Side::Left, &rows, left_places, result_places, cx))
                        .child(self.render_pane(RESULT, "Result".into(), result_lines, cx))
                        .child(self.render_strip(
                            Side::Right,
                            &rows,
                            right_places,
                            result_places,
                            cx,
                        ))
                        .child(self.render_pane(RIGHT, theirs_title, right_lines, cx)),
                )
                .child(self.render_buttons(cx))
                .children(workspace::feather_zoom::render_zoom_bubble(window, cx)),
            window,
            cx,
        )
    }
}

struct PanePlaces {
    height: Pixels,
    chunks: Vec<Range<Pixels>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeColor {
    Conflict,
    Modified,
    Added,
    Deleted,
}

struct ConflictLines;
struct ModifiedLines;
struct AddedLines;
struct DeletedLines;

impl ChangeColor {
    fn highlight(self, editor: &mut Editor, range: Range<Anchor>, cx: &mut Context<Editor>) {
        let options = RowHighlightOptions::default();
        match self {
            Self::Conflict => editor.highlight_rows::<ConflictLines>(
                range,
                |cx| Self::Conflict.lines(cx),
                options,
                cx,
            ),
            Self::Modified => editor.highlight_rows::<ModifiedLines>(
                range,
                |cx| Self::Modified.lines(cx),
                options,
                cx,
            ),
            Self::Added => {
                editor.highlight_rows::<AddedLines>(range, |cx| Self::Added.lines(cx), options, cx)
            }
            Self::Deleted => editor.highlight_rows::<DeletedLines>(
                range,
                |cx| Self::Deleted.lines(cx),
                options,
                cx,
            ),
        }
    }

    fn base(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        match self {
            Self::Conflict => status.error,
            Self::Modified => status.modified,
            Self::Added => status.created,
            Self::Deleted => status.hidden,
        }
    }

    fn lines(self, cx: &App) -> Hsla {
        self.base(cx).opacity(0.18)
    }

    fn strip(self, cx: &App) -> Hsla {
        self.base(cx).opacity(0.4)
    }
}

struct Question {
    title: String,
    detail: String,
    yes: &'static str,
    no: &'static str,
}

impl Question {
    async fn ask(&self, cx: &mut AsyncWindowContext) -> Result<bool> {
        let answer = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Warning,
                &self.title,
                Some(&self.detail),
                &[self.yes, self.no],
                cx,
            )
        })?;
        // The prompt can also be closed without an answer.
        Ok(answer.await == Ok(0))
    }
}

fn new_pane(
    text: &str,
    is_read_only: bool,
    project: &Entity<Project>,
    language: Option<Arc<Language>>,
    window: &mut Window,
    cx: &mut Context<MergeWindow>,
) -> Entity<Editor> {
    let languages = project.read(cx).languages().clone();
    let buffer = cx.new(|cx| {
        let mut buffer = Buffer::local(text, cx);
        buffer.set_language_registry(languages);
        buffer.set_language_async(language, cx);
        buffer
    });
    cx.new(|cx| {
        let mut editor = Editor::for_buffer(buffer, None, window, cx);
        editor.set_read_only(is_read_only);
        editor.set_soft_wrap_mode(SoftWrap::None, cx);
        editor.set_show_git_diff_gutter(false, cx);
        editor.set_show_code_actions(false, cx);
        editor.set_show_runnables(false, cx);
        editor.set_show_breakpoints(false, cx);
        editor.hide_minimap_by_default(window, cx);
        editor
    })
}

/// Writes the file and marks it as resolved, in turn with the other Git jobs. An edit that is not
/// saved yet counts as a change of the file.
pub(crate) async fn resolve(
    repository: &Entity<Repository>,
    file: ConflictedFile,
    resolution: ConflictResolution,
    expected: ExpectedFile,
    cx: &mut AsyncApp,
) -> Result<ResolveOutcome> {
    let path = file.path.clone();
    repository
        .update(cx, |repository, cx| repository.save_open_files(&[path], cx))
        .await
        .context("The open file could not be saved first")?;
    let job = repository.update(cx, |repository, _| {
        repository.feather_job(
            "resolve conflicts",
            Some("Resolving conflicts".into()),
            move |git, environment| async move {
                git.resolve_conflict(&file, resolution, expected, &environment)
                    .await
            },
        )
    });
    let result = job.await?;
    repository.update(cx, |repository, cx| repository.rescan(cx));
    result
}

fn paint_shape(
    bounds: Bounds<Pixels>,
    left: Range<Pixels>,
    right: Range<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    // A side without lines still gets a line of its own.
    let visible = |range: Range<Pixels>| {
        if range.end - range.start < px(2.) {
            range.start - px(1.)..range.start + px(1.)
        } else {
            range
        }
    };
    let (left, right) = (visible(left), visible(right));
    let middle = bounds.size.width / 2.;
    let at = |x: Pixels, y: Pixels| point(bounds.left() + x, bounds.top() + y);
    let mut path = PathBuilder::fill();
    path.move_to(at(px(0.), left.start));
    path.cubic_bezier_to(
        at(bounds.size.width, right.start),
        at(middle, left.start),
        at(middle, right.start),
    );
    path.line_to(at(bounds.size.width, right.end));
    path.cubic_bezier_to(
        at(px(0.), left.end),
        at(middle, right.end),
        at(middle, left.end),
    );
    path.close();
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
}

fn ignored_name(ignored: IgnoredWhitespace) -> &'static str {
    match ignored {
        IgnoredWhitespace::None => "None",
        IgnoredWhitespace::Trimmed => "Trim Whitespaces",
        IgnoredWhitespace::All => "Whitespaces",
    }
}

pub(crate) fn count_label(changes: usize, conflicts: usize) -> String {
    let changes = match changes {
        0 => "No changes".to_string(),
        1 => "1 change".to_string(),
        count => format!("{count} changes"),
    };
    let conflicts = match conflicts {
        0 => "No conflicts".to_string(),
        1 => "1 conflict".to_string(),
        count => format!("{count} conflicts"),
    };
    format!("{changes}. {conflicts}")
}

fn count_sentence(changes: usize, conflicts: usize) -> String {
    let named = |count: usize, one: &str, many: &str| match count {
        0 => None,
        1 => Some(format!("one {one}")),
        count => Some(format!("{count} {many}")),
    };
    let parts = [
        named(changes, "change", "changes"),
        named(conflicts, "conflict", "conflicts"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let first = if changes > 0 { changes } else { conflicts };
    let verb = if first == 1 { "is" } else { "are" };
    format!("There {verb} {}", parts.join(" and "))
}

#[cfg(test)]
mod tests;
