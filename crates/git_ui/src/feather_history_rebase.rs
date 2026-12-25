//! The dialog "Rebasing Commits": what becomes of each commit, in which order, and what the branch
//! looks like afterwards. Nothing happens before "Start Rebasing".

use crate::{
    feather_git_actions::{GitActions, count_commits},
    feather_history::{message_editor, message_field, tab_stops},
    git_graph::{ExtendSelectionDown, ExtendSelectionUp},
};
use editor::{Editor, EditorEvent};
use git::repository::{
    EditableHistory, HistoryCommit, HistoryStep, StepKind, joined_message, problem_of_steps,
};
use gpui::{
    Action, AnyElement, App, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, PromptLevel, SharedString, Subscription, UniformListScrollHandle, WeakEntity,
    Window, actions, uniform_list,
};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::git_store::Repository;
use std::{collections::BTreeSet, ops::Range, sync::Arc};
use ui::{Metrics, ToolWindowHeader, Tooltip, WithScrollbar as _, focus_ring_color, prelude::*};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView};

#[cfg(test)]
mod tests;

actions!(
    git_graph,
    [
        /// Keeps the selected commits as they are.
        PickCommits,
        /// Stops the rebase after the selected commits, so that they can be edited.
        StopToEdit,
        /// Changes the message of the selected commit.
        RewordCommit,
        /// Puts the selected commits into the one before them and joins the messages.
        SquashIntoPrevious,
        /// Puts the selected commits into the one before them and leaves their messages out.
        FixupIntoPrevious,
        /// Leaves the selected commits out.
        DropSelected,
        /// Moves the selected commits up.
        MoveCommitsUp,
        /// Moves the selected commits down.
        MoveCommitsDown,
        /// Moves from the message back to the commits.
        FocusCommits,
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
struct PlannedCommit {
    commit: HistoryCommit,
    kind: StepKind,
    /// The new message, when it is another one than what the commit or its squash would have.
    message: Option<String>,
}

/// A commit as it will be after the rebase.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResultingCommit {
    subject: String,
    /// How many commits it is made of.
    count: usize,
    stops: bool,
}

/// What the dialog changes. The oldest commit comes first, as in Git's own list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RebasePlan {
    start: Vec<PlannedCommit>,
    commits: Vec<PlannedCommit>,
}

impl RebasePlan {
    /// Commits that are marked for a squash into another one of the list go to that one already.
    fn new(history: &EditableHistory, oldest: &str) -> Self {
        let count = history
            .commits
            .iter()
            .position(|commit| commit.sha == oldest)
            .map_or(0, |position| position + 1);
        let mut commits: Vec<PlannedCommit> = Vec::new();
        for commit in history.commits.iter().take(count).rev() {
            let subject = commit.subject();
            let mark = [
                ("fixup! ", StepKind::Fixup),
                ("amend! ", StepKind::Squash),
                ("squash! ", StepKind::Squash),
            ]
            .into_iter()
            .find_map(|(mark, kind)| Some((subject.strip_prefix(mark)?, kind)));
            let target = mark.and_then(|(target, _)| {
                commits.iter().rposition(|planned| {
                    !planned.joins_previous() && planned.commit.subject() == target
                })
            });
            let planned = |kind| PlannedCommit {
                commit: commit.clone(),
                kind,
                message: None,
            };
            match (target, mark) {
                (Some(target), Some((_, kind))) => {
                    let end = commits
                        .iter()
                        .skip(target + 1)
                        .take_while(|planned| planned.joins_previous())
                        .count();
                    commits.insert(target + 1 + end, planned(kind));
                }
                _ => commits.push(planned(StepKind::Pick)),
            }
        }
        Self {
            start: commits.clone(),
            commits,
        }
    }

    fn is_modified(&self) -> bool {
        self.start != self.commits
    }

    fn steps(&self) -> Vec<HistoryStep> {
        self.commits
            .iter()
            .map(|planned| HistoryStep {
                sha: planned.commit.sha.clone(),
                kind: planned.kind,
                message: planned
                    .message
                    .clone()
                    .filter(|_| !planned.joins_previous() && planned.kind != StepKind::Drop),
            })
            .collect()
    }

