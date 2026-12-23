//! Rename in place: the name is edited in the code itself, its other occurrences in the file
//! change with it, and Enter has the language server rename it in the project. Escape gives the
//! old name back.

use std::{ops::Range, time::Instant};

use editor::{Addon, Editor, EditorEvent, HighlightKey, MultiBufferOffset};
use gpui::{App, Context, Entity, KeyContext, Subscription, TaskExt as _, Window};
use language::{Anchor, Buffer, CharKind, LanguageServerId, ToOffset as _, TransactionId};
use project::PrepareRenameResponse;

use crate::notice;

struct InPlaceRename {
    buffer: Entity<Buffer>,
    /// The name where the caret is, which is the one being typed in.
    primary: Range<Anchor>,
    others: Vec<Range<Anchor>>,
    old_name: String,
    language_server_id: Option<LanguageServerId>,
    /// An empty entry in the undo history, back to which the session is undone at its end.
    marker: TransactionId,
    transactions: Vec<TransactionId>,
    /// The state of the text after the last change that was looked at.
    version: clock::Global,
    _subscriptions: [Subscription; 2],
}

/// Empty only while the session is being taken out.
struct Renaming(Option<InPlaceRename>);

impl Addon for Renaming {
    fn extend_key_context(&self, key_context: &mut KeyContext, _: &App) {
        key_context.add("feather_renaming");
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }

    fn to_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Whether the name can be edited in this editor. Elsewhere the box of the editor does the job.
pub(crate) fn can_rename_in_place(editor: &Editor, cx: &App) -> bool {
    editor.mode().is_full()
        && !editor.read_only(cx)
        && editor.project().is_some()
        && editor.buffer().read(cx).is_singleton()
}

pub(crate) fn is_renaming(editor: &Editor) -> bool {
    editor.addon::<Renaming>().is_some()
}

pub(crate) fn start(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if is_renaming(editor) {
        return;
    }
    let Some(project) = editor.project().cloned() else {
        return;
    };
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    let display_snapshot = editor.display_snapshot(cx);
    let head = editor
        .selections
        .newest::<language::Point>(&display_snapshot)
        .head();
    let position = buffer.read(cx).anchor_before(head);
    let version = buffer.read(cx).version();
    let prepared = project.update(cx, |project, cx| {
        project.prepare_rename(buffer.clone(), position, cx)
    });

    cx.spawn_in(window, async move |editor, cx| {
        let prepared = prepared.await;
        let target = editor.update_in(cx, |editor, window, cx| {
            let target = match prepared {
                Ok(PrepareRenameResponse::Success {
                    range,
                    language_server_id,
                }) => Some((range, language_server_id)),
                Ok(PrepareRenameResponse::OnlyUnpreparedRenameSupported) => {
                    let snapshot = buffer.read(cx).snapshot();
                    let (range, kind) = snapshot.surrounding_word(position, None);
                    (kind == Some(CharKind::Word)).then(|| {
                        let range =
                            snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end);
                        (range, None)
                    })
                }
                Ok(PrepareRenameResponse::InvalidPosition) => None,
                Err(error) => {
                    log::info!("the language server cannot rename here: {error:#}");
                    None
                }
            };
            if target.is_none() {
                notice(editor, "This cannot be renamed here", window, cx);
            }
            target
        })?;
        let Some((range, language_server_id)) = target else {
            return anyhow::Ok(());
        };
        let highlights = project.update(cx, |project, cx| {
            project.document_highlights(&buffer, position, cx)
        });
        let highlights = highlights.await.unwrap_or_else(|error| {
            log::info!("the occurrences of the name are not known: {error:#}");
            Vec::new()
        });
        editor.update_in(cx, |editor, window, cx| {
            // Text typed while the server was answering is not to be mistaken for the new name.
            if buffer.read(cx).version() != version || is_renaming(editor) {
                return;
            }
            let others = highlights
                .into_iter()
                .map(|highlight| highlight.range)
                .collect();
            begin(
                editor,
                buffer,
                range,
                others,
                language_server_id,
                window,
                cx,
            );
        })
    })
    .detach_and_log_err(cx);
}

fn text_of(buffer: &Buffer, range: &Range<Anchor>) -> String {
    buffer.text_for_range(range.clone()).collect()
}

