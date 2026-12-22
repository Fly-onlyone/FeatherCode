use std::ops::Range;
use std::path::PathBuf;

/// A place in a file, as byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub path: PathBuf,
    pub range: Range<usize>,
}

/// Text that was put together from several pieces of a file, and knows where each piece came from.
/// A URL over several lines is one text here, and an error in it still points at the right line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceText {
    text: String,
    /// Where a piece starts in `text`, and where it starts in the file.
    pieces: Vec<(usize, usize)>,
}

impl SourceText {
    pub fn new(text: &str, position: usize) -> Self {
        Self {
            text: text.to_string(),
            pieces: vec![(0, position)],
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn push(&mut self, text: &str, position: usize) {
        self.pieces.push((self.text.len(), position));
        self.text.push_str(text);
    }

    /// The offset in the file of an offset in the text.
    pub fn position(&self, offset: usize) -> usize {
        let index = self.pieces.partition_point(|(start, _)| *start <= offset);
        match index
            .checked_sub(1)
            .and_then(|index| self.pieces.get(index))
        {
            Some((start, position)) => position + (offset - start),
            None => offset,
        }
    }

    /// The part of the file that a part of the text came from.
    pub fn source_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.position(range.start);
        if range.end <= range.start {
            return start..start;
        }
        start..self.position(range.end - 1) + 1
    }

    pub fn range(&self) -> Range<usize> {
        self.source_range(0..self.text.len())
    }
}
