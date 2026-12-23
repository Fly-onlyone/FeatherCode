//! Split Line, Complete Current Statement and Move Statement.

use std::{collections::BTreeSet, ops::Range};

use editor::{
    Editor, EditorMode, MultiBufferSnapshot, ToPoint as _,
    actions::{MoveLineDown, MoveLineUp, Newline},
};
use gpui::{App, Context, Window};
use language::{Node, Point, SelectionGoal, ToTreeSitterPoint as _};
use multi_buffer::MultiBufferRow;

/// How far above the cursor the brackets of a statement are looked for.
const BRACKET_LOOKBACK_ROWS: u32 = 200;

const SEMICOLON_LANGUAGES: &[&str] = &[
    "Rust",
    "JavaScript",
    "TypeScript",
    "TSX",
    "Java",
    "C",
    "C++",
    "C#",
    "CSharp",
];

const BLOCK_KEYWORDS: &[&str] = &[
    "if",
    "else",
    "for",
    "foreach",
    "while",
    "loop",
    "match",
    "switch",
    "fn",
    "struct",
    "enum",
    "impl",
    "trait",
    "mod",
    "class",
    "interface",
    "namespace",
    "function",
    "try",
    "catch",
    "finally",
    "do",
    "union",
    "unsafe",
];

const MODIFIERS: &[&str] = &[
    "pub",
    "export",
    "default",
    "async",
    "static",
    "abstract",
    "final",
    "public",
    "private",
    "protected",
    "virtual",
    "override",
    "inline",
    "const",
];

pub(crate) fn can_edit_lines(editor: &Editor, cx: &App) -> bool {
    !matches!(editor.mode(), EditorMode::SingleLine) && !editor.read_only(cx)
}

pub(crate) fn split_line(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if !can_edit_lines(editor, cx) {
        return;
    }
    editor.transact(window, cx, |editor, window, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let display_snapshot = editor.display_snapshot(cx);
        let cursors = editor
            .selections
            .all::<Point>(&display_snapshot)
            .into_iter()
            .map(|selection| {
                let start = selection.start;
                let indent = snapshot.indent_size_for_line(MultiBufferRow(start.row));
                // `Newline` moves an indent that ends at the cursor down with the text, while
                // Split Line leaves the cursor where it is, indent included.
                if selection.is_empty() && indent.len > 0 && start.column == indent.len {
                    let anchor = snapshot.anchor_before(Point::new(start.row, 0));
                    (anchor, Some(indent.chars().collect::<String>()))
                } else {
                    (snapshot.anchor_before(start), None)
                }
            })
            .collect::<Vec<_>>();

        editor.newline(&Newline, window, cx);

        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let removed_indents = cursors
            .iter()
            .filter_map(|(anchor, indent)| {
                let point = anchor.to_point(&snapshot);
                let indent = indent.clone()?;
                (snapshot.line_len(MultiBufferRow(point.row)) == 0).then(|| (point..point, indent))
            })
            .collect::<Vec<_>>();
        editor.edit(removed_indents, cx);

        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let positions = cursors
            .iter()
            .map(|(anchor, indent)| {
                let mut point = anchor.to_point(&snapshot);
                if let Some(indent) = indent {
                    point.column = indent.len() as u32;
                }
                point..point
            })
            .collect::<Vec<_>>();
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges(positions)
        });
    });
}

struct Completion {
    /// The end of the code on the line, where the closing brackets and terminator go.
    insert_at: Point,
    text: String,
    /// Where to break the line, when not at its end.
    break_at: Option<Point>,
}

pub(crate) fn complete_statement(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if !can_edit_lines(editor, cx) {
        return;
    }
    editor.transact(window, cx, |editor, window, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let display_snapshot = editor.display_snapshot(cx);
        let rows = editor
            .selections
            .all::<Point>(&display_snapshot)
            .into_iter()
            .map(|selection| selection.head().row)
            .collect::<BTreeSet<_>>();
        let completions = rows
            .into_iter()
            .map(|row| complete_row(&snapshot, row))
            .collect::<Vec<_>>();

        let cursors = completions
            .iter()
            .map(|completion| match completion.break_at {
                Some(point) => snapshot.anchor_before(point),
                None => {
                    let row = completion.insert_at.row;
                    let line_end = Point::new(row, snapshot.line_len(MultiBufferRow(row)));
                    snapshot.anchor_after(line_end)
                }
            })
            .collect::<Vec<_>>();
        let edits = completions
            .into_iter()
            .filter(|completion| !completion.text.is_empty())
            .map(|completion| (completion.insert_at..completion.insert_at, completion.text))
            .collect::<Vec<_>>();
        editor.edit(edits, cx);

        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let positions = cursors
            .iter()
            .map(|anchor| {
                let point = anchor.to_point(&snapshot);
                point..point
            })
            .collect::<Vec<_>>();
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges(positions)
        });
        editor.newline(&Newline, window, cx);
    });
}