fn begin(
    editor: &mut Editor,
    buffer: Entity<Buffer>,
    range: Range<Anchor>,
    others: Vec<Range<Anchor>>,
    language_server_id: Option<LanguageServerId>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let (primary, others, old_name) = {
        let buffer = buffer.read(cx);
        let snapshot = buffer.snapshot();
        // Text typed at either end of a name belongs to it.
        let grows = |range: &Range<Anchor>| {
            snapshot.anchor_before(range.start.to_offset(&snapshot))
                ..snapshot.anchor_after(range.end.to_offset(&snapshot))
        };
        let primary = grows(&range);
        let old_name = text_of(buffer, &primary);
        let primary_offsets = primary.to_offset_range(&snapshot);
        let others = others
            .iter()
            .filter(|other| {
                other.to_offset_range(&snapshot) != primary_offsets
                    && text_of(buffer, other) == old_name
            })
            .map(grows)
            .collect::<Vec<_>>();
        (primary, others, old_name)
    };
    if old_name.is_empty() {
        return;
    }
    let marker = buffer.update(cx, |buffer, _| {
        buffer.finalize_last_transaction();
        let marker = buffer.push_empty_transaction(Instant::now());
        buffer.finalize_last_transaction();
        marker
    });

    let version = buffer.read(cx).version();
    let subscription =
        cx.subscribe_in(
            &cx.entity(),
            window,
            |editor, _, event, window, cx| match event {
                EditorEvent::BufferEdited => follow(editor, window, cx),
                EditorEvent::Edited { transaction_id } => {
                    if let Some(renaming) = session_mut(editor) {
                        renaming.transactions.push(*transaction_id);
                    }
                }
                EditorEvent::SelectionsChanged { local: true } => {
                    if !caret_is_in_name(editor, cx) {
                        cancel(editor, window, cx);
                    }
                }
                EditorEvent::Blurred => cancel(editor, window, cx),
                _ => {}
            },
        );

    let selected = {
        let multi_buffer = editor.buffer().read(cx).snapshot(cx);
        let snapshot = buffer.read(cx).snapshot();
        let marks = std::iter::once(&primary)
            .chain(&others)
            .filter_map(|range| multi_buffer.anchor_range_in_buffer(range.clone()))
            .collect::<Vec<_>>();
        let offsets = primary.to_offset_range(&snapshot);
        (marks, offsets)
    };
    let (marks, offsets) = selected;
    // A tab that closes in the middle must not leave the file half renamed.
    let on_release = cx.on_release(|editor, cx| {
        if let Some(renaming) = session(editor) {
            let buffer = renaming.buffer.clone();
            let edits = old_names(renaming, cx);
            replace(&buffer, edits, cx);
        }
    });
    editor.register_addon(Renaming(Some(InPlaceRename {
        buffer,
        primary,
        others,
        old_name,
        language_server_id,
        marker,
        transactions: Vec::new(),
        version,
        _subscriptions: [subscription, on_release],
    })));
    // A list of words would offer the name being typed, and take its Enter.
    editor.set_show_completions_on_input(Some(false));
    editor.highlight_background(
        HighlightKey::Rename,
        &marks,
        |_, theme| theme.colors().editor_document_highlight_write_background,
        cx,
    );
    editor.change_selections(Default::default(), window, cx, |selections| {
        selections.select_ranges([MultiBufferOffset(offsets.start)..MultiBufferOffset(offsets.end)])
    });
    cx.notify();
}

fn session(editor: &Editor) -> Option<&InPlaceRename> {
    editor.addon::<Renaming>()?.0.as_ref()
}

fn session_mut(editor: &mut Editor) -> Option<&mut InPlaceRename> {
    editor.addon_mut::<Renaming>()?.0.as_mut()
}

/// The edits that give every occurrence its old name again.
fn old_names(renaming: &InPlaceRename, cx: &App) -> Vec<(Range<Anchor>, String)> {
    let buffer = renaming.buffer.read(cx);
    std::iter::once(&renaming.primary)
        .chain(&renaming.others)
        .filter(|range| text_of(buffer, range) != renaming.old_name)
        .map(|range| (range.clone(), renaming.old_name.clone()))
        .collect()
}

trait ToOffsetRange {
    fn to_offset_range(&self, snapshot: &language::BufferSnapshot) -> Range<usize>;
}

impl ToOffsetRange for Range<Anchor> {
    fn to_offset_range(&self, snapshot: &language::BufferSnapshot) -> Range<usize> {
        self.start.to_offset(snapshot)..self.end.to_offset(snapshot)
    }
}

