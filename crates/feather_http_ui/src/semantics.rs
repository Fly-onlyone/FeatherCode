//! The value of a variable at the mouse, and the way to the place where it is written.

use crate::{document::HttpDocument, run::file_name};
use anyhow::Result;
use collections::{HashMap, HashSet};
use editor::{GotoDefinitionKind, RenameTarget, SemanticsProvider};
use feather_http::{
    DescribedVariable, TemplatePart, VariableSource, environment_key_range, template_parts,
};
use futures::future::Shared;
use gpui::{App, AppContext as _, Entity, Task, WeakEntity};
use language::{
    Anchor, Bias, Buffer, BufferId, BufferRow, BufferSnapshot, LanguageServerId, Location,
    ToOffset as _,
};
use project::{
    DebuggerHover, DocumentHighlight, Hover, HoverBlock, HoverBlockKind, InlayHint, LocationLink,
    ProjectTransaction,
    lsp_store::{BufferSemanticTokens, CacheInlayHints, InvalidationStrategy},
};
use std::{ops::Range, rc::Rc, sync::Arc};

const HIDDEN: &str = "••••••";

/// Knows the variables, and leaves everything else to the language servers.
pub struct HttpSemantics {
    pub document: WeakEntity<HttpDocument>,
    pub other: Option<Rc<dyn SemanticsProvider>>,
}

/// The variable at an offset: its range with the braces, and the text between them.
fn expression_at(snapshot: &BufferSnapshot, offset: usize) -> Option<(Range<usize>, String)> {
    let row = snapshot.offset_to_point(offset).row;
    let start = snapshot.point_to_offset(language::Point::new(row, 0));
    let end = start + snapshot.line_len(row) as usize;
    let line: String = snapshot.text_for_range(start..end).collect();
    template_parts(&line)
        .into_iter()
        .find_map(|part| match part {
            TemplatePart::Expression { outer, inner }
                if (outer.start + start..=outer.end + start).contains(&offset) =>
            {
                Some((
                    outer.start + start..outer.end + start,
                    line.get(inner)?.to_string(),
                ))
            }
            _ => None,
        })
}

pub fn hover_text(described: &DescribedVariable) -> String {
    let source = match &described.source {
        Some(VariableSource::Environment { path, environment }) => {
            format!("From “{environment}” in {}.", file_name(path))
        }
        Some(VariableSource::Global) => "Set by a script.".to_string(),
        Some(VariableSource::File(_)) => "Written in this file.".to_string(),
        Some(VariableSource::Dynamic) => {
            "Built in. Each request gets a value of its own.".to_string()
        }
        None => String::new(),
    };
    let value = match (&described.problem, &described.value) {
        (Some(problem), _) => problem.clone(),
        (None, Some(value)) => format!("{} = {value}", described.name),
        (None, None) => format!("{} = {HIDDEN}\nThe value is private.", described.name),
    };
    if source.is_empty() {
        value
    } else {
        format!("{value}\n{source}")
    }
}

impl HttpSemantics {
    fn describe(
        &self,
        snapshot: &BufferSnapshot,
        position: Anchor,
        cx: &mut App,
    ) -> Option<(Range<Anchor>, Task<Result<DescribedVariable, String>>)> {
        let offset = position.to_offset(snapshot);
        let (range, expression) = expression_at(snapshot, offset)?;
        let document = self.document.upgrade()?;
        let described = document.update(cx, |document, cx| {
            document.describe(position, expression, cx)
        })?;
        let range = snapshot.anchor_after(range.start)..snapshot.anchor_before(range.end);
        Some((range, described))
    }
}

impl SemanticsProvider for HttpSemantics {
    fn hover(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        cx: &mut App,
    ) -> Option<Task<Option<Vec<Hover>>>> {
        let snapshot = buffer.read(cx).snapshot();
        let Some((range, described)) = self.describe(&snapshot, position, cx) else {
            return self.other.as_ref()?.hover(buffer, position, cx);
        };
        Some(cx.background_spawn(async move {
            let text = match described.await {
                Ok(described) => hover_text(&described),
                Err(message) => message,
            };
            Some(vec![Hover {
                contents: vec![HoverBlock {
                    text,
                    kind: HoverBlockKind::PlainText,
                }],
                range: Some(range),
                language: None,
            }])
        }))
    }

