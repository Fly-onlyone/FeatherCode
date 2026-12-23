//! Surround With and Insert Live Template.

use editor::{Editor, MultiBufferOffset, actions::InsertSnippet};
use gpui::{App, Context, WeakEntity, Window};
use language::Point;
use multi_buffer::MultiBufferRow;
use snippet::Snippet;
use util::ResultExt as _;

use crate::{
    popup::{Choice, ChoicePopup},
    statements::can_edit_lines,
};

const SELECTION_LINE: &str = "$SELECTION";

#[derive(Clone, Copy)]
enum Surrounding {
    /// A snippet that takes the selected lines in place of `$SELECTION`. Its leading tabs stand
    /// for one level of indentation.
    Block(&'static str),
    /// Text put right before and after the selection.
    Pair(&'static str, &'static str),
}

const PAIRS: &[(&str, Surrounding)] = &[
    ("( )", Surrounding::Pair("(", ")")),
    ("[ ]", Surrounding::Pair("[", "]")),
    ("{ }", Surrounding::Pair("{", "}")),
    ("< >", Surrounding::Pair("<", ">")),
    ("\" \"", Surrounding::Pair("\"", "\"")),
    ("' '", Surrounding::Pair("'", "'")),
    ("` `", Surrounding::Pair("`", "`")),
];

const RUST: &[(&str, Surrounding)] = &[
    (
        "if",
        Surrounding::Block("if ${1:condition} {\n\t$SELECTION\n}$0"),
    ),
    (
        "if / else",
        Surrounding::Block("if ${1:condition} {\n\t$SELECTION\n} else {\n\t$0\n}"),
    ),
    (
        "while",
        Surrounding::Block("while ${1:condition} {\n\t$SELECTION\n}$0"),
    ),
    (
        "for",
        Surrounding::Block("for ${1:item} in ${2:items} {\n\t$SELECTION\n}$0"),
    ),
];

const PYTHON: &[(&str, Surrounding)] = &[
    (
        "if",
        Surrounding::Block("if ${1:condition}:\n\t$SELECTION$0"),
    ),
    (
        "if / else",
        Surrounding::Block("if ${1:condition}:\n\t$SELECTION\nelse:\n\t${0:pass}"),
    ),
    (
        "while",
        Surrounding::Block("while ${1:condition}:\n\t$SELECTION$0"),
    ),
    (
        "for",
        Surrounding::Block("for ${1:item} in ${2:items}:\n\t$SELECTION$0"),
    ),
    (
        "try / except",
        Surrounding::Block(
            "try:\n\t$SELECTION\nexcept ${1:Exception} as ${2:error}:\n\t${0:raise}",
        ),
    ),
];

const GO: &[(&str, Surrounding)] = &[
    (
        "if",
        Surrounding::Block("if ${1:condition} {\n\t$SELECTION\n}$0"),
    ),
    (
        "if / else",
        Surrounding::Block("if ${1:condition} {\n\t$SELECTION\n} else {\n\t$0\n}"),
    ),
    (
        "while",
        Surrounding::Block("for ${1:condition} {\n\t$SELECTION\n}$0"),
    ),
    (
        "for",
        Surrounding::Block("for _, ${1:item} := range ${2:items} {\n\t$SELECTION\n}$0"),
    ),
];

const BRACED_IF: (&str, Surrounding) = (
    "if",
    Surrounding::Block("if (${1:condition}) {\n\t$SELECTION\n}$0"),
);
const BRACED_IF_ELSE: (&str, Surrounding) = (
    "if / else",
    Surrounding::Block("if (${1:condition}) {\n\t$SELECTION\n} else {\n\t$0\n}"),
);
const BRACED_WHILE: (&str, Surrounding) = (
    "while",
    Surrounding::Block("while (${1:condition}) {\n\t$SELECTION\n}$0"),
);

const SCRIPT: &[(&str, Surrounding)] = &[
    BRACED_IF,
    BRACED_IF_ELSE,
    BRACED_WHILE,
    (
        "for",
        Surrounding::Block("for (const ${1:item} of ${2:items}) {\n\t$SELECTION\n}$0"),
    ),
    (
        "try / catch",
        Surrounding::Block("try {\n\t$SELECTION\n} catch (${1:error}) {\n\t$0\n}"),
    ),
];

const JAVA: &[(&str, Surrounding)] = &[
    BRACED_IF,
    BRACED_IF_ELSE,
    BRACED_WHILE,
    (
        "for",
        Surrounding::Block("for (${1:var item} : ${2:items}) {\n\t$SELECTION\n}$0"),
    ),
    (
        "try / catch",
        Surrounding::Block("try {\n\t$SELECTION\n} catch (${1:Exception exception}) {\n\t$0\n}"),
    ),
];

const C_SHARP: &[(&str, Surrounding)] = &[
    BRACED_IF,
    BRACED_IF_ELSE,
    BRACED_WHILE,
    (
        "for",
        Surrounding::Block("foreach (var ${1:item} in ${2:items}) {\n\t$SELECTION\n}$0"),
    ),
    (
        "try / catch",
        Surrounding::Block("try {\n\t$SELECTION\n} catch (${1:Exception exception}) {\n\t$0\n}"),
    ),
];

const C: &[(&str, Surrounding)] = &[
    BRACED_IF,
    BRACED_IF_ELSE,
    BRACED_WHILE,
    (
        "for",
        Surrounding::Block(
            "for (${1:int index = 0}; ${2:index < count}; ${3:index++}) {\n\t$SELECTION\n}$0",
        ),
    ),
];

const CPP: &[(&str, Surrounding)] = &[
    BRACED_IF,
    BRACED_IF_ELSE,
    BRACED_WHILE,
    (
        "for",
        Surrounding::Block("for (${1:auto& item} : ${2:items}) {\n\t$SELECTION\n}$0"),
    ),
    (
        "try / catch",
        Surrounding::Block(
            "try {\n\t$SELECTION\n} catch (${1:const std::exception& exception}) {\n\t$0\n}",
        ),
    ),
];

fn surroundings(language: Option<&str>) -> Vec<(&'static str, Surrounding)> {
    let blocks = match language {
        Some("Rust") => RUST,
        Some("Python") => PYTHON,
        Some("Go") => GO,
        Some("JavaScript" | "TypeScript" | "TSX") => SCRIPT,
        Some("Java") => JAVA,
        Some("C#" | "CSharp") => C_SHARP,
        Some("C") => C,
        Some("C++") => CPP,
        _ => &[],
    };
    blocks.iter().chain(PAIRS).copied().collect()
}

pub(crate) fn surround_with(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if !can_edit_lines(editor, cx) {
        return;
    }
    let Some(workspace) = editor.workspace() else {
        return;
    };
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let display_snapshot = editor.display_snapshot(cx);
    let position = editor.selections.newest::<Point>(&display_snapshot).start;
    let language = snapshot
        .language_at(position)
        .map(|language| language.name());
    let surroundings = surroundings(language.as_ref().map(|language| language.as_ref()));
    let choices = surroundings
        .iter()
        .map(|(label, _)| Choice {
            label: (*label).into(),
            detail: Default::default(),
        })
        .collect();
    let editor = cx.entity().downgrade();
    // Deferred because the workspace may not be updated while one of its items is.
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| {
            ChoicePopup::toggle(
                workspace,
                "Surround with",
                choices,
                move |index, window, cx| {
                    let Some((_, surrounding)) = surroundings.get(index) else {
                        return;
                    };
                    surround(&editor, *surrounding, window, cx);
                },
                window,
                cx,
            );
        });
    });
}

