use crate::engine::hexadecimal;
use std::{borrow::Cow, sync::Arc};

pub type Row = Vec<CellValue>;

/// What a result holds in one place: the text of the server, never a float or a date of Rust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CellValue {
    Null,
    Text(Arc<str>),
    /// A number of SQLite, where each value has a type of its own. The servers send text, and the
    /// column says that it is a number.
    Number(Arc<str>),
    Binary(Arc<[u8]>),
    /// A value above the limit of the run. It cannot be edited, because Feather does not have it.
    Truncated {
        preview: Arc<str>,
        /// Of the whole value, in bytes.
        length: usize,
        is_binary: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultColumn {
    pub name: Arc<str>,
    pub type_name: Option<Arc<str>>,
    pub is_numeric: bool,
    pub is_json: bool,
    pub is_boolean: bool,
    /// The table column that the values come from. `None` for a computed one.
    pub origin: Option<ColumnOrigin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnOrigin {
    Named {
        schema: Option<Arc<str>>,
        table: Arc<str>,
        column: Arc<str>,
    },
    /// PostgreSQL names the table and the column by numbers.
    Numbered { table: u32, column: i16 },
}

impl CellValue {
    pub fn text(text: impl Into<Arc<str>>) -> Self {
        Self::Text(text.into())
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// What a grid shows. `None` for NULL, which must not look like a text.
    pub fn display(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Null => None,
            Self::Text(text) | Self::Number(text) => Some(Cow::Borrowed(text)),
            Self::Binary(bytes) => Some(Cow::Owned(format!("0x{}", hexadecimal(bytes)))),
            Self::Truncated { preview, .. } => Some(Cow::Borrowed(preview)),
        }
    }

    pub(crate) fn size(&self) -> usize {
        match self {
            Self::Null => 0,
            Self::Text(text) | Self::Number(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
            Self::Truncated { preview, .. } => preview.len(),
        }
    }

    pub(crate) fn from_text(text: &str, limit: usize) -> Self {
        if text.len() <= limit {
            Self::Text(text.into())
        } else {
            Self::Truncated {
                preview: truncated(text, limit).into(),
                length: text.len(),
                is_binary: false,
            }
        }
    }

    pub(crate) fn from_bytes(bytes: &[u8], limit: usize) -> Self {
        if bytes.len() <= limit {
            Self::Binary(bytes.into())
        } else {
            let start = bytes.get(..limit).unwrap_or_default();
            Self::Truncated {
                preview: format!("0x{}", hexadecimal(start)).into(),
                length: bytes.len(),
                is_binary: true,
            }
        }
    }
}

impl ResultColumn {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            type_name: None,
            is_numeric: false,
            is_json: false,
            is_boolean: false,
            origin: None,
        }
    }
}

fn truncated(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_values_keep_their_length_and_whole_characters() {
        assert_eq!(CellValue::from_text("abc", 3), CellValue::text("abc"));
        assert_eq!(
            CellValue::from_text("aéb", 2),
            CellValue::Truncated {
                preview: "a".into(),
                length: 4,
                is_binary: false,
            }
        );
        assert_eq!(
            CellValue::from_bytes(&[1, 2, 3], 2),
            CellValue::Truncated {
                preview: "0x0102".into(),
                length: 3,
                is_binary: true,
            }
        );
    }

    #[test]
    fn null_is_not_a_text() {
        assert_eq!(CellValue::Null.display(), None);
        assert_eq!(CellValue::text("").display().as_deref(), Some(""));
        assert_eq!(
            CellValue::Binary([255].as_slice().into())
                .display()
                .as_deref(),
            Some("0xff")
        );
    }
}