fn complete_row(snapshot: &MultiBufferSnapshot, row: u32) -> Completion {
    let line = line_text(snapshot, row);
    let line_start = snapshot.point_to_offset(Point::new(row, 0));
    let mut code_end = 0;
    for (column, character) in line.char_indices() {
        let offset = line_start.0 + column;
        if !character.is_whitespace() && !is_within(snapshot, offset, character, &["comment"]) {
            code_end = column + character.len_utf8();
        }
    }
    let code = line.get(..code_end).unwrap_or(&line).trim_start();
    let mut completion = Completion {
        insert_at: Point::new(row, code_end as u32),
        text: String::new(),
        break_at: None,
    };
    if code.is_empty() {
        return completion;
    }

    let mut open_brackets = open_brackets(snapshot, row, code_end);
    let mut statement_start = row;
    while let Some(open) = open_brackets.pop() {
        if open.bracket == '{' {
            if open.row == row && open.column + 1 == code_end {
                // A block was just opened, so the next line belongs inside it.
                return completion;
            }
            if open.row < statement_start {
                open_brackets.push(open);
                break;
            }
        }
        statement_start = statement_start.min(open.row);
        completion.text.push(open.closing);
    }

    let statement = line_text(snapshot, statement_start);
    if code.ends_with("{}") && starts_block(&statement) {
        completion.break_at = Some(Point::new(row, code_end as u32 - 1));
        return completion;
    }

    let language = snapshot
        .language_at(line_start)
        .map(|language| language.name());
    let uses_semicolon =
        language.is_some_and(|language| SEMICOLON_LANGUAGES.contains(&language.as_ref()));
    let enclosing_line = open_brackets
        .iter()
        .rev()
        .find(|open| open.bracket == '{')
        .map(|open| {
            let line = line_text(snapshot, open.row);
            line.get(..open.column).unwrap_or(&line).to_string()
        });
    if uses_semicolon
        && needs_semicolon(
            code,
            &completion.text,
            &statement,
            enclosing_line.as_deref(),
        )
    {
        completion.text.push(';');
    }
    completion
}

fn needs_semicolon(
    code: &str,
    closers: &str,
    statement: &str,
    enclosing_line: Option<&str>,
) -> bool {
    let statement = statement.trim_start();
    if statement.starts_with('#') || statement.starts_with('@') || starts_block(statement) {
        return false;
    }
    if closers.is_empty() && code.chars().all(|character| character == '}') {
        return false;
    }
    if closers.is_empty() && code.ends_with([';', '{', ',', ':']) {
        return false;
    }
    // A method header in Java or C# ends with its parameters and takes a body.
    let finished = format!("{code}{closers}");
    if ["public ", "private ", "protected "]
        .iter()
        .any(|modifier| statement.starts_with(modifier))
        && finished.ends_with(')')
        && !finished.contains('=')
    {
        return false;
    }
    // Members of a type body, a literal or a `match` are separated by commas, if at all.
    enclosing_line.is_none_or(|line| {
        let line = line.trim_end();
        let declaration = without_modifiers(line);
        !(line.ends_with(['=', ':', '(', '[', ',', '{'])
            || first_word(declaration) == "struct"
            || first_word(declaration) == "enum"
            || first_word(declaration) == "union"
            || declaration.split_whitespace().any(|word| word == "match"))
    })
}

fn starts_block(statement: &str) -> bool {
    let statement = statement.trim_start_matches(|character: char| {
        character.is_whitespace() || matches!(character, '}' | ')')
    });
    BLOCK_KEYWORDS.contains(&first_word(without_modifiers(statement)))
}

fn without_modifiers(statement: &str) -> &str {
    let mut rest = statement.trim_start();
    loop {
        let word = first_word(rest);
        if !MODIFIERS.contains(&word) {
            return rest;
        }
        rest = rest.get(word.len()..).unwrap_or_default().trim_start();
        // The scope of `pub(crate)`.
        if let Some(after_scope) = rest
            .strip_prefix('(')
            .and_then(|scope| scope.split_once(')'))
        {
            rest = after_scope.1.trim_start();
        }
    }
}