fn surround(
    editor: &WeakEntity<Editor>,
    surrounding: Surrounding,
    window: &mut Window,
    cx: &mut App,
) {
    editor
        .update(cx, |editor, cx| match surrounding {
            Surrounding::Block(template) => surround_lines(editor, template, window, cx),
            Surrounding::Pair(open, close) => {
                surround_selections(editor, open, close, window, cx);
                Ok(())
            }
        })
        .and_then(|result| result)
        .log_err();
}

fn surround_lines(
    editor: &mut Editor,
    template: &str,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> anyhow::Result<()> {
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let display_snapshot = editor.display_snapshot(cx);
    let selection = editor.selections.newest::<Point>(&display_snapshot);
    let start = Point::new(selection.start.row, 0);
    // A selection that ends before the first character of a line does not include that line.
    let end_row = if selection.end.column == 0 && selection.end.row > start.row {
        selection.end.row - 1
    } else {
        selection.end.row
    };
    let end = Point::new(end_row, snapshot.line_len(MultiBufferRow(end_row)));
    let selected = snapshot.text_for_range(start..end).collect::<String>();
    let settings = snapshot.language_settings_at(start, cx);
    let indent_unit = if settings.hard_tabs {
        "\t".to_string()
    } else {
        " ".repeat(settings.tab_size.get() as usize)
    };
    let snippet = Snippet::parse(&block_snippet(template, &selected, &indent_unit))?;
    let range = snapshot.point_to_offset(start)..snapshot.point_to_offset(end);

    let mut result = Ok(());
    editor.transact(window, cx, |editor, window, cx| {
        result = editor.insert_snippet(&[range], snippet, window, cx);
    });
    result
}

fn block_snippet(template: &str, selected: &str, indent_unit: &str) -> String {
    let first_line = selected
        .split('\n')
        .find(|line| !line.trim().is_empty())
        .unwrap_or(selected);
    let base_indent = first_line
        .get(..first_line.len() - first_line.trim_start().len())
        .unwrap_or_default();

    let mut lines = Vec::new();
    for template_line in template.split('\n') {
        let content = template_line.trim_start_matches('\t');
        let depth = template_line.len() - content.len();
        let indent = format!("{base_indent}{}", indent_unit.repeat(depth));
        match content.strip_prefix(SELECTION_LINE) {
            Some(rest_of_template_line) => {
                for line in selected.split('\n') {
                    if line.trim().is_empty() {
                        lines.push(indent.clone());
                    } else {
                        let line = line
                            .strip_prefix(base_indent)
                            .unwrap_or_else(|| line.trim_start());
                        lines.push(format!("{indent}{}", escape_snippet(line)));
                    }
                }
                if let Some(last_line) = lines.last_mut() {
                    last_line.push_str(rest_of_template_line);
                }
            }
            None => lines.push(format!("{indent}{content}")),
        }
    }
    lines.join("\n")
}

fn escape_snippet(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('$', "\\$")
        .replace('}', "\\}")
}

fn surround_selections(
    editor: &mut Editor,
    open: &str,
    close: &str,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let display_snapshot = editor.display_snapshot(cx);
    let selections = editor
        .selections
        .all::<MultiBufferOffset>(&display_snapshot);
    let mut edits = Vec::new();
    let mut new_selections = Vec::new();
    let mut inserted = 0;
    for selection in selections {
        let start = selection.start;
        let end = selection.end;
        if start == end {
            edits.push((start..start, format!("{open}{close}")));
        } else {
            edits.push((start..start, open.to_string()));
            edits.push((end..end, close.to_string()));
        }
        new_selections.push(
            MultiBufferOffset(start.0 + inserted + open.len())
                ..MultiBufferOffset(end.0 + inserted + open.len()),
        );
        inserted += open.len() + close.len();
    }
    editor.transact(window, cx, |editor, window, cx| {
        editor.edit(edits, cx);
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges(new_selections)
        });
    });
}

