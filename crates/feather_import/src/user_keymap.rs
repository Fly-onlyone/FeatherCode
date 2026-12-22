//! Writes an import into the user's `keymap.json` as one marked block, so that everything else in
//! the file stays as the user wrote it and a later import replaces only that block.

use std::{collections::HashSet, ops::Range};

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value};
use settings::KeymapFile;

use crate::{
    counterparts::CONTEXT_ORDER,
    keymap::canonical,
    plan::{KeymapPlan, Section},
};

const BEGIN: &str = "// Feather: JetBrains import begins";
const END: &str = "// Feather: JetBrains import ends";

pub(crate) struct Block {
    hash: String,
    text: String,
}

/// The block for a plan, or `None` when the plan changes no binding.
pub(crate) fn render_block(plan: &KeymapPlan) -> Result<Option<Block>> {
    let mut unbinds: Vec<(bool, Map<String, Value>)> = Vec::new();
    for unbinding in &plan.unbindings {
        // An object holds each key once, so a second action on the same keys needs a new section.
        let free = unbinds.iter_mut().find(|(use_key_equivalents, entries)| {
            *use_key_equivalents == unbinding.use_key_equivalents
                && !entries.contains_key(&unbinding.keys)
        });
        match free {
            Some((_, entries)) => {
                entries.insert(unbinding.keys.clone(), unbinding.action.clone());
            }
            None => {
                let mut entries = Map::new();
                entries.insert(unbinding.keys.clone(), unbinding.action.clone());
                unbinds.push((unbinding.use_key_equivalents, entries));
            }
        }
    }

    let mut sections = Vec::new();
    for (use_key_equivalents, entries) in unbinds {
        let mut section = Map::new();
        if use_key_equivalents {
            section.insert("use_key_equivalents".into(), true.into());
        }
        section.insert("unbind".into(), Value::Object(entries));
        sections.push(section);
    }
    for &context in CONTEXT_ORDER {
        let bindings: Map<String, Value> = plan
            .bindings
            .iter()
            .filter(|binding| binding.context == context)
            .map(|binding| (binding.keys.clone(), binding.action.clone()))
            .collect();
        if bindings.is_empty() {
            continue;
        }
        let mut section = Map::new();
        if !context.is_empty() {
            section.insert("context".into(), context.into());
        }
        section.insert("bindings".into(), Value::Object(bindings));
        sections.push(section);
    }
    if sections.is_empty() {
        return Ok(None);
    }

    let name: String = plan
        .keymap_name
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let mut body = format!("  // Keymap: {name}\n");
    for section in sections {
        let json = serde_json::to_string_pretty(&Value::Object(section))?;
        for line in json.lines() {
            body.push_str("  ");
            body.push_str(line);
            body.push('\n');
        }
        body.pop();
        body.push_str(",\n");
    }

    let hash = format!("[{:016x}]", fnv1a(body.as_bytes()));
    let text = format!(
        "  {BEGIN} {hash}. Importing a different keymap replaces the lines up to its end.\n{body}  {END}.\n"
    );
    Ok(Some(Block { hash, text }))
}

/// A hash that stays the same between builds, unlike the standard library's.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

struct Layout {
    opening_bracket: Option<usize>,
    closing_bracket: Option<usize>,
    /// The end of the last token inside the array, and that token's last byte.
    last_token: Option<(usize, u8)>,
    begin: Option<Range<usize>>,
    end: Option<Range<usize>>,
}

/// Finds the outer array and the markers without being misled by strings and comments.
fn scan(text: &str) -> Layout {
    let bytes = text.as_bytes();
    let mut layout = Layout {
        opening_bracket: None,
        closing_bracket: None,
        last_token: None,
        begin: None,
        end: None,
    };
    let mut depth = 0usize;
    let mut position = 0;
    while let Some(&byte) = bytes.get(position) {
        let rest = text.get(position..).unwrap_or_default();
        if byte == b'/' && rest.starts_with("//") {
            let length = rest.find(['\r', '\n']).unwrap_or(rest.len());
            let comment = position..position + length;
            if depth == 1 {
                if rest.starts_with(BEGIN) {
                    layout.begin.get_or_insert(comment);
                } else if rest.starts_with(END) && layout.begin.is_some() {
                    layout.end.get_or_insert(comment);
                }
            }
            position += length;
            continue;
        }
        if byte == b'/' && rest.starts_with("/*") {
            position += rest
                .get(2..)
                .and_then(|inner| inner.find("*/"))
                .map_or(rest.len(), |found| found + 4);
            continue;
        }
        if byte.is_ascii_whitespace() {
            position += 1;
            continue;
        }

        let mut next = position + 1;
        match byte {
            b'"' => {
                while let Some(&inner) = bytes.get(next) {
                    next += if inner == b'\\' { 2 } else { 1 };
                    if inner == b'"' {
                        break;
                    }
                }
            }
            b'[' | b'{' => {
                if depth == 0 && byte == b'[' {
                    layout.opening_bracket.get_or_insert(position);
                }
                depth += 1;
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && byte == b']' {
                    layout.closing_bracket = Some(position);
                    position = next;
                    continue;
                }
            }
            _ => {}
        }
        if depth >= 1 {
            let last = bytes.get(next - 1).copied().unwrap_or(byte);
            layout.last_token = Some((next, last));
        }
        position = next;
    }
    layout
}

