use std::ops::Range;

/// A piece of text with variables. The ranges are byte offsets in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplatePart {
    Text(Range<usize>),
    /// `outer` includes the braces, `inner` is the expression without spaces around it.
    Expression {
        outer: Range<usize>,
        inner: Range<usize>,
    },
}

/// Splits text at its `{{variables}}`. Braces that never close, or close on another line, stay text.
pub fn template_parts(text: &str) -> Vec<TemplatePart> {
    let mut parts = Vec::new();
    let mut text_start = 0;
    let mut search_from = 0;
    let mut known_close = None;
    while let Some(mut open) = find(text, "{{", search_from) {
        // In `{{{name}}}` the outer pair belongs to the JSON around the variable.
        while text.as_bytes().get(open + 2) == Some(&b'{') {
            open += 1;
        }
        let inner_start = open + 2;
        // Kept between rounds, so that many opening braces before one closing pair stay cheap.
        let close = match known_close {
            Some(close) if close >= inner_start => close,
            _ => match find(text, "}}", inner_start) {
                Some(close) => close,
                None => break,
            },
        };
        known_close = Some(close);
        let content = &text[inner_start..close];
        if let Some(index) = content.rfind(['\n', '\r']) {
            search_from = inner_start + index;
            continue;
        }
        if let Some(index) = content.rfind("{{") {
            search_from = inner_start + index;
            continue;
        }
        if open > text_start {
            parts.push(TemplatePart::Text(text_start..open));
        }
        let leading = content.len() - content.trim_start().len();
        let trimmed = content.trim();
        parts.push(TemplatePart::Expression {
            outer: open..close + 2,
            inner: inner_start + leading..inner_start + leading + trimmed.len(),
        });
        text_start = close + 2;
        search_from = text_start;
    }
    if text_start < text.len() {
        parts.push(TemplatePart::Text(text_start..text.len()));
    }
    parts
}

fn find(text: &str, pattern: &str, from: usize) -> Option<usize> {
    text.get(from..)?.find(pattern).map(|index| index + from)
}

pub(crate) fn has_expression(text: &str) -> bool {
    template_parts(text)
        .iter()
        .any(|part| matches!(part, TemplatePart::Expression { .. }))
}