    fn problem(&self) -> Option<&'static str> {
        problem_of_steps(&self.steps())
    }

    /// The commit that `index` becomes a part of, which can be itself. `None` for a dropped one.
    fn root_of(&self, index: usize) -> Option<usize> {
        let planned = self.commits.get(index)?;
        if planned.kind == StepKind::Drop {
            return None;
        }
        if !planned.joins_previous() {
            return Some(index);
        }
        self.commits
            .iter()
            .take(index)
            .rposition(|planned| planned.kind != StepKind::Drop && !planned.joins_previous())
    }

    /// The commits that become one with the commit at `root`, itself first.
    fn group_of(&self, root: usize) -> Vec<&PlannedCommit> {
        self.commits
            .iter()
            .enumerate()
            .skip(root)
            .take_while(|(index, planned)| {
                *index == root || planned.joins_previous() || planned.kind == StepKind::Drop
            })
            .filter(|(_, planned)| planned.kind != StepKind::Drop)
            .map(|(_, planned)| planned)
            .collect()
    }

    /// The message without what the user wrote.
    fn default_message(&self, root: usize) -> String {
        let group = self.group_of(root);
        let messages = group
            .iter()
            .filter(|planned| planned.kind != StepKind::Fixup)
            .map(|planned| planned.commit.message.as_str())
            .collect::<Vec<_>>();
        match messages.as_slice() {
            [message] => message.to_string(),
            messages => joined_message(messages.iter().copied()),
        }
    }

    fn message(&self, root: usize) -> String {
        self.commits
            .get(root)
            .and_then(|planned| planned.message.clone())
            .unwrap_or_else(|| self.default_message(root))
    }

    fn set_message(&mut self, root: usize, message: &str) {
        let is_default = self.default_message(root).trim() == message.trim();
        if let Some(planned) = self.commits.get_mut(root) {
            planned.message = (!is_default).then(|| message.to_string());
        }
    }

    fn has_new_message(&self, index: usize) -> bool {
        self.commits
            .get(index)
            .is_some_and(|planned| planned.message.is_some())
    }

    fn set_kind(&mut self, selection: &BTreeSet<usize>, kind: StepKind) {
        for index in selection {
            if let Some(planned) = self.commits.get_mut(*index) {
                planned.kind = kind;
            }
        }
    }

    /// Several commits become one with the first of them, a single one with the commit before it.
    /// The answer is where the commits are now, or `None` when there is nothing to join.
    fn join(&mut self, selection: &BTreeSet<usize>, kind: StepKind) -> Option<BTreeSet<usize>> {
        let first = *selection.first()?;
        let root = if selection.len() > 1 {
            // A part of another commit takes the others there as well.
            match self.commits.get(first)?.kind {
                StepKind::Squash | StepKind::Fixup => self.root_of(first)?,
                _ => first,
            }
        } else {
            self.commits
                .iter()
                .take(first)
                .rposition(|planned| planned.kind != StepKind::Drop && !planned.joins_previous())?
        };
        if self.commits.get(root)?.kind == StepKind::Drop {
            self.commits.get_mut(root)?.kind = StepKind::Pick;
        }
        let previous_message = self.has_new_message(root).then(|| self.message(root));

        let joined: Vec<usize> = selection
            .iter()
            .copied()
            .filter(|index| *index != root)
            .collect();
        let mut moved = Vec::new();
        for index in joined.iter().rev() {
            if *index < self.commits.len() {
                moved.push(self.commits.remove(*index));
            }
        }
        moved.reverse();
        let added = moved
            .iter()
            .map(|planned| planned.commit.message.clone())
            .collect::<Vec<_>>();
        let end = root
            + 1
            + self
                .commits
                .iter()
                .skip(root + 1)
                .take_while(|planned| planned.joins_previous())
                .count();
        let count = moved.len();
        for (offset, mut planned) in moved.into_iter().enumerate() {
            planned.kind = kind;
            planned.message = None;
            self.commits.insert(end + offset, planned);
        }
        if let Some(previous_message) = previous_message
            && kind == StepKind::Squash
        {
            let messages =
                std::iter::once(previous_message.as_str()).chain(added.iter().map(String::as_str));
            let message = joined_message(messages);
            self.set_message(root, &message);
        }
        Some((end..end + count).collect())
    }

    /// The answer is where the commits are now. They stay where they are at the end of the list.
    fn shift(&mut self, selection: &BTreeSet<usize>, moves_down: bool) -> BTreeSet<usize> {
        let last = self.commits.len().saturating_sub(1);
        let is_at_end = if moves_down {
            selection.last().is_none_or(|index| *index >= last)
        } else {
            selection.first().is_none_or(|index| *index == 0)
        };
        if is_at_end {
            return selection.clone();
        }
        if moves_down {
            for index in selection.iter().rev() {
                self.commits.swap(*index, index + 1);
            }
            selection.iter().map(|index| index + 1).collect()
        } else {
            for index in selection {
                self.commits.swap(index - 1, *index);
            }
            selection.iter().map(|index| index - 1).collect()
        }
    }

    fn move_to(&mut self, from: usize, to: usize) {
        if from < self.commits.len() && to < self.commits.len() && from != to {
            let planned = self.commits.remove(from);
            self.commits.insert(to, planned);
        }
    }

    /// The branch after the rebase, the oldest commit first.
    fn result(&self) -> Vec<ResultingCommit> {
        self.commits
            .iter()
            .enumerate()
            .filter(|(_, planned)| planned.kind != StepKind::Drop && !planned.joins_previous())
            .map(|(index, planned)| ResultingCommit {
                subject: self
                    .message(index)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                count: self.group_of(index).len(),
                stops: planned.kind == StepKind::Edit,
            })
            .collect()
    }
}