fn first_word(text: &str) -> &str {
    let end = text
        .find(|character: char| !character.is_alphanumeric() && character != '_')
        .unwrap_or(text.len());
    text.get(..end).unwrap_or_default()
}

struct OpenBracket {
    bracket: char,
    closing: char,
    row: u32,
    column: usize,
}

/// The brackets that are still open at `end_column` of `end_row`, outermost first.
fn open_brackets(
    snapshot: &MultiBufferSnapshot,
    end_row: u32,
    end_column: usize,
) -> Vec<OpenBracket> {
    let pairs = bracket_pairs(snapshot, Point::new(end_row, 0));
    let mut open: Vec<OpenBracket> = Vec::new();
    for row in end_row.saturating_sub(BRACKET_LOOKBACK_ROWS)..=end_row {
        let line = line_text(snapshot, row);
        let line_start = snapshot.point_to_offset(Point::new(row, 0));
        let mut previous = None;
        let mut characters = line.char_indices().peekable();
        while let Some((column, character)) = characters.next() {
            if row == end_row && column >= end_column {
                break;
            }
            // A bracket between single quotes is a character literal, which not every
            // grammar marks as a string.
            let quoted =
                previous == Some('\'') && characters.peek().is_some_and(|(_, next)| *next == '\'');
            previous = Some(character);
            let opening = pairs.iter().find(|(start, _)| *start == character);
            let closing = pairs.iter().any(|(_, end)| *end == character);
            if quoted
                || (opening.is_none() && !closing)
                || is_within(
                    snapshot,
                    line_start.0 + column,
                    character,
                    &["string", "comment"],
                )
            {
                continue;
            }
            if let Some((bracket, closing)) = opening {
                open.push(OpenBracket {
                    bracket: *bracket,
                    closing: *closing,
                    row,
                    column,
                });
            } else if let Some(position) = open.iter().rposition(|open| open.closing == character) {
                open.truncate(position);
            }
        }
    }
    open
}