/// The start of the line that holds `position`, if only white space precedes it there.
fn line_start(text: &str, position: usize) -> usize {
    let before = text.get(..position).unwrap_or_default();
    let start = before.rfind('\n').map_or(0, |newline| newline + 1);
    if before
        .get(start..)
        .is_some_and(|line| line.trim().is_empty())
    {
        start
    } else {
        position
    }
}

/// The lines of the block in `text`.
fn block_range(text: &str) -> Result<Option<Range<usize>>> {
    let layout = scan(text);
    match (layout.begin, layout.end) {
        (Some(begin), Some(end)) => {
            let rest = text.get(end.end..).unwrap_or_default();
            let newline = if rest.starts_with("\r\n") {
                2
            } else if rest.starts_with('\n') {
                1
            } else {
                0
            };
            Ok(Some(line_start(text, begin.start)..end.end + newline))
        }
        (None, _) => Ok(None),
        (Some(_), None) => bail!(
            "keymap.json has the line that begins an earlier import but not the one that ends it. \
            Delete that line, then import again."
        ),
    }
}

pub(crate) fn has_block(contents: &str) -> bool {
    scan(contents).begin.is_some()
}

fn check(contents: &str) -> Result<()> {
    KeymapFile::parse(contents)
        .map(drop)
        .context("keymap.json has an error. Fix it, then import again")
}

/// The new text of the keymap file, or `None` when it already holds this block.
pub(crate) fn merge(contents: &str, block: Option<&Block>) -> Result<Option<String>> {
    check(contents)?;
    let line_ending = if contents.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let block_text = block.map(|block| block.text.replace('\n', line_ending));

    let mut result = contents.to_string();
    if let Some(range) = block_range(contents)? {
        let unchanged = block.is_some_and(|block| {
            contents
                .get(range.clone())
                .is_some_and(|existing| existing.contains(&block.hash))
        });
        if unchanged {
            return Ok(None);
        }
        result.replace_range(range, block_text.as_deref().unwrap_or_default());
    } else {
        let Some(block_text) = block_text else {
            return Ok(None);
        };
        let layout = scan(contents);
        match layout.closing_bracket {
            Some(mut closing_bracket) => {
                if let Some((end, last)) = layout.last_token
                    && last != b'['
                    && last != b','
                {
                    result.insert(end, ',');
                    closing_bracket += 1;
                }
                let position = line_start(&result, closing_bracket);
                let separator = if result
                    .get(..position)
                    .is_some_and(|before| before.ends_with('\n'))
                {
                    ""
                } else {
                    line_ending
                };
                result.insert_str(position, &format!("{separator}{block_text}"));
            }
            None => {
                if !result.is_empty() && !result.ends_with('\n') {
                    result.push_str(line_ending);
                }
                result.push_str(&format!("[{line_ending}{block_text}]{line_ending}"));
            }
        }
    }
    check(&result).context("the import would damage keymap.json")?;
    Ok(Some(result))
}

/// The user's own bindings on keys that the plan binds too.
pub(crate) fn same_keys(contents: &str, plan: &KeymapPlan) -> Result<Vec<String>> {
    check(contents)?;
    let mut outside = contents.to_string();
    if let Some(range) = block_range(contents)? {
        outside.replace_range(range, "");
    }
    if outside.trim().is_empty() {
        return Ok(Vec::new());
    }
    let planned = plan
        .bindings
        .iter()
        .filter_map(|binding| canonical(&binding.keys))
        .collect::<HashSet<_>>();

    let mut result = Vec::new();
    for section in settings::parse_json_with_comments::<Vec<Section>>(&outside)? {
        for (keys, action) in &section.bindings {
            if canonical(keys).is_some_and(|keys| planned.contains(&keys)) {
                let context = if section.context.is_empty() {
                    "everywhere"
                } else {
                    &section.context
                };
                result.push(format!("{keys}: {action} ({context})"));
            }
        }
    }
    Ok(result)
}
