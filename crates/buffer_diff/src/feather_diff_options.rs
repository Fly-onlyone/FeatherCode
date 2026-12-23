//! Feather: what a diff view leaves out and how it marks the rest, like the options "Ignore
//! Differences" and "Highlighting Differences" of a JetBrains diff.

use crate::diff_lines;
use imara_diff::{Algorithm, Diff, InternedInput, TokenSource, sources::lines};
use language::{DiffOptions, char_diff_ranges, word_diff_ranges};
use std::ops::Range;

/// The longest text whose characters are compared, in bytes.
const MAXIMUM_LENGTH_FOR_CHARACTERS: usize = 2048;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IgnoredWhitespace {
    #[default]
    None,
    /// At the start and at the end of a line.
    Surrounding,
    /// Anywhere in a line.
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HighlightedDifferences {
    Lines,
    #[default]
    Words,
    Characters,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffViewOptions {
    pub ignored_whitespace: IgnoredWhitespace,
    pub highlighted: HighlightedDifferences,
}

struct LinesWithoutWhitespace<'a> {
    text: &'a str,
    ignored: IgnoredWhitespace,
}

impl TokenSource for LinesWithoutWhitespace<'_> {
    type Token = String;
    type Tokenizer = std::vec::IntoIter<String>;

    fn tokenize(&self) -> Self::Tokenizer {
        lines(self.text)
            .map(|line| match self.ignored {
                IgnoredWhitespace::None => line.to_string(),
                IgnoredWhitespace::Surrounding => line.trim().to_string(),
                IgnoredWhitespace::All => line.split_whitespace().collect(),
            })
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn estimate_tokens(&self) -> u32 {
        u32::try_from(self.text.len() / 32).unwrap_or(u32::MAX)
    }
}

impl DiffViewOptions {
    pub(crate) fn changed_lines(
        self,
        base_text: &str,
        buffer_text: &str,
    ) -> Vec<(Range<u32>, Range<u32>)> {
        let diff = if self.ignored_whitespace == IgnoredWhitespace::None {
            diff_lines(base_text, buffer_text)
        } else {
            let source = |text| LinesWithoutWhitespace {
                text,
                ignored: self.ignored_whitespace,
            };
            let input = InternedInput::new(source(base_text), source(buffer_text));
            let mut diff = Diff::compute(Algorithm::Histogram, &input);
            diff.postprocess_lines(&input);
            diff
        };
        diff.hunks().map(|hunk| (hunk.before, hunk.after)).collect()
    }

    /// The parts of two versions of the same lines that differ.
    pub(crate) fn changed_parts(
        self,
        base_text: &str,
        buffer_text: &str,
        options: DiffOptions,
    ) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
        match self.highlighted {
            HighlightedDifferences::Lines => (Vec::new(), Vec::new()),
            HighlightedDifferences::Characters
                if base_text.len().max(buffer_text.len()) <= MAXIMUM_LENGTH_FOR_CHARACTERS =>
            {
                char_diff_ranges(base_text, buffer_text)
            }
            HighlightedDifferences::Words | HighlightedDifferences::Characters => {
                word_diff_ranges(base_text, buffer_text, options)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_is_ignored_as_asked() {
        let base = "a b\n  c\nd\n";
        let text = "a  b\nc\nD\n";
        let changed = |ignored_whitespace| {
            DiffViewOptions {
                ignored_whitespace,
                ..DiffViewOptions::default()
            }
            .changed_lines(base, text)
        };
        assert_eq!(changed(IgnoredWhitespace::None), [(0..3, 0..3)]);
        assert_eq!(
            changed(IgnoredWhitespace::Surrounding),
            [(0..1, 0..1), (2..3, 2..3)]
        );
        assert_eq!(changed(IgnoredWhitespace::All), [(2..3, 2..3)]);
    }

    #[test]
    fn differences_are_marked_as_asked() {
        let parts = |highlighted| {
            DiffViewOptions {
                highlighted,
                ..DiffViewOptions::default()
            }
            .changed_parts("let first = 1;", "let fist = 1;", DiffOptions::default())
        };
        assert_eq!(parts(HighlightedDifferences::Lines), (vec![], vec![]));
        assert_eq!(
            parts(HighlightedDifferences::Words),
            (vec![4..9], vec![4..8])
        );
        assert_eq!(
            parts(HighlightedDifferences::Characters),
            (vec![6..7], vec![])
        );
    }
}