fn bracket_pairs(snapshot: &MultiBufferSnapshot, position: Point) -> Vec<(char, char)> {
    let pairs = snapshot
        .language_scope_at(position)
        .map(|scope| {
            scope
                .brackets()
                .filter(|(pair, _)| pair.close && pair.start != pair.end)
                .filter_map(|(pair, _)| {
                    Some((single_character(&pair.start)?, single_character(&pair.end)?))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // A language that configures no brackets still has the usual ones closed.
    if pairs.is_empty() {
        vec![('(', ')'), ('[', ']'), ('{', '}')]
    } else {
        pairs
    }
}

fn single_character(text: &str) -> Option<char> {
    let mut characters = text.chars();
    let character = characters.next()?;
    characters.next().is_none().then_some(character)
}

/// Whether the character at `offset` lies inside a syntax node of one of these kinds. Both of its
/// ends are checked, as a comment's range includes the positions right before and after it.
fn is_within(
    snapshot: &MultiBufferSnapshot,
    offset: usize,
    character: char,
    kinds: &[&str],
) -> bool {
    [offset, offset + character.len_utf8()]
        .into_iter()
        .all(|offset| {
            snapshot
                .language_scope_at(multi_buffer::MultiBufferOffset(offset))
                .is_some_and(|scope| {
                    scope
                        .override_name()
                        .is_some_and(|name| kinds.contains(&name))
                })
        })
}

fn line_text(snapshot: &MultiBufferSnapshot, row: u32) -> String {
    let end = Point::new(row, snapshot.line_len(MultiBufferRow(row)));
    snapshot.text_for_range(Point::new(row, 0)..end).collect()
}

#[derive(Clone, Copy)]
pub(crate) enum BlockEdge {
    Start,
    End,
}

/// Code Block Start and End: just inside the braces around the cursor. A cursor that is there
/// already goes to the block outside.
pub(crate) fn go_to_code_block_edge(
    editor: &mut Editor,
    edge: BlockEdge,
    is_selecting: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    editor.change_selections(Default::default(), window, cx, |selections| {
        selections.move_offsets_with(&mut |snapshot, selection| {
            let head = selection.head();
            let Some(pairs) = snapshot.enclosing_bracket_ranges(head..head) else {
                return;
            };
            let blocks =
                pairs.filter(|(open, _)| snapshot.chars_at(open.start).next() == Some('{'));
            let target = match edge {
                BlockEdge::Start => blocks
                    .map(|(open, _)| open.end)
                    .filter(|start| *start < head)
                    .max(),
                BlockEdge::End => blocks
                    .map(|(_, close)| close.start)
                    .filter(|end| *end > head)
                    .min(),
            };
            let Some(target) = target else {
                return;
            };
            if is_selecting {
                selection.set_head(target, SelectionGoal::None);
            } else {
                selection.collapse_to(target, SelectionGoal::None);
            }
        })
    });
}

/// The lines that move together: a statement, or one with the comments and attributes right above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unit {
    first_row: usize,
    last_row: usize,
}

struct StatementSwap {
    range: Range<Point>,
    text: String,
    /// How many rows the moved statement travels, negative upwards.
    rows_moved: i64,
}

/// Whether the named children of a node of this kind are statements, or items of a list.
fn holds_statements(kind: &str) -> bool {
    kind.ends_with("_list")
        || kind.ends_with("_file")
        || kind.contains("block")
        || kind.contains("body")
        || matches!(
            kind,
            "module"
                | "program"
                | "translation_unit"
                | "compilation_unit"
                | "compound_statement"
                | "arguments"
                | "parameters"
                | "formal_parameters"
                | "object"
                | "array"
                | "dictionary"
                | "list"
                | "document"
                | "stylesheet"
                | "table"
        )
}

fn is_attached_above(kind: &str) -> bool {
    kind.contains("comment") || kind.contains("attribute_item") || kind == "decorator"
}

/// Whether nothing else is written on the first and last line of the node.
fn owns_its_lines(node: Node<'_>, lines: &[&str]) -> bool {
    let start = node.start_position();
    let end = node.end_position();
    let Some(before) = lines
        .get(start.row)
        .and_then(|line| line.get(..start.column))
    else {
        return false;
    };
    // A node that ends with its line break has nothing after it on its own lines.
    let after = if end.column == 0 && end.row > start.row {
        ""
    } else {
        lines
            .get(end.row)
            .and_then(|line| line.get(end.column..))
            .unwrap_or_default()
            .trim_start_matches([',', ';'])
            .trim_start()
    };
    before.trim().is_empty()
        && (after.is_empty() || after.starts_with("//") || after.starts_with('#'))
}

fn last_row_of(node: Node<'_>) -> usize {
    let end = node.end_position();
    // A node that ends with its line break ends on the line before the one its end names.
    if end.column == 0 && end.row > node.start_position().row {
        end.row - 1
    } else {
        end.row
    }
}

/// The units among the children of `parent`, in order.
fn units_of(parent: Node<'_>, lines: &[&str]) -> Vec<Unit> {
    let mut cursor = parent.walk();
    let mut units = Vec::new();
    let mut attached: Option<Unit> = None;
    for child in parent.named_children(&mut cursor) {
        if !owns_its_lines(child, lines) {
            attached = None;
            continue;
        }
        let mut unit = Unit {
            first_row: child.start_position().row,
            last_row: last_row_of(child),
        };
        if let Some(above) = attached.take() {
            if above.last_row + 1 == unit.first_row {
                unit.first_row = above.first_row;
            } else {
                units.push(above);
            }
        }
        if is_attached_above(child.kind()) {
            attached = Some(unit);
        } else {
            units.push(unit);
        }
    }
    units.extend(attached);
    units
}

/// The statement to move for the line at `row`: the innermost node that has its lines to itself
/// and stands among other statements.
fn statement_at<'tree>(root: Node<'tree>, row: usize, lines: &[&str]) -> Option<Node<'tree>> {
    // A blank line is a line of its own, not a part of what surrounds it.
    let line = lines.get(row).filter(|line| !line.trim().is_empty())?;
    let column = line.len() - line.trim_start().len();
    let point = Point::new(row as u32, column as u32).to_ts_point();
    let mut node = root.named_descendant_for_point_range(point, point)?;
    loop {
        let parent = node.parent()?;
        if holds_statements(parent.kind()) && owns_its_lines(node, lines) {
            return Some(node);
        }
        node = parent;
    }
}

/// How to exchange the statement of the rows `first_row..=last_row` with its neighbor. `None`
/// when there is no neighbor on that side.
fn statement_swap(
    root: Node<'_>,
    text: &str,
    first_row: usize,
    last_row: usize,
    up: bool,
) -> Option<Option<StatementSwap>> {
    let lines = text.split('\n').collect::<Vec<_>>();
    let statement = statement_at(root, first_row, &lines)?;
    let parent = statement.parent()?;
    let units = units_of(parent, &lines);
    let first = units.iter().position(|unit| {
        unit.first_row <= statement.start_position().row
            && statement.start_position().row <= unit.last_row
    })?;
    // A selection over several statements of one block moves them together.
    let last = units
        .iter()
        .rposition(|unit| unit.first_row <= last_row.max(first_row))
        .map_or(first, |last| last.max(first));
    let moved = Unit {
        first_row: units.get(first)?.first_row,
        last_row: units.get(last)?.last_row,
    };
    let neighbor = if up {
        first.checked_sub(1).and_then(|index| units.get(index))
    } else {
        units.get(last + 1)
    };
    let Some(neighbor) = neighbor.copied() else {
        return Some(None);
    };
    let (upper, lower) = if up {
        (neighbor, moved)
    } else {
        (moved, neighbor)
    };
    if upper.last_row >= lower.first_row {
        return Some(None);
    }
    let rows = |unit: Unit| -> Option<Vec<String>> {
        Some(
            lines
                .get(unit.first_row..=unit.last_row)?
                .iter()
                .map(|line| line.to_string())
                .collect(),
        )
    };
    let mut upper_lines = rows(upper)?;
    let mut lower_lines = rows(lower)?;
    // In a list the last item may have no comma, which the item that moves there takes over.
    let ends_with_comma = |lines: &[String]| {
        lines
            .last()
            .is_some_and(|line| line.trim_end().ends_with(','))
    };
    if ends_with_comma(&upper_lines) && !ends_with_comma(&lower_lines) {
        if let Some(line) = upper_lines.last_mut() {
            line.truncate(line.trim_end().len().saturating_sub(1));
        }
        if let Some(line) = lower_lines.last_mut() {
            line.push(',');
        }
    }
    let between = lines
        .get(upper.last_row + 1..lower.first_row)?
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    let rows_moved = if up {
        upper.first_row as i64 - lower.first_row as i64
    } else {
        (lower.last_row - lower.first_row + 1 + between.len()) as i64
    };
    let end_column = lines.get(lower.last_row)?.len();
    let text = lower_lines
        .into_iter()
        .chain(between)
        .chain(upper_lines)
        .collect::<Vec<_>>()
        .join("\n");
    Some(Some(StatementSwap {
        range: Point::new(upper.first_row as u32, 0)
            ..Point::new(lower.last_row as u32, end_column as u32),
        text,
        rows_moved,
    }))
}

/// Moves the statement or method at the caret over its neighbor, so that the code stays whole.
/// A file without a syntax tree moves the line.
pub(crate) fn move_statement(
    editor: &mut Editor,
    up: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if !can_edit_lines(editor, cx) {
        return;
    }
    let display_snapshot = editor.display_snapshot(cx);
    let selection = editor.selections.newest::<Point>(&display_snapshot);
    let snapshot = editor
        .buffer()
        .read(cx)
        .as_singleton()
        .map(|buffer| buffer.read(cx).snapshot());
    let swap = snapshot.as_ref().and_then(|snapshot| {
        let layer = snapshot.syntax_layer_at(selection.start)?;
        let text = snapshot.text();
        // A selection that ends at the start of a line does not take that line along.
        let last_row = if selection.end.column == 0 && selection.end.row > selection.start.row {
            selection.end.row - 1
        } else {
            selection.end.row
        };
        statement_swap(
            layer.node(),
            &text,
            selection.start.row as usize,
            last_row as usize,
            up,
        )
    });
    let swap = match swap {
        Some(Some(swap)) => swap,
        // There is nothing on that side of the statement.
        Some(None) => return,
        None if up => return editor.move_line_up(&MoveLineUp, window, cx),
        None => return editor.move_line_down(&MoveLineDown, window, cx),
    };
    let moved_row = |row: u32| (i64::from(row) + swap.rows_moved).max(0) as u32;
    let start = Point::new(moved_row(selection.start.row), selection.start.column);
    let end = Point::new(moved_row(selection.end.row), selection.end.column);
    let reversed = selection.reversed;
    editor.transact(window, cx, |editor, window, cx| {
        editor.edit([(swap.range, swap.text)], cx);
        editor.change_selections(Default::default(), window, cx, |selections| {
            let (from, to) = if reversed { (end, start) } else { (start, end) };
            selections.select_ranges([from..to])
        });
    });
}