    fn definitions(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        kind: GotoDefinitionKind,
        cx: &mut App,
    ) -> Option<Task<Result<Option<Vec<LocationLink>>>>> {
        let snapshot = buffer.read(cx).snapshot();
        let Some((range, described)) = self.describe(&snapshot, position, cx) else {
            return self.other.as_ref()?.definitions(buffer, position, kind, cx);
        };
        let project = self
            .document
            .upgrade()?
            .read(cx)
            .store()?
            .read(cx)
            .project()
            .clone();
        let origin = Location {
            buffer: buffer.clone(),
            range,
        };
        Some(cx.spawn(async move |cx| {
            let Ok(described) = described.await else {
                return Ok(None);
            };
            let (buffer, range) = match described.source {
                Some(VariableSource::File(range)) => (origin.buffer.clone(), range),
                Some(VariableSource::Environment { path, environment }) => {
                    let buffer = project
                        .update(cx, |project, cx| project.open_local_buffer(&path, cx))
                        .await?;
                    let text = buffer.read_with(cx, |buffer, _| buffer.text());
                    let range = environment_key_range(&text, &environment, &described.name);
                    (buffer, range.unwrap_or(0..0))
                }
                Some(VariableSource::Global | VariableSource::Dynamic) | None => return Ok(None),
            };
            let range = buffer.read_with(cx, |buffer, _| {
                buffer.anchor_after(buffer.clip_offset(range.start, Bias::Left))
                    ..buffer.anchor_before(buffer.clip_offset(range.end, Bias::Right))
            });
            Ok(Some(vec![LocationLink {
                origin: Some(origin),
                target: Location { buffer, range },
            }]))
        }))
    }

    fn debugger_hover(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        cx: &mut App,
    ) -> Option<Task<Option<DebuggerHover>>> {
        self.other.as_ref()?.debugger_hover(buffer, position, cx)
    }

    fn inline_values(
        &self,
        buffer: Entity<Buffer>,
        range: Range<Anchor>,
        cx: &mut App,
    ) -> Option<Task<Result<Vec<InlayHint>>>> {
        self.other.as_ref()?.inline_values(buffer, range, cx)
    }

    fn applicable_inlay_chunks(
        &self,
        buffer: &Entity<Buffer>,
        ranges: &[Range<Anchor>],
        cx: &mut App,
    ) -> Vec<Range<BufferRow>> {
        match &self.other {
            Some(other) => other.applicable_inlay_chunks(buffer, ranges, cx),
            None => Vec::new(),
        }
    }

    fn invalidate_inlay_hints(&self, for_buffers: &HashSet<BufferId>, cx: &mut App) {
        if let Some(other) = &self.other {
            other.invalidate_inlay_hints(for_buffers, cx);
        }
    }

    fn inlay_hints(
        &self,
        invalidate: InvalidationStrategy,
        buffer: Entity<Buffer>,
        ranges: Vec<Range<Anchor>>,
        known_chunks: Option<(clock::Global, HashSet<Range<BufferRow>>)>,
        cx: &mut App,
    ) -> Option<HashMap<Range<BufferRow>, Task<Result<CacheInlayHints>>>> {
        self.other
            .as_ref()?
            .inlay_hints(invalidate, buffer, ranges, known_chunks, cx)
    }

    fn semantic_tokens(
        &self,
        buffer: Entity<Buffer>,
        cx: &mut App,
    ) -> Option<Shared<Task<Result<BufferSemanticTokens, Arc<anyhow::Error>>>>> {
        self.other.as_ref()?.semantic_tokens(buffer, cx)
    }

    fn supports_inlay_hints(&self, buffer: &Entity<Buffer>, cx: &mut App) -> bool {
        self.other
            .as_ref()
            .is_some_and(|other| other.supports_inlay_hints(buffer, cx))
    }

    fn supports_semantic_tokens(&self, buffer: &Entity<Buffer>, cx: &mut App) -> bool {
        self.other
            .as_ref()
            .is_some_and(|other| other.supports_semantic_tokens(buffer, cx))
    }

    fn document_highlights(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        cx: &mut App,
    ) -> Option<Task<Result<Vec<DocumentHighlight>>>> {
        self.other
            .as_ref()?
            .document_highlights(buffer, position, cx)
    }

    fn range_for_rename(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        cx: &mut App,
    ) -> Task<Result<Option<RenameTarget>>> {
        match &self.other {
            Some(other) => other.range_for_rename(buffer, position, cx),
            None => Task::ready(Ok(None)),
        }
    }

    fn perform_rename(
        &self,
        buffer: &Entity<Buffer>,
        position: Anchor,
        new_name: String,
        language_server_id: Option<LanguageServerId>,
        cx: &mut App,
    ) -> Option<Task<Result<ProjectTransaction>>> {
        self.other
            .as_ref()?
            .perform_rename(buffer, position, new_name, language_server_id, cx)
    }
}