pub(crate) fn insert_live_template(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if editor.read_only(cx) {
        return;
    }
    let (Some(workspace), Some(project)) = (editor.workspace(), editor.project().cloned()) else {
        return;
    };
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let display_snapshot = editor.display_snapshot(cx);
    let position = editor.selections.newest::<Point>(&display_snapshot).head();
    let scope = snapshot
        .language_at(position)
        .map(|language| language.snippet_scope_id());
    let settings = snapshot.language_settings_at(position, cx);
    let (hard_tabs, tab_size) = (settings.hard_tabs, settings.tab_size.get());
    let mut snippets = project.read(cx).snippets().read(cx).snippets_for(scope, cx);
    snippets.sort_by(|first, second| first.prefix.cmp(&second.prefix));
    let choices = snippets
        .iter()
        .map(|snippet| Choice {
            label: snippet.prefix.join(", ").into(),
            detail: snippet
                .description
                .clone()
                .unwrap_or_else(|| snippet.name.clone())
                .into(),
        })
        .collect();
    let editor = cx.entity().downgrade();
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| {
            ChoicePopup::toggle(
                workspace,
                "Insert live template",
                choices,
                move |index, window, cx| {
                    let Some(snippet) = snippets.get(index) else {
                        return;
                    };
                    let action = InsertSnippet {
                        language: None,
                        name: None,
                        snippet: Some(snippet.indented_body(hard_tabs, tab_size)),
                    };
                    editor
                        .update(cx, |editor, cx| {
                            editor.insert_snippet_at_selections(&action, window, cx)
                        })
                        .log_err();
                },
                window,
                cx,
            );
        });
    });
}