impl PlannedCommit {
    fn joins_previous(&self) -> bool {
        matches!(self.kind, StepKind::Squash | StepKind::Fixup)
    }
}

/// What the mouse carries while a commit is moved.
#[derive(Clone)]
struct DraggedCommit {
    index: usize,
    subject: SharedString,
}

impl Render for DraggedCommit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .elevation_2(cx)
            .max_w(rems(24.))
            .px_2()
            .py_1()
            .child(Label::new(self.subject.clone()).truncate())
    }
}

pub(crate) struct RebaseDialog {
    history: Arc<EditableHistory>,
    actions: WeakEntity<GitActions>,
    repository: Entity<Repository>,
    plan: RebasePlan,
    selection: BTreeSet<usize>,
    /// The row that the arrow keys start from.
    cursor: usize,
    /// Where a selection of several rows started.
    anchor: usize,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    result_scroll_handle: UniformListScrollHandle,
    editor: Entity<Editor>,
    /// The commit whose message is in the editor.
    edited: Option<usize>,
    may_close: bool,
    _subscription: Subscription,
}

impl RebaseDialog {
    pub(crate) fn new(
        oldest: &str,
        history: Arc<EditableHistory>,
        actions: WeakEntity<GitActions>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = message_editor("", window, cx);
        let subscription = cx.subscribe(&editor, |this, editor, event, cx| {
            if matches!(event, EditorEvent::BufferEdited)
                && let Some(root) = this.edited
            {
                let text = editor.read(cx).text(cx);
                this.plan.set_message(root, &text);
                cx.notify();
            }
        });
        let mut this = Self {
            plan: RebasePlan::new(&history, oldest),
            history,
            actions,
            repository,
            selection: BTreeSet::from([0]),
            cursor: 0,
            anchor: 0,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            result_scroll_handle: UniformListScrollHandle::new(),
            editor,
            edited: None,
            may_close: false,
            _subscription: subscription,
        };
        this.show_message(window, cx);
        this
    }

