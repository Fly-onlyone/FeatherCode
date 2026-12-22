//! The text of a file apart from its line breaks and its encoding, which a JetBrains patch does not
//! hold.

use anyhow::{Context as _, Result, ensure};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use file_content::{DecodedText, decode_text, encode_text};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileText {
    /// Keeps the line breaks of the file.
    pub text: String,
    pub encoding: &'static Encoding,
    pub has_bom: bool,
}

/// A line without its line break, and that line break, which only the last line can lack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line<'a> {
    pub text: &'a str,
    pub ending: &'a str,
}

impl FileText {
    /// `None` for a file that is not text, or whose bytes would change when the text is written
    /// again. `charset` is tried before the encoding is guessed.
    pub fn decode(bytes: &[u8], charset: Option<&str>) -> Option<Self> {
        let named = charset
            .and_then(|charset| Encoding::for_label(charset.as_bytes()))
            .filter(|encoding| *encoding != UTF_8 && Encoding::for_bom(bytes).is_none())
            .map(|encoding| Self {
                text: encoding.decode_without_bom_handling(bytes).0.into_owned(),
                encoding,
                has_bom: false,
            })
            .filter(|decoded| decoded.is_faithful(bytes));
        named.or_else(|| {
            let DecodedText {
                text,
                encoding,
                has_bom,
            } = decode_text(bytes.to_vec()).ok()?;
            let decoded = Self {
                text,
                encoding,
                has_bom,
            };
            decoded.is_faithful(bytes).then_some(decoded)
        })
    }

    fn is_faithful(&self, bytes: &[u8]) -> bool {
        !self.text.contains('\0') && self.encode().is_ok_and(|encoded| encoded == bytes)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let is_unicode = [UTF_8, UTF_16LE, UTF_16BE].contains(&self.encoding);
        ensure!(
            is_unicode || !self.encoding.encode(&self.text).2,
            "the text has characters that {} cannot hold",
            self.encoding.name()
        );
        Ok(encode_text(self.text.clone(), self.encoding, self.has_bom))
    }

    pub fn with_text(&self, text: String) -> Self {
        Self {
            text,
            ..self.clone()
        }
    }

    pub fn uses_windows_line_breaks(&self) -> bool {
        uses_windows_line_breaks(&self.text)
    }
}

pub fn encoding_named(charset: &str) -> Result<&'static Encoding> {
    // Java's "UTF-16" writes the high byte first.
    if charset.eq_ignore_ascii_case("UTF-16") {
        return Ok(UTF_16BE);
    }
    Encoding::for_label(charset.as_bytes())
        .with_context(|| format!("Feather does not know the encoding {charset}"))
}

pub fn split_lines(text: &str) -> Vec<Line<'_>> {
    text.split_inclusive('\n')
        .map(|line| {
            let length = if line.ends_with("\r\n") {
                line.len() - 2
            } else if line.ends_with('\n') {
                line.len() - 1
            } else {
                line.len()
            };
            let (text, ending) = line.split_at(length);
            Line { text, ending }
        })
        .collect()
}

pub fn with_unix_line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// What most lines end with. A new line in the file gets the same.
pub fn uses_windows_line_breaks(text: &str) -> bool {
    let all = text.matches('\n').count();
    let windows = text.matches("\r\n").count();
    windows * 2 > all
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::WINDOWS_1252;

    #[test]
    fn text_keeps_its_bytes() {
        let utf_16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("Größe\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let decoded = FileText::decode(&utf_16, None).unwrap();
        assert_eq!(decoded.text, "Größe\r\n");
        assert_eq!(decoded.encoding, UTF_16LE);
        assert!(decoded.has_bom);
        assert!(decoded.uses_windows_line_breaks());
        assert_eq!(decoded.encode().unwrap(), utf_16);

        let decoded = FileText::decode(b"caf\xe9\n", Some("windows-1252")).unwrap();
        assert_eq!(decoded.text, "café\n");
        assert_eq!(decoded.encoding, WINDOWS_1252);
        assert_eq!(decoded.encode().unwrap(), b"caf\xe9\n");
        decoded.with_text("漢".into()).encode().unwrap_err();

        assert_eq!(FileText::decode(b"\x89PNG\r\n\x1a\n\0\0", None), None);
        assert_eq!(FileText::decode(b"", None).unwrap().text, "");
    }

    #[test]
    fn lines_keep_their_breaks() {
        assert_eq!(
            split_lines("a\r\nb\n\nc"),
            [("a", "\r\n"), ("b", "\n"), ("", "\n"), ("c", "")]
                .map(|(text, ending)| Line { text, ending })
        );
        assert!(split_lines("").is_empty());
    }
}