/// Whether every selection lies within the name being edited.
fn caret_is_in_name(editor: &mut Editor, cx: &mut Context<Editor>) -> bool {
    let Some(renaming) = session(editor) else {
        return true;
    };
    let name = renaming
        .primary
        .to_offset_range(&renaming.buffer.read(cx).snapshot());
    let display_snapshot = editor.display_snapshot(cx);
    editor
        .selections
        .all::<MultiBufferOffset>(&display_snapshot)
        .iter()
        .all(|selection| name.start <= selection.start.0 && selection.end.0 <= name.end)
}

/// Gives the other occurrences the text of the name, after it changed.
fn follow(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    let Some(renaming) = session(editor) else {
        return;
    };
    let buffer = renaming.buffer.clone();
    let snapshot = buffer.read(cx).snapshot();
    let name = renaming.primary.to_offset_range(&snapshot);
    let changed_elsewhere = snapshot
        .edits_since::<usize>(&renaming.version)
        .any(|edit| edit.new.start < name.start || edit.new.end > name.end);
    if changed_elsewhere {
        // Somebody else changed the file, so the history stays as it is and only the names go back.
        finish(editor, false, window, cx);
        return;
    }
    let new_name = text_of(buffer.read(cx), &renaming.primary);
    let edits = renaming
        .others
        .iter()
        .filter(|other| text_of(buffer.read(cx), other) != new_name)
        .map(|other| (other.clone(), new_name.clone()))
        .collect::<Vec<_>>();
    let transaction = replace(&buffer, edits, cx);
    let version = buffer.read(cx).version();
    if let Some(renaming) = session_mut(editor) {
        renaming.transactions.extend(transaction);
        renaming.version = version;
    }
}

fn replace(
    buffer: &Entity<Buffer>,
    edits: Vec<(Range<Anchor>, String)>,
    cx: &mut App,
) -> Option<TransactionId> {
    if edits.is_empty() {
        return None;
    }
    buffer.update(cx, |buffer, cx| {
        buffer.start_transaction();
        buffer.edit(edits, None, cx);
        buffer.end_transaction(cx)
    })
}

/// Ends the session with the old names back in the text. With `forget_history`, undo knows
/// nothing of it either.
fn finish(
    editor: &mut Editor,
    forget_history: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> Option<(InPlaceRename, String)> {
    let renaming = editor.addon_mut::<Renaming>()?.0.take()?;
    editor.unregister_addon::<Renaming>();
    editor.set_show_completions_on_input(None);
    editor.clear_background_highlights(HighlightKey::Rename, cx);

    let buffer = renaming.buffer.clone();
    let new_name = text_of(buffer.read(cx), &renaming.primary);
    if forget_history {
        // Undoing what was typed brings back the very characters of the old name. Writing it anew
        // would leave copies of it behind when an earlier change is undone.
        buffer.update(cx, |buffer, cx| {
            buffer.undo_to_transaction(renaming.marker, cx);
            // Only what happened since the session began: an undo may have named older entries.
            for transaction in &renaming.transactions {
                if *transaction > renaming.marker {
                    buffer.forget_transaction(*transaction);
                }
            }
            buffer.forget_transaction(renaming.marker);
        });
    } else {
        let edits = old_names(&renaming, cx);
        replace(&buffer, edits, cx);
    }
    let end = renaming.primary.end.to_offset(&buffer.read(cx).snapshot());
    if editor.is_focused(window) {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(end)..MultiBufferOffset(end)])
        });
    }
    cx.notify();
    Some((renaming, new_name))
}

/// Gives the old name back.
pub(crate) fn cancel(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    finish(editor, true, window, cx);
}

/// Renames in the project to what the name reads now.
pub(crate) fn confirm(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    let Some((renaming, new_name)) = finish(editor, true, window, cx) else {
        return;
    };
    if new_name.trim().is_empty() || new_name == renaming.old_name {
        return;
    }
    let (Some(project), Some(workspace)) = (editor.project().cloned(), editor.workspace()) else {
        return;
    };
    let workspace = workspace.downgrade();
    let title = format!("Rename: {} → {}", renaming.old_name, new_name);
    let renamed = project.update(cx, |project, cx| {
        project.perform_rename(
            renaming.buffer.clone(),
            renaming.primary.start,
            new_name,
            renaming.language_server_id,
            cx,
        )
    });
    cx.spawn_in(window, async move |editor, cx| {
        let transaction = match renamed.await {
            Ok(transaction) => transaction,
            Err(error) => {
                return editor.update_in(cx, |editor, window, cx| {
                    notice(editor, format!("The rename failed: {error:#}"), window, cx)
                });
            }
        };
        Editor::open_project_transaction(&editor, workspace, transaction, title, cx).await
    })
    .detach_and_log_err(cx);
}