    /// Puts the message of the commit at the cursor into the editor, or that of its squash.
    fn show_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The old commit must not get the text of the new one.
        self.edited = None;
        let root = self.plan.root_of(self.cursor);
        let text = root.map(|root| self.plan.message(root)).unwrap_or_default();
        self.editor.update(cx, |editor, cx| {
            if editor.text(cx) != text {
                editor.set_text(text, window, cx);
            }
            editor.set_read_only(root.is_none());
        });
        self.edited = root;
        cx.notify();
    }

    fn select(&mut self, row: usize, extends: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor = row.min(self.plan.commits.len().saturating_sub(1));
        if !extends {
            self.anchor = self.cursor;
        }
        self.selection = (self.anchor.min(self.cursor)..=self.anchor.max(self.cursor)).collect();
        self.scroll_handle
            .scroll_to_item(self.cursor, gpui::ScrollStrategy::Nearest);
        self.show_message(window, cx);
    }

    /// Selects the rows that an action moved.
    fn follow(&mut self, selection: BTreeSet<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(first) = selection.first() {
            self.cursor = *first;
            self.anchor = *first;
        }
        self.selection = selection;
        self.scroll_handle
            .scroll_to_item(self.cursor, gpui::ScrollStrategy::Nearest);
        self.show_message(window, cx);
    }

    fn click(
        &mut self,
        row: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            if !self.selection.remove(&row) || self.selection.is_empty() {
                self.selection.insert(row);
            }
            self.cursor = row;
            self.anchor = row;
            self.show_message(window, cx);
        } else {
            self.select(row, modifiers.shift, window, cx);
        }
    }

    fn set_kind(&mut self, kind: StepKind, window: &mut Window, cx: &mut Context<Self>) {
        self.plan.set_kind(&self.selection, kind);
        self.show_message(window, cx);
    }

    fn join(&mut self, kind: StepKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(joined) = self.plan.join(&self.selection, kind) else {
            return;
        };
        self.follow(joined, window, cx);
        if kind == StepKind::Squash {
            self.focus_message(window, cx);
        }
    }

    fn shift(&mut self, moves_down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.plan.shift(&self.selection, moves_down);
        self.follow(selection, window, cx);
    }

    fn reword(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.cursor, false, window, cx);
        if self.edited.is_some() {
            self.focus_message(window, cx);
        }
    }

    fn focus_message(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.focus_handle(cx).focus(window, cx);
    }

    fn drop_onto(
        &mut self,
        dragged: &DraggedCommit,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plan.move_to(dragged.index, row);
        self.select(row, false, window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plan.commits = self.plan.start.clone();
        self.select(0, false, window, cx);
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plan.problem().is_some() {
            return;
        }
        let edit = self.history.rebase(self.plan.steps());
        self.may_close = true;
        cx.emit(DismissEvent);
        let repository = self.repository.clone();
        self.actions
            .update(cx, |actions, cx| {
                actions.edit_history("Rebase successful", edit, repository, window, cx);
            })
            .log_err();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_edit = !self.selection.is_empty();
        let can_join = self
            .plan
            .clone()
            .join(&self.selection, StepKind::Fixup)
            .is_some();
        let icon_button =
            |id: &'static str, icon: IconName, title: &'static str, action: Box<dyn Action>| {
                let focus_handle = self.focus_handle.clone();
                let tooltip_action = action.boxed_clone();
                ToolWindowHeader::button(id, icon)
                    .aria_label(title)
                    .tab_index(0isize)
                    .disabled(!can_edit)
                    .tooltip(move |_, cx| {
                        Tooltip::for_action_in(title, tooltip_action.as_ref(), &focus_handle, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_handle.focus(window, cx);
                        window.dispatch_action(action.boxed_clone(), cx);
                    }))
            };
        let text_button =
            |id: &'static str, title: &'static str, is_enabled: bool, action: Box<dyn Action>| {
                let focus_handle = self.focus_handle.clone();
                let tooltip_action = action.boxed_clone();
                Button::new(id, title)
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .disabled(!is_enabled)
                    .tooltip(move |_, cx| {
                        Tooltip::for_action_in(title, tooltip_action.as_ref(), &focus_handle, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_handle.focus(window, cx);
                        window.dispatch_action(action.boxed_clone(), cx);
                    }))
            };
        h_flex()
            .flex_none()
            .flex_wrap()
            .px_1()
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(icon_button(
                "rebase-up",
                IconName::ArrowUp,
                "Move Up",
                MoveCommitsUp.boxed_clone(),
            ))
            .child(icon_button(
                "rebase-down",
                IconName::ArrowDown,
                "Move Down",
                MoveCommitsDown.boxed_clone(),
            ))
            .child(icon_button(
                "rebase-pick",
                IconName::Undo,
                "Pick",
                PickCommits.boxed_clone(),
            ))
            .child(icon_button(
                "rebase-edit",
                IconName::DebugPause,
                "Stop to Edit",
                StopToEdit.boxed_clone(),
            ))
            .child(text_button(
                "rebase-reword",
                "Reword",
                can_edit,
                RewordCommit.boxed_clone(),
            ))
            .child(text_button(
                "rebase-squash",
                "Squash",
                can_join,
                SquashIntoPrevious.boxed_clone(),
            ))
            .child(text_button(
                "rebase-fixup",
                "Fixup",
                can_join,
                FixupIntoPrevious.boxed_clone(),
            ))
            .child(text_button(
                "rebase-drop",
                "Drop",
                can_edit,
                DropSelected.boxed_clone(),
            ))
            .child(div().flex_1())
            .when(self.plan.is_modified(), |this| {
                this.child(
                    Button::new("rebase-reset", "Reset")
                        .label_size(LabelSize::Small)
                        .color(Color::Accent)
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focus_handle.focus(window, cx);
                            this.reset(window, cx);
                        })),
                )
            })
    }

    fn render_row(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let metrics = Metrics::get(cx);
        let planned = self.plan.commits.get(index)?;
        let is_selected = self.selection.contains(&index);
        let is_focused = self.cursor == index && self.focus_handle.is_focused(window);
        let is_dropped = planned.kind == StepKind::Drop;
        let subject = if self.plan.has_new_message(index) && !planned.joins_previous() {
            self.plan
                .message(index)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string()
        } else {
            planned.commit.subject().to_string()
        };
        let (kind, color) = match planned.kind {
            StepKind::Pick if self.plan.has_new_message(index) => ("Reword", Color::Modified),
            StepKind::Pick => ("Pick", Color::Muted),
            StepKind::Edit => ("Stop to Edit", Color::Warning),
            StepKind::Squash => ("Squash", Color::Accent),
            StepKind::Fixup => ("Fixup", Color::Accent),
            StepKind::Drop => ("Drop", Color::Deleted),
        };
        let subject = SharedString::from(subject);
        let colors = cx.theme().colors();
        let (hover, selection, line) = (
            colors.element_hover,
            colors.element_selected,
            colors.border_focused,
        );
        Some(
            h_flex()
                .id(("rebase-commit", index))
                .w_full()
                .h(metrics.row_height.rems())
                .px_2()
                .gap_2()
                .border_1()
                .border_color(if is_focused {
                    focus_ring_color(cx)
                } else {
                    gpui::transparent_black()
                })
                .when(is_selected, |this| this.bg(selection))
                .when(!is_selected, |this| this.hover(|style| style.bg(hover)))
                .child(
                    div().flex_none().w(rems(6.)).child(
                        Label::new(kind)
                            .size(LabelSize::Small)
                            .color(color)
                            .single_line(),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(planned.joins_previous(), |this| this.pl_4())
                        .child(
                            Label::new(subject.clone())
                                .when(is_dropped, |label| {
                                    label.strikethrough().color(Color::Muted)
                                })
                                .truncate(),
                        ),
                )
                .child(
                    Label::new(planned.commit.short_sha().to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .flex_none(),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.click(index, event, window, cx);
                    if event.click_count() > 1 {
                        this.reword(window, cx);
                    }
                }))
                .on_drag(DraggedCommit { index, subject }, |dragged, _, _, cx| {
                    cx.new(|_| dragged.clone())
                })
                .drag_over::<DraggedCommit>(move |style, dragged, _, _| {
                    if dragged.index < index {
                        style.border_b_2().border_color(line)
                    } else {
                        style.border_t_2().border_color(line)
                    }
                })
                .on_drop(
                    cx.listener(move |this, dragged: &DraggedCommit, window, cx| {
                        this.drop_onto(dragged, index, window, cx);
                    }),
                )
                .into_any_element(),
        )
    }

    fn render_commits(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("GitRebaseList")
            .track_focus(&self.focus_handle.clone().tab_index(0).tab_stop(true))
            .flex_1()
            .min_h_0()
            .w_full()
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.select(this.cursor + 1, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.select(this.cursor.saturating_sub(1), false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                this.select(0, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                this.select(usize::MAX, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionDown, window, cx| {
                this.select(this.cursor + 1, true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionUp, window, cx| {
                this.select(this.cursor.saturating_sub(1), true, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &MoveCommitsUp, window, cx| this.shift(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveCommitsDown, window, cx| this.shift(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &PickCommits, window, cx| {
                this.set_kind(StepKind::Pick, window, cx);
            }))
            .on_action(cx.listener(|this, _: &StopToEdit, window, cx| {
                this.set_kind(StepKind::Edit, window, cx);
            }))
            .on_action(cx.listener(|this, _: &DropSelected, window, cx| {
                this.set_kind(StepKind::Drop, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RewordCommit, window, cx| this.reword(window, cx)))
            .on_action(cx.listener(|this, _: &SquashIntoPrevious, window, cx| {
                this.join(StepKind::Squash, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FixupIntoPrevious, window, cx| {
                this.join(StepKind::Fixup, window, cx);
            }))
            .child(
                uniform_list(
                    "rebase-commits",
                    self.plan.commits.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        range
                            .filter_map(|index| this.render_row(index, window, cx))
                            .collect()
                    }),
                )
                .track_scroll(&self.scroll_handle)
                .size_full(),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
    }

    fn render_message(&self, window: &Window, cx: &App) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let title = match self.edited {
            Some(root) if self.plan.group_of(root).len() > 1 => "Message of the squashed commit",
            Some(_) => "Commit message",
            None => "This commit is dropped",
        };
        v_flex()
            .flex_none()
            .p_2()
            .gap(metrics.dialog_label_gap.rems())
            .child(Label::new(title).size(LabelSize::Small).color(Color::Muted))
            .child(message_field(&self.editor, window, cx))
    }

    fn render_result(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The newest commit comes first, as in the log.
        let result = self.plan.result();
        let title = match result.len() {
            0 => "The branch afterwards: none of these commits".to_string(),
            count => format!("The branch afterwards: {}", count_commits(count)),
        };
        let row_height = Metrics::get(cx).row_height.rems();
        let count = result.len();
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .child(Label::new(title).size(LabelSize::Small).color(Color::Muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("rebase-result", count, move |range, _, _| {
                            range
                                .filter_map(|row| {
                                    let commit = result.get(count.checked_sub(row + 1)?)?;
                                    let note = match (commit.count, commit.stops) {
                                        (_, true) => Some("stops here".to_string()),
                                        (1, false) => None,
                                        (count, false) => Some(format!("from {count} commits")),
                                    };
                                    Some(
                                        h_flex()
                                            .w_full()
                                            .h(row_height)
                                            .px_2()
                                            .gap_2()
                                            .child(
                                                Icon::new(IconName::GitCommit)
                                                    .size(IconSize::Small)
                                                    .color(Color::Muted),
                                            )
                                            .child(div().flex_1().min_w_0().child(
                                                Label::new(commit.subject.clone()).truncate(),
                                            ))
                                            .children(note.map(|note| {
                                                Label::new(note)
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted)
                                                    .flex_none()
                                            })),
                                    )
                                })
                                .collect()
                        })
                        .track_scroll(&self.result_scroll_handle)
                        .size_full(),
                    )
                    .vertical_scrollbar_for(&self.result_scroll_handle, window, cx),
            )
    }

    #[cfg(test)]
    pub(crate) fn kinds(&self) -> Vec<(String, StepKind)> {
        self.plan
            .commits
            .iter()
            .map(|planned| (planned.commit.subject().to_string(), planned.kind))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }
}

impl EventEmitter<DismissEvent> for RebaseDialog {}

impl ModalView for RebaseDialog {
    fn on_before_dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        if self.may_close || !self.plan.is_modified() {
            return DismissDecision::Dismiss(true);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Discard changes and cancel rebase?",
            Some("The branch stays as it is."),
            &["Discard", "Continue Rebasing"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| {
                    this.may_close = true;
                    cx.emit(DismissEvent);
                })
                .ok();
            }
        })
        .detach();
        DismissDecision::Pending
    }
}

impl Focusable for RebaseDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RebaseDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let problem = self.plan.problem();
        // In pixels, because a height with a maximum in percent counts in full for the height of
        // the dialog.
        let lists_height = (window.rem_size() * 30.).min(window.viewport_size().height * 0.65);
        v_flex()
            .key_context("GitRebaseDialog")
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                if this.focus_handle.is_focused(window)
                    || this.editor.focus_handle(cx).is_focused(window)
                {
                    this.start(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &FocusCommits, window, cx| {
                this.focus_handle.focus(window, cx);
            }))
            .map(tab_stops)
            .elevation_3(cx)
            .w(rems(64.))
            .max_w(vw(0.95, window))
            .max_h(modal_max_height(window))
            .child(
                div()
                    .debug_selector(|| "rebase-title".into())
                    .flex_none()
                    .px(metrics.dialog_inset_x.rems())
                    .pt(metrics.dialog_inset_y.rems())
                    .pb_2()
                    .child(Headline::new("Rebasing Commits").size(HeadlineSize::XSmall)),
            )
            .child(
                h_flex()
                    .h(lists_height)
                    .min_h_0()
                    .items_stretch()
                    .border_y_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        v_flex()
                            .w(relative(0.55))
                            .border_r_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(self.render_toolbar(cx))
                            .child(self.render_commits(window, cx)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(self.render_message(window, cx))
                            .child(self.render_result(window, cx)),
                    ),
            )
            .child(
                h_flex()
                    .debug_selector(|| "rebase-buttons".into())
                    .flex_none()
                    .px(metrics.dialog_inset_x.rems())
                    .py(metrics.dialog_inset_y.rems())
                    .gap(metrics.dialog_button_gap.rems())
                    .child(div().flex_1().min_w_0().children(problem.map(|problem| {
                        Label::new(problem)
                            .size(LabelSize::Small)
                            .color(Color::Error)
                    })))
                    .child(
                        Button::new("cancel-rebase", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("start-rebase", "Start Rebasing")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .disabled(problem.is_some())
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
    }
}
