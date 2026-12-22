//! Finding the lines of a buffer on which a TODO pattern matches inside a comment.

use std::{ops::Range, sync::Arc};

use anyhow::Result;
use fancy_regex::{Regex, RegexBuilder};
use gpui::{AppContext as _, AsyncApp, Entity};
use language::{Buffer, BufferSnapshot, LanguageRegistry};
use project::search::SearchQuery;
use util::paths::PathMatcher;

use crate::todo_settings::TodoPattern;

/// The longest text of a line that a row shows, in bytes.
const LINE_LIMIT: usize = 200;
/// How much of a long line stays in front of its first match.
const LINE_LEAD: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoLine {
    /// Counted from zero.
    pub row: u32,
    /// The column of the first match, in bytes.
    pub column: u32,
    /// The line without its indentation, cut to a readable length.
    pub text: String,
    /// The matches, as byte ranges of `text`.
    pub highlights: Vec<Range<usize>>,
}

#[derive(Default)]
pub(crate) struct Scan {
    pub lines: Vec<TodoLine>,
    /// Whether there are more matching lines than were asked for.
    pub truncated: bool,
}

#[derive(Default)]
pub(crate) struct Patterns {
    regexes: Vec<Regex>,
    alternatives: Vec<String>,
    pub invalid: Vec<String>,
}

impl Patterns {
    pub fn new(patterns: &[TodoPattern]) -> Self {
        let mut compiled = Self::default();
        for TodoPattern {
            pattern,
            case_sensitive,
        } in patterns
        {
            if pattern.is_empty() {
                continue;
            }
            match RegexBuilder::new(pattern)
                .case_insensitive(!case_sensitive)
                .build()
            {
                Ok(regex) => {
                    compiled.regexes.push(regex);
                    compiled.alternatives.push(if *case_sensitive {
                        format!("(?:{pattern})")
                    } else {
                        format!("(?i:{pattern})")
                    });
                }
                Err(error) => {
                    log::warn!("invalid TODO pattern {pattern:?}: {error}");
                    compiled.invalid.push(pattern.clone());
                }
            }
        }
        compiled
    }

    pub fn is_empty(&self) -> bool {
        self.regexes.is_empty()
    }

    /// The project search that finds every file with a match, in a comment or not.
    pub fn search_query(&self) -> Result<SearchQuery> {
        SearchQuery::regex(
            self.alternatives.join("|"),
            false,
            true,
            false,
            true,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            None,
        )
    }

    /// The matches on one line, in order and without overlaps.
    fn matches(&self, line: &str) -> Vec<Range<usize>> {
        let mut ranges = self
            .regexes
            .iter()
            .flat_map(|regex| {
                regex
                    .find_iter(line)
                    .map_while(std::result::Result::ok)
                    .map(|found| found.range())
            })
            .filter(|range| !range.is_empty())
            .collect::<Vec<_>>();
        ranges.sort_by_key(|range| range.start);

        let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => merged.push(range),
            }
        }
        merged
    }
}

/// A language without a grammar tells no comments apart, so each of its lines counts.
pub(crate) fn scan(snapshot: &BufferSnapshot, patterns: &Patterns, limit: usize) -> Scan {
    let has_grammar = snapshot
        .language()
        .is_some_and(|language| language.grammar().is_some());
    let text = snapshot.text();
    let mut scan = Scan::default();
    let mut line_start = 0;
    for (row, line) in text.split('\n').enumerate() {
        let start = line_start;
        line_start += line.len() + 1;

        let mut matches = patterns.matches(line);
        if has_grammar {
            matches.retain(|range| is_in_comment(snapshot, start + range.start));
        }
        if matches.is_empty() {
            continue;
        }
        if scan.lines.len() >= limit {
            scan.truncated = true;
            break;
        }
        scan.lines.push(todo_line(row as u32, line, &matches));
    }
    scan
}

fn is_in_comment(snapshot: &BufferSnapshot, offset: usize) -> bool {
    // Every layer is asked: a documentation comment can hold a second language, whose own tree
    // knows nothing of the comment around it.
    snapshot
        .syntax_layers_for_range(offset..offset + 1, true)
        .any(|layer| {
            let mut node = layer.node().descendant_for_byte_range(offset, offset + 1);
            while let Some(current) = node {
                if current.kind().contains("comment") {
                    return true;
                }
                node = current.parent();
            }
            false
        })
}

fn todo_line(row: u32, line: &str, matches: &[Range<usize>]) -> TodoLine {
    let first = matches.first().map_or(0, |range| range.start);
    let mut start = (line.len() - line.trim_start().len()).min(first);
    let mut prefix = "";
    if first - start > LINE_LIMIT - LINE_LEAD {
        start = boundary_at_or_before(line, first - LINE_LEAD);
        prefix = "…";
    }
    let mut end = line.trim_end().len().max(start);
    let mut suffix = "";
    if end - start > LINE_LIMIT {
        end = boundary_at_or_before(line, start + LINE_LIMIT);
        suffix = "…";
    }

    let shown = line.get(start..end).unwrap_or_default();
    let highlights = matches
        .iter()
        .filter(|range| range.start < end && range.end > start)
        .map(|range| {
            range.start.max(start) - start + prefix.len()..range.end.min(end) - start + prefix.len()
        })
        .collect();
    TodoLine {
        row,
        column: first as u32,
        // A tab is replaced by one byte, so that the highlights stay where they are.
        text: format!("{prefix}{}{suffix}", shown.replace('\t', " ")),
        highlights,
    }
}

fn boundary_at_or_before(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Scans a buffer in the background, once its syntax tree is there.
pub(crate) async fn scan_buffer(
    buffer: Entity<Buffer>,
    languages: Arc<LanguageRegistry>,
    patterns: Arc<Patterns>,
    limit: usize,
    cx: &mut AsyncApp,
) -> Scan {
    let path_without_language = buffer.read_with(cx, |buffer, cx| {
        if buffer.language().is_some() {
            return None;
        }
        buffer.file().map(|file| file.full_path(cx))
    });

    // A buffer that was just opened gets its language only once the language is loaded, which
    // can be later than this. Its text is parsed in a buffer of its own, so that the project's
    // buffer is left to whoever sets its language.
    let mut parsed = buffer.clone();
    if let Some(path) = path_without_language
        && let Ok(language) = languages.load_language_for_file_path(&path).await
        && language.grammar().is_some()
    {
        let text = buffer.read_with(cx, |buffer, _| buffer.text());
        parsed = cx.new(|cx| {
            let mut copy = Buffer::local(text, cx);
            copy.set_language_registry(languages.clone());
            copy.set_language(Some(language), cx);
            copy
        });
    }

    let parsing = parsed.read_with(cx, |buffer, _| buffer.parsing_idle());
    parsing.await;
    let snapshot = parsed.read_with(cx, |buffer, _| buffer.snapshot());
    cx.background_spawn(async move { scan(&snapshot, &patterns, limit) })
        .await
}
