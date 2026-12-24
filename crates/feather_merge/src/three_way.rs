//! A three-way merge over lines, as `diff3` does it. It knows nothing of Git, of editors and of
//! files: the texts have `\n` as their only line break.

use imara_diff::{Algorithm, Diff, InternedInput};
use std::ops::Range;

/// Longer conflicts are not taken apart into words.
const MOST_COMPARED_WORDS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub const BOTH: [Self; 2] = [Self::Left, Self::Right];

    pub fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkKind {
    /// Only this side changed the lines.
    OneSide(Side),
    /// Both sides made the same change.
    Same,
    Conflict,
}

/// Lines that at least one side changed. Between two chunks there is always a line that all three
/// texts have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub left: Range<usize>,
    pub base: Range<usize>,
    pub right: Range<usize>,
    pub kind: ChunkKind,
}

impl Chunk {
    pub fn side(&self, side: Side) -> &Range<usize> {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    pub fn is_changed_by(&self, side: Side) -> bool {
        match self.kind {
            ChunkKind::OneSide(changed) => changed == side,
            ChunkKind::Same | ChunkKind::Conflict => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IgnoredWhitespace {
    #[default]
    None,
    /// At the start and at the end of a line.
    Trimmed,
    All,
}

/// A text with the places where its lines start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lines {
    text: String,
    /// One more than there are lines. The last one is the length of the text.
    starts: Vec<usize>,
}

impl Lines {
    pub fn new(text: String) -> Self {
        let mut starts = vec![0];
        let mut position = 0;
        for line in text.split_inclusive('\n') {
            position += line.len();
            starts.push(position);
        }
        Self { text, starts }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn count(&self) -> usize {
        self.starts.len() - 1
    }

    /// The place of these lines in the text. Lines that do not exist are at its end.
    pub fn offsets(&self, lines: &Range<usize>) -> Range<usize> {
        let offset = |line: usize| self.starts.get(line).copied().unwrap_or(self.text.len());
        offset(lines.start)..offset(lines.end)
    }

    pub fn slice(&self, lines: &Range<usize>) -> &str {
        self.text.get(self.offsets(lines)).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreeWay {
    pub left: Lines,
    /// The common ancestor, or without one the lines that both sides have in common.
    pub base: Lines,
    pub right: Lines,
    pub chunks: Vec<Chunk>,
}

impl ThreeWay {
    pub fn new(base: Option<String>, left: String, right: String) -> Self {
        match base {
            Some(base) => Self::with_base(base, left, right),
            None => Self::without_base(left, right),
        }
    }

    fn with_base(base: String, left: String, right: String) -> Self {
        let left_changes = changed_lines(&base, &left);
        let right_changes = changed_lines(&base, &right);
        let base = Lines::new(base);
        let left = Lines::new(left);
        let right = Lines::new(right);
        let chunks = joined_changes(&left_changes, &right_changes)
            .into_iter()
            .filter_map(|joined| {
                let old = base.slice(&joined.base);
                let new_left = left.slice(&joined.left);
                let new_right = right.slice(&joined.right);
                let kind = match (new_left == old, new_right == old) {
                    (true, true) => return None,
                    (false, true) => ChunkKind::OneSide(Side::Left),
                    (true, false) => ChunkKind::OneSide(Side::Right),
                    (false, false) if new_left == new_right => ChunkKind::Same,
                    (false, false) => ChunkKind::Conflict,
                };
                Some(Chunk {
                    left: joined.left,
                    base: joined.base,
                    right: joined.right,
                    kind,
                })
            })
            .collect();
        Self {
            left,
            base,
            right,
            chunks,
        }
    }

    /// Nobody can say which side is newer, so every difference is a conflict.
    fn without_base(left: String, right: String) -> Self {
        let changes = changed_lines(&left, &right);
        let left = Lines::new(left);
        let right = Lines::new(right);
        let mut base = String::new();
        let mut base_line = 0;
        let mut left_line = 0;
        let mut chunks = Vec::with_capacity(changes.len());
        for (left_lines, right_lines) in changes {
            let common = left_line..left_lines.start;
            base.push_str(left.slice(&common));
            base_line += common.len();
            left_line = left_lines.end;
            chunks.push(Chunk {
                left: left_lines,
                base: base_line..base_line,
                right: right_lines,
                kind: ChunkKind::Conflict,
            });
        }
        base.push_str(left.slice(&(left_line..left.count())));
        Self {
            left,
            base: Lines::new(base),
            right,
            chunks,
        }
    }

    pub fn side(&self, side: Side) -> &Lines {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    pub fn text_of(&self, chunk: &Chunk, side: Side) -> &str {
        self.side(side).slice(chunk.side(side))
    }

    pub fn base_text_of(&self, chunk: &Chunk) -> &str {
        self.base.slice(&chunk.base)
    }

    /// What a chunk is when some whitespace does not count. A change of one side always stays a
    /// change, because leaving it out would lose it without a word.
    pub fn kind(&self, chunk: &Chunk, ignored: IgnoredWhitespace) -> ChunkKind {
        if chunk.kind != ChunkKind::Conflict || ignored == IgnoredWhitespace::None {
            return chunk.kind;
        }
        let left = self.text_of(chunk, Side::Left);
        let right = self.text_of(chunk, Side::Right);
        if is_same_text(left, right, ignored) {
            return ChunkKind::Same;
        }
        // An empty base says nothing: there one side added the lines and the other blank ones.
        if chunk.base.is_empty() {
            return ChunkKind::Conflict;
        }
        let base = self.base_text_of(chunk);
        if is_same_text(left, base, ignored) {
            ChunkKind::OneSide(Side::Right)
        } else if is_same_text(right, base, ignored) {
            ChunkKind::OneSide(Side::Left)
        } else {
            ChunkKind::Conflict
        }
    }

    /// The merged lines of a conflict whose sides changed different words of it.
    pub fn resolve_by_words(&self, chunk: &Chunk) -> Option<String> {
        if chunk.base.is_empty() {
            return None;
        }
        merge_words(
            self.base_text_of(chunk),
            self.text_of(chunk, Side::Left),
            self.text_of(chunk, Side::Right),
        )
    }
}

/// What a merge of whole files leaves of a conflict.
impl ThreeWay {
    /// The merged text. `None` when at least one conflict needs a decision.
    pub fn resolve_wholly(&self) -> Option<String> {
        let mut text = String::new();
        let mut position = 0;
        for chunk in &self.chunks {
            text.push_str(self.base.slice(&(position..chunk.base.start)));
            match chunk.kind {
                ChunkKind::OneSide(side) => text.push_str(self.text_of(chunk, side)),
                ChunkKind::Same => text.push_str(self.text_of(chunk, Side::Left)),
                ChunkKind::Conflict => text.push_str(&self.resolve_by_words(chunk)?),
            }
            position = chunk.base.end;
        }
        text.push_str(self.base.slice(&(position..self.base.count())));
        Some(text)
    }
}

struct JoinedChange {
    left: Range<usize>,
    base: Range<usize>,
    right: Range<usize>,
}

type Change = (Range<usize>, Range<usize>);

/// Joins the changes of both sides that overlap or touch. Like Git, this takes changes of
/// neighbouring lines for one conflict: each side was written without knowing the other.
fn joined_changes(left_changes: &[Change], right_changes: &[Change]) -> Vec<JoinedChange> {
    let mut left_changes = SideChanges::new(left_changes);
    let mut right_changes = SideChanges::new(right_changes);
    let mut joined = Vec::new();
    while let Some(start) = [left_changes.next_start(), right_changes.next_start()]
        .into_iter()
        .flatten()
        .min()
    {
        let left_start = left_changes.line_of(start);
        let right_start = right_changes.line_of(start);
        let mut end = start;
        while left_changes.take_until(&mut end) || right_changes.take_until(&mut end) {}
        joined.push(JoinedChange {
            left: left_start..left_changes.line_of(end),
            base: start..end,
            right: right_start..right_changes.line_of(end),
        });
    }
    joined
}

struct SideChanges<'a> {
    changes: &'a [Change],
    /// How many lines the changes so far removed from the base and put into the side.
    removed: usize,
    added: usize,
}

impl<'a> SideChanges<'a> {
    fn new(changes: &'a [Change]) -> Self {
        Self {
            changes,
            removed: 0,
            added: 0,
        }
    }

    fn next_start(&self) -> Option<usize> {
        self.changes.first().map(|(base, _)| base.start)
    }

    /// The line of the side for a line of the base that lies behind the changes so far.
    fn line_of(&self, base_line: usize) -> usize {
        base_line + self.added - self.removed
    }

    fn take_until(&mut self, end: &mut usize) -> bool {
        let Some(((base, side), rest)) = self.changes.split_first() else {
            return false;
        };
        if base.start > *end {
            return false;
        }
        *end = base.end.max(*end);
        self.removed += base.len();
        self.added += side.len();
        self.changes = rest;
        true
    }
}

fn changed_lines(old: &str, new: &str) -> Vec<Change> {
    let mut input = InternedInput::<&str>::default();
    input.update_before(old.split_inclusive('\n'));
    input.update_after(new.split_inclusive('\n'));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    // Both sides get the same place for the same change this way.
    diff.postprocess_lines(&input);
    changes_of(&diff)
}

fn changes_of(diff: &Diff) -> Vec<Change> {
    diff.hunks()
        .map(|hunk| {
            (
                hunk.before.start as usize..hunk.before.end as usize,
                hunk.after.start as usize..hunk.after.end as usize,
            )
        })
        .collect()
}

fn is_same_text(first: &str, second: &str, ignored: IgnoredWhitespace) -> bool {
    match ignored {
        IgnoredWhitespace::None => first == second,
        IgnoredWhitespace::Trimmed => first
            .lines()
            .map(str::trim)
            .eq(second.lines().map(str::trim)),
        IgnoredWhitespace::All => {
            let words = |line: &str| {
                line.chars()
                    .filter(|character| !character.is_whitespace())
                    .collect::<String>()
            };
            first.lines().map(words).eq(second.lines().map(words))
        }
    }
}

/// Letters and digits stay together, every other character is a word of its own.
fn words(text: &str) -> Vec<&str> {
    let is_in_word = |character: char| character.is_alphanumeric() || character == '_';
    let mut words = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let length = if is_in_word(first) {
            rest.find(|character: char| !is_in_word(character))
                .unwrap_or(rest.len())
        } else {
            first.len_utf8()
        };
        let (word, remaining) = rest.split_at(length);
        words.push(word);
        rest = remaining;
    }
    words
}

fn changed_word_ranges(old: &[&str], new: &[&str]) -> Vec<Change> {
    let mut input = InternedInput::<&str>::default();
    input.update_before(old.iter().copied());
    input.update_after(new.iter().copied());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_no_heuristic(&input);
    changes_of(&diff)
}

/// `None` when both sides changed the same or neighbouring words in different ways. Whitespace
/// alone does not keep two changes apart: a condition renamed on one side and extended on the other
/// needs a look.
fn merge_words(base: &str, left: &str, right: &str) -> Option<String> {
    let base = words(base);
    let left = words(left);
    let right = words(right);
    if [&base, &left, &right]
        .into_iter()
        .any(|words| words.len() > MOST_COMPARED_WORDS)
    {
        return None;
    }
    let changes = joined_changes(
        &changed_word_ranges(&base, &left),
        &changed_word_ranges(&base, &right),
    );
    let mut merged = String::new();
    let mut position = 0;
    let mut previous_side: Option<Option<Side>> = None;
    for change in changes {
        let common = base.get(position..change.base.start)?;
        let old = base.get(change.base.clone())?;
        let left = left.get(change.left)?;
        let right = right.get(change.right)?;
        let (side, changed_by) = match (left == old, right == old) {
            (_, true) => (left, Some(Side::Left)),
            (true, false) => (right, Some(Side::Right)),
            (false, false) if left == right => (left, None),
            (false, false) => return None,
        };
        if previous_side.is_some_and(|previous| previous != changed_by)
            && common.iter().all(|word| word.trim().is_empty())
        {
            return None;
        }
        previous_side = Some(changed_by);
        merged.extend(common.iter().copied());
        merged.extend(side.iter().copied());
        position = change.base.end;
    }
    merged.extend(base.get(position..)?.iter().copied());
    Some(merged)
}

/// The words that differ, as places in both texts.
pub fn changed_words(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let old_words = words(old);
    let new_words = words(new);
    if old_words.len().max(new_words.len()) > MOST_COMPARED_WORDS {
        return (Vec::new(), Vec::new());
    }
    let changes = changed_word_ranges(&old_words, &new_words);
    let places = |words: &[&str], ranges: Vec<Range<usize>>| {
        let mut starts = vec![0];
        let mut position = 0;
        for word in words {
            position += word.len();
            starts.push(position);
        }
        ranges
            .into_iter()
            .filter(|range| !range.is_empty())
            .filter_map(|range| Some(*starts.get(range.start)?..*starts.get(range.end)?))
            .collect::<Vec<_>>()
    };
    let (old_ranges, new_ranges) = changes.into_iter().unzip();
    (
        places(&old_words, old_ranges),
        places(&new_words, new_ranges),
    )
}

#[cfg(test)]
mod tests;
