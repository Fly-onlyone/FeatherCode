//! The versions of a file as text, and the form in which the merged text is written.

use crate::three_way::ThreeWay;
use anyhow::{Result, ensure};
use collections::HashSet;
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use file_content::{decode_text, encode_text};
use git::repository::ConflictContents;
use language::LineEnding;

/// More than this many lines take too long to compare and to show side by side.
const MOST_MERGED_LINES: usize = 200_000;
const SHORTEST_MARKER: usize = 7;

/// Why a file can only be taken from one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmergeable {
    MissingSide,
    NotAFile,
    Binary,
    TooLong,
}

impl Unmergeable {
    pub fn reason(self) -> &'static str {
        match self {
            Self::MissingSide => {
                "One side has no such file. Accept one side to keep or delete the file."
            }
            Self::NotAFile => "This is a link or a submodule. Accept one side.",
            Self::Binary => {
                "This file is not text, or its encoding cannot be read. Accept one side."
            }
            Self::TooLong => "This file is too long to be merged here. Accept one side.",
        }
    }
}

/// How the text is stored in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileForm {
    pub encoding: &'static Encoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
}

impl FileForm {
    pub fn encode(&self, text: &str) -> Result<Vec<u8>> {
        ensure!(
            is_unicode(self.encoding) || !self.encoding.encode(text).2,
            "The result has characters that the encoding {} of the file cannot hold.",
            self.encoding.name()
        );
        let text = match self.line_ending {
            LineEnding::Unix => text.to_string(),
            LineEnding::Windows => text.replace('\n', "\r\n"),
        };
        Ok(encode_text(text, self.encoding, self.has_bom))
    }
}

#[derive(Debug)]
pub struct Versions {
    /// Yours at the left, theirs at the right.
    pub three_way: ThreeWay,
    pub form: FileForm,
    pub has_base: bool,
    /// Whether a side uses several kinds of line breaks, which become one kind.
    pub has_mixed_line_breaks: bool,
}

struct Version {
    text: String,
    encoding: &'static Encoding,
    has_bom: bool,
    /// `None` for a text without line breaks.
    line_ending: Option<LineEnding>,
    has_mixed_line_breaks: bool,
}

impl Versions {
    pub fn new(contents: &ConflictContents) -> Result<Self, Unmergeable> {
        let (Some(yours), Some(theirs)) = (&contents.yours, &contents.theirs) else {
            return Err(Unmergeable::MissingSide);
        };
        let yours = Version::decode(yours, None)?;
        // An old encoding can only be guessed, and each version alone could give another one.
        let guessed = (!is_unicode(yours.encoding)).then_some(yours.encoding);
        let theirs = Version::decode(theirs, guessed)?;
        let base = contents
            .base
            .as_ref()
            .map(|base| Version::decode(base, guessed))
            .transpose()?;

        let chosen = |same_as_yours: bool| if same_as_yours { &theirs } else { &yours };
        let base_encoding = base.as_ref().map(|base| (base.encoding, base.has_bom));
        let encoded = chosen(base_encoding == Some((yours.encoding, yours.has_bom)));
        let base_line_ending = base.as_ref().map(|base| base.line_ending);
        let separated = chosen(base_line_ending == Some(yours.line_ending));
        let form = FileForm {
            encoding: encoded.encoding,
            has_bom: encoded.has_bom,
            line_ending: separated
                .line_ending
                .or(yours.line_ending)
                .or(theirs.line_ending)
                .unwrap_or_default(),
        };
        let has_mixed_line_breaks = yours.has_mixed_line_breaks || theirs.has_mixed_line_breaks;
        if [&yours.text, &theirs.text]
            .into_iter()
            .chain(base.as_ref().map(|base| &base.text))
            .any(|text| text.matches('\n').count() > MOST_MERGED_LINES)
        {
            return Err(Unmergeable::TooLong);
        }
        Ok(Self {
            has_base: base.is_some(),
            three_way: ThreeWay::new(base.map(|base| base.text), yours.text, theirs.text),
            form,
            has_mixed_line_breaks,
        })
    }
}

impl Version {
    /// Fails for a text whose bytes would change when it is written again.
    fn decode(bytes: &[u8], guessed: Option<&'static Encoding>) -> Result<Self, Unmergeable> {
        let is_faithful = |text: &str, encoding: &'static Encoding, has_bom: bool| {
            !text.contains('\0') && encode_text(text.to_string(), encoding, has_bom) == bytes
        };
        let decoded = guessed
            .filter(|_| Encoding::for_bom(bytes).is_none())
            .map(|encoding| {
                let text = encoding.decode_without_bom_handling(bytes).0.into_owned();
                (text, encoding, false)
            })
            .filter(|(text, encoding, has_bom)| is_faithful(text, *encoding, *has_bom));
        let (mut text, encoding, has_bom) = match decoded {
            Some(decoded) => decoded,
            None => {
                let decoded = decode_text(bytes.to_vec()).map_err(|_| Unmergeable::Binary)?;
                (decoded.text, decoded.encoding, decoded.has_bom)
            }
        };
        if !is_faithful(&text, encoding, has_bom) {
            return Err(Unmergeable::Binary);
        }

        let windows = text.matches("\r\n").count();
        let all = text.matches('\n').count();
        let line_ending = (all > 0).then_some(if windows * 2 > all {
            LineEnding::Windows
        } else {
            LineEnding::Unix
        });
        let has_mixed_line_breaks =
            (windows > 0 && windows < all) || text.matches('\r').count() > windows;
        LineEnding::normalize(&mut text);
        Ok(Self {
            text,
            encoding,
            has_bom,
            line_ending,
            has_mixed_line_breaks,
        })
    }
}

fn is_unicode(encoding: &'static Encoding) -> bool {
    [UTF_8, UTF_16LE, UTF_16BE].contains(&encoding)
}

/// Whether the file in the working tree holds something that taking a side would lose: lines that no
/// version has, or conflicts whose markers are gone because somebody decided them.
pub fn is_edited_by_hand(contents: &ConflictContents) -> bool {
    let Some(working_file) = &contents.working_file else {
        return false;
    };
    let versions = [&contents.base, &contents.yours, &contents.theirs];
    if versions
        .iter()
        .any(|version| version.as_ref() == Some(working_file))
    {
        return false;
    }
    let lines = |content: &[u8]| {
        content
            .split(|&byte| byte == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line).to_vec())
            .collect::<Vec<_>>()
    };
    let known: HashSet<Vec<u8>> = versions
        .into_iter()
        .flatten()
        .flat_map(|version| lines(version))
        .collect();
    let mut has_marker = false;
    for line in lines(working_file) {
        if is_conflict_marker(&line) {
            has_marker = true;
        } else if !line.is_empty() && !known.contains(&line) {
            return true;
        }
    }
    !has_marker
}

fn is_conflict_marker(line: &[u8]) -> bool {
    line.first().is_some_and(|&first| {
        b"<|=>".contains(&first)
            && line.iter().take_while(|&&byte| byte == first).count() >= SHORTEST_MARKER
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn contents(base: Option<&[u8]>, yours: &[u8], theirs: &[u8]) -> ConflictContents {
        ConflictContents {
            base: base.map(<[u8]>::to_vec),
            yours: Some(yours.to_vec()),
            theirs: Some(theirs.to_vec()),
            working_file: None,
        }
    }

    #[test]
    fn a_changed_line_separator_is_kept_and_is_no_conflict() {
        let versions = Versions::new(&contents(
            Some(b"a\nb\nc\n"),
            b"a\r\nb\r\nc\r\n",
            b"a\nb\nC\n",
        ))
        .unwrap();
        assert_eq!(versions.form.line_ending, LineEnding::Windows);
        assert_eq!(versions.three_way.chunks.len(), 1);
        assert_eq!(versions.form.encode("a\nb\n").unwrap(), b"a\r\nb\r\n");
        assert!(!versions.has_mixed_line_breaks);

        let versions =
            Versions::new(&contents(Some(b"a\r\nb\r\n"), b"a\r\nB\r\n", b"a\nb\n")).unwrap();
        assert_eq!(versions.form.line_ending, LineEnding::Unix);
    }

    #[test]
    fn mixed_line_separators_are_noticed() {
        let versions =
            Versions::new(&contents(Some(b"a\nb\n"), b"a\r\nb\nc\n", b"a\nb\n")).unwrap();
        assert!(versions.has_mixed_line_breaks);
        assert_eq!(versions.form.line_ending, LineEnding::Unix);
    }

    #[test]
    fn an_old_encoding_and_a_byte_order_mark_are_kept() {
        let versions = Versions::new(&contents(
            Some(b"caf\xe9 au lait\n"),
            b"caf\xe9 au lait\nth\xe9 vert\n",
            b"un caf\xe9 au lait\n",
        ))
        .unwrap();
        assert!(versions.three_way.right.text().contains("café"));
        assert_eq!(versions.form.encode("café\n").unwrap(), b"caf\xe9\n");
        versions.form.encode("漢字\n").unwrap_err();

        let versions = Versions::new(&contents(
            Some(b"\xef\xbb\xbfa\n"),
            b"\xef\xbb\xbfa\nb\n",
            b"\xef\xbb\xbfc\n",
        ))
        .unwrap();
        assert!(versions.form.has_bom);
        assert_eq!(versions.form.encode("a\n").unwrap(), b"\xef\xbb\xbfa\n");
    }

    #[test]
    fn what_is_not_text_on_both_sides_is_not_merged() {
        let binary = b"\x89PNG\r\n\x1a\n\0\0\0\0";
        assert_eq!(
            Versions::new(&contents(Some(b"a\n"), b"a\n", binary)).unwrap_err(),
            Unmergeable::Binary
        );
        let mut deleted = contents(Some(b"a\n"), b"a\n", b"");
        deleted.theirs = None;
        assert_eq!(
            Versions::new(&deleted).unwrap_err(),
            Unmergeable::MissingSide
        );
    }

    #[test]
    fn work_in_the_conflicted_file_is_noticed() {
        let mut file = contents(Some(b"a\nb\n"), b"a\nyours\n", b"a\ntheirs\n");
        let mut is_edited = |working_file: Option<&[u8]>| {
            file.working_file = working_file.map(<[u8]>::to_vec);
            is_edited_by_hand(&file)
        };
        assert!(!is_edited(None));
        assert!(!is_edited(Some(b"a\nyours\n")));
        assert!(!is_edited(Some(
            b"a\r\n<<<<<<< HEAD\r\nyours\r\n=======\r\ntheirs\r\n>>>>>>> topic\r\n"
        )));
        assert!(is_edited(Some(
            b"a\n<<<<<<< HEAD\nmy own\n=======\ntheirs\n>>>>>>> topic\n"
        )));
        assert!(is_edited(Some(b"a\nyours\ntheirs\n")));
    }
}
