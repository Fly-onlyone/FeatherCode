//! Feather: live templates at the cursor. A template expands with Tab, and `.if`, `.for`, `.let`
//! and their like are offered after an expression, where the syntax tree shows that there is one.

use language::{BufferSnapshot, CodeLabel};
use lsp::LanguageServerId;
use project::{CompletionSource, lsp_store::CompletionDocumentation};

use super::*;

/// Stands for the expression in front of the dot.
const EXPRESSION: &str = "$EXPRESSION";

#[derive(Debug, PartialEq)]
struct Postfix {
    name: &'static str,
    /// Whether the result is a statement, which an expression inside a line cannot become.
    statement: bool,
    body: &'static str,
}

const fn statement(name: &'static str, body: &'static str) -> Postfix {
    Postfix {
        name,
        statement: true,
        body,
    }
}

const fn expression(name: &'static str, body: &'static str) -> Postfix {
    Postfix {
        name,
        statement: false,
        body,
    }
}

const RUST: &[Postfix] = &[
    statement("if", "if $EXPRESSION {\n\t$0\n}"),
    statement("while", "while $EXPRESSION {\n\t$0\n}"),
    statement("for", "for ${1:item} in $EXPRESSION {\n\t$0\n}"),
    statement("let", "let ${1:name} = $EXPRESSION;$0"),
    statement("match", "match $EXPRESSION {\n\t${1:_} => $0,\n}"),
    statement("return", "return $EXPRESSION;$0"),
    statement("print", "println!(\"{:?}\", $EXPRESSION);$0"),
    expression("not", "!$EXPRESSION"),
    expression("dbg", "dbg!(&$EXPRESSION)"),
    expression("par", "($EXPRESSION)"),
    expression("some", "Some($EXPRESSION)"),
    expression("ok", "Ok($EXPRESSION)"),
    expression("err", "Err($EXPRESSION)"),
    expression("box", "Box::new($EXPRESSION)"),
];

const PYTHON: &[Postfix] = &[
    statement("if", "if $EXPRESSION:\n\t$0"),
    statement("ifn", "if $EXPRESSION is None:\n\t$0"),
    statement("ifnn", "if $EXPRESSION is not None:\n\t$0"),
    statement("while", "while $EXPRESSION:\n\t$0"),
    statement("for", "for ${1:item} in $EXPRESSION:\n\t$0"),
    statement("var", "${1:name} = $EXPRESSION$0"),
    statement("return", "return $EXPRESSION$0"),
    statement("print", "print($EXPRESSION)$0"),
    expression("not", "not $EXPRESSION"),
    expression("len", "len($EXPRESSION)"),
    expression("par", "($EXPRESSION)"),
];

const SCRIPT: &[Postfix] = &[
    statement("if", "if ($EXPRESSION) {\n\t$0\n}"),
    statement("null", "if ($EXPRESSION == null) {\n\t$0\n}"),
    statement("notnull", "if ($EXPRESSION != null) {\n\t$0\n}"),
    statement("while", "while ($EXPRESSION) {\n\t$0\n}"),
    statement(
        "for",
        "for (let ${1:index} = 0; $1 < $EXPRESSION.length; $1++) {\n\t$0\n}",
    ),
    statement("forof", "for (const ${1:item} of $EXPRESSION) {\n\t$0\n}"),
    statement("const", "const ${1:name} = $EXPRESSION;$0"),
    statement("let", "let ${1:name} = $EXPRESSION;$0"),
    statement("return", "return $EXPRESSION;$0"),
    statement("log", "console.log($EXPRESSION);$0"),
    expression("not", "!$EXPRESSION"),
    expression("await", "await $EXPRESSION"),
    expression("par", "($EXPRESSION)"),
];

const GO: &[Postfix] = &[
    statement("if", "if $EXPRESSION {\n\t$0\n}"),
    statement("nil", "if $EXPRESSION == nil {\n\t$0\n}"),
    statement("nn", "if $EXPRESSION != nil {\n\t$0\n}"),
    statement(
        "for",
        "for ${1:_}, ${2:value} := range $EXPRESSION {\n\t$0\n}",
    ),
    statement("var", "${1:name} := $EXPRESSION$0"),
    statement("return", "return $EXPRESSION$0"),
    statement("print", "fmt.Println($EXPRESSION)$0"),
    expression("not", "!$EXPRESSION"),
    expression("len", "len($EXPRESSION)"),
    expression("par", "($EXPRESSION)"),
];

/// The templates of a language, and the kinds of its syntax nodes that are expressions.
fn postfix_of(language: &str) -> Option<(&'static [Postfix], &'static [&'static str])> {
    const SCRIPT_KINDS: &[&str] = &[
        "identifier",
        "member_expression",
        "call_expression",
        "subscript_expression",
        "parenthesized_expression",
        "new_expression",
        "await_expression",
        "string",
        "template_string",
        "number",
        "array",
        "object",
        "this",
        "true",
        "false",
    ];
    Some(match language {
        "rust" => (
            RUST,
            &[
                "identifier",
                "self",
                "scoped_identifier",
                "field_expression",
                "call_expression",
                "macro_invocation",
                "index_expression",
                "try_expression",
                "await_expression",
                "parenthesized_expression",
                "reference_expression",
                "unary_expression",
                "struct_expression",
                "array_expression",
                "tuple_expression",
                "string_literal",
                "integer_literal",
                "float_literal",
                "boolean_literal",
            ],
        ),
        "python" => (
            PYTHON,
            &[
                "identifier",
                "attribute",
                "call",
                "subscript",
                "parenthesized_expression",
                "string",
                "integer",
                "float",
                "list",
                "dictionary",
                "set",
                "tuple",
                "true",
                "false",
                "none",
            ],
        ),
        "javascript" | "typescript" | "tsx" => (SCRIPT, SCRIPT_KINDS),
        "go" => (
            GO,
            &[
                "identifier",
                "selector_expression",
                "call_expression",
                "index_expression",
                "slice_expression",
                "parenthesized_expression",
                "type_assertion_expression",
                "composite_literal",
                "interpreted_string_literal",
                "int_literal",
                "float_literal",
                "true",
                "false",
            ],
        ),
        _ => return None,
    })
}

/// Where a list of values ends the reach of a statement, and where a postfix makes no sense.
const LISTS: &[&str] = &[
    "arguments",
    "argument_list",
    "parameters",
    "array",
    "array_expression",
    "list",
    "tuple",
    "tuple_expression",
    "dictionary",
    "object",
    "field_initializer_list",
];
const BLOCKS: &[&str] = &[
    "block",
    "statement_block",
    "statement_list",
    "source_file",
    "module",
    "program",
];
const IMPORTS: &[&str] = &[
    "use_declaration",
    "import_statement",
    "import_from_statement",
    "import_declaration",
];

/// The expression in front of the dot that a postfix template would take.
#[derive(Debug, PartialEq)]
struct Target {
    /// Where the expression starts.
    start: usize,
    /// Where the name after the dot starts.
    name_start: usize,
    /// The expression, with the indentation of its first line taken from the others.
    expression: String,
    /// Whether the expression is all there is on its line before the dot.
    is_statement: bool,
}

fn line_before(snapshot: &BufferSnapshot, offset: usize) -> (usize, String) {
    let point = snapshot.offset_to_point(offset);
    let line_start = snapshot.point_to_offset(Point::new(point.row, 0));
    let text = snapshot.text_for_range(line_start..offset).collect();
    (line_start, text)
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Whether the cursor stands at the end of a word, in code.
fn can_expand_at(snapshot: &BufferSnapshot, cursor: usize) -> bool {
    let next_is_word = snapshot
        .chars_for_range(cursor..snapshot.len())
        .next()
        .is_some_and(is_word);
    let in_text = snapshot
        .language_scope_at(cursor)
        .and_then(|scope| scope.override_name().map(ToOwned::to_owned))
        .is_some_and(|name| name.starts_with("comment") || name.starts_with("string"));
    !next_is_word && !in_text
}

fn postfix_target(snapshot: &BufferSnapshot, cursor: usize, kinds: &[&str]) -> Option<Target> {
    let (line_start, before) = line_before(snapshot, cursor);
    let name_length = before
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_alphabetic())
        .count();
    let head = before
        .get(..before.len() - name_length)?
        .strip_suffix('.')?;
    // `..` is a range.
    if head.trim().is_empty() || head.ends_with('.') {
        return None;
    }
    let dot = line_start + head.len();
    if !can_expand_at(snapshot, cursor) {
        return None;
    }

    let layer = snapshot.syntax_layer_at(dot)?;
    let mut node = layer.node().descendant_for_byte_range(dot - 1, dot)?;
    let mut found = None;
    while node.end_byte() == dot {
        if kinds.contains(&node.kind()) {
            found = Some(node);
        }
        let Some(parent) = node.parent() else {
            break;
        };
        node = parent;
    }
    let found = found?;

    let mut in_list = false;
    let mut ancestor = found.parent();
    while let Some(node) = ancestor {
        if IMPORTS.contains(&node.kind()) {
            return None;
        }
        if BLOCKS.contains(&node.kind()) {
            break;
        }
        in_list |= LISTS.contains(&node.kind());
        ancestor = node.parent();
    }

    let start = found.start_byte();
    let (_, indent) = line_before(snapshot, start);
    let starts_line = indent.trim().is_empty();
    let base_indent: String = indent
        .chars()
        .take_while(|character| character.is_whitespace())
        .collect();
    let text: String = snapshot.text_for_range(start..dot).collect();
    let expression = text
        .split('\n')
        .enumerate()
        .map(|(number, line)| match number {
            0 => line,
            _ => line.strip_prefix(&base_indent).unwrap_or(line),
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(Target {
        start,
        name_start: cursor - name_length,
        expression,
        is_statement: starts_line && !in_list,
    })
}

/// The snippet that a template makes of an expression.
fn expanded(template: &Postfix, expression: &str, hard_tabs: bool, tab_size: u32) -> String {
    let escaped = expression
        .replace('\\', "\\\\")
        .replace('$', "\\$")
        .replace('}', "\\}");
    // Indented first, so that tabs of the expression itself stay as they are.
    snippet::feather_indented(template.body, hard_tabs, tab_size).replace(EXPRESSION, &escaped)
}

struct PostfixMatch {
    target: Target,
    templates: Vec<(&'static Postfix, String)>,
}

fn postfix_at(snapshot: &BufferSnapshot, cursor: usize, cx: &App) -> Option<PostfixMatch> {
    let language = snapshot.language_at(cursor)?;
    let (templates, kinds) = postfix_of(&language.snippet_scope_id())?;
    let target = postfix_target(snapshot, cursor, kinds)?;
    let settings = snapshot.settings_at(cursor, cx);
    let templates = templates
        .iter()
        .filter(|template| target.is_statement || !template.statement)
        .map(|template| {
            let text = expanded(
                template,
                &target.expression,
                settings.hard_tabs,
                settings.tab_size.get(),
            );
            (template, text)
        })
        .collect();
    Some(PostfixMatch { target, templates })
}

/// The postfix templates for the completion menu.
pub(crate) fn postfix_completions(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    position: text::Anchor,
    cx: &App,
) -> Vec<Completion> {
    if !project
        .read(cx)
        .snippets()
        .read(cx)
        .postfix_completion_enabled(cx)
    {
        return Vec::new();
    }
    let snapshot = buffer.read(cx).snapshot();
    let cursor = text::ToOffset::to_offset(&position, &snapshot);
    let Some(found) = postfix_at(&snapshot, cursor, cx) else {
        return Vec::new();
    };
    let start = snapshot.anchor_before(found.target.start);
    let name_start = snapshot.anchor_before(found.target.name_start);
    found
        .templates
        .into_iter()
        .map(|(template, text)| {
            let name = template.name.to_string();
            Completion {
                replace_range: start..position,
                new_text: text,
                source: CompletionSource::Lsp {
                    insert_range: None,
                    server_id: LanguageServerId(usize::MAX),
                    resolved: true,
                    lsp_completion: Box::new(lsp::CompletionItem {
                        label: name.clone(),
                        kind: Some(lsp::CompletionItemKind::SNIPPET),
                        insert_text_format: Some(lsp::InsertTextFormat::SNIPPET),
                        sort_text: Some(char::MAX.to_string()),
                        ..lsp::CompletionItem::default()
                    }),
                    lsp_defaults: None,
                },
                label: CodeLabel {
                    filter_range: 0..name.len(),
                    text: name,
                    runs: Vec::new(),
                },
                documentation: Some(CompletionDocumentation::SingleLine("postfix".into())),
                icon_path: None,
                icon_color: None,
                insert_text_mode: None,
                confirm: None,
                match_start: Some(name_start),
                snippet_deduplication_key: None,
                group: None,
            }
        })
        .collect()
}

/// Expands the template whose abbreviation ends at the only cursor. Returns whether it did.
pub(crate) fn expand_on_tab(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    if !editor.mode.is_full() {
        return false;
    }
    let Some(project) = editor.project().cloned() else {
        return false;
    };
    let display_snapshot = editor.display_snapshot(cx);
    let selections = editor
        .selections
        .all::<MultiBufferOffset>(&display_snapshot);
    let [selection] = selections.as_slice() else {
        return false;
    };
    if selection.start != selection.end {
        return false;
    }
    let head = selection.head();
    let multi_buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let anchor = multi_buffer_snapshot.anchor_before(head);
    let Some((text_anchor, snapshot)) = multi_buffer_snapshot.anchor_to_buffer_anchor(anchor)
    else {
        return false;
    };
    let cursor = text::ToOffset::to_offset(&text_anchor, snapshot);
    let Some(language) = snapshot.language_at(cursor) else {
        return false;
    };
    if !can_expand_at(snapshot, cursor) {
        return false;
    }

    let (_, before) = line_before(snapshot, cursor);
    let postfix = project
        .read(cx)
        .snippets()
        .read(cx)
        .postfix_completion_enabled(cx)
        .then(|| postfix_at(snapshot, cursor, cx))
        .flatten()
        .and_then(|found| {
            let name = snapshot
                .text_for_range(found.target.name_start..cursor)
                .collect::<String>();
            let length = cursor - found.target.start;
            found
                .templates
                .into_iter()
                .find(|(template, _)| template.name == name)
                .map(|(_, text)| (length, text))
        });
    let found = postfix.or_else(|| {
        let settings = snapshot.settings_at(cursor, cx);
        let snippets = project
            .read(cx)
            .snippets()
            .read(cx)
            .snippets_for(Some(language.snippet_scope_id()), cx);
        snippets
            .iter()
            .flat_map(|snippet| snippet.prefix.iter().map(move |prefix| (prefix, snippet)))
            .filter(|(prefix, _)| {
                // A whole word, and not the name of a member.
                !prefix.is_empty()
                    && before.strip_suffix(prefix.as_str()).is_some_and(|head| {
                        !head.ends_with(|character: char| is_word(character) || character == '.')
                    })
            })
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(prefix, snippet)| {
                (
                    prefix.len(),
                    snippet.indented_body(settings.hard_tabs, settings.tab_size.get()),
                )
            })
    });
    let Some((length, text)) = found else {
        return false;
    };
    let Some(snippet) = Snippet::parse(&text).log_err() else {
        return false;
    };
    let range = MultiBufferOffset(head.0.saturating_sub(length))..head;
    editor.transact(window, cx, |editor, window, cx| {
        editor
            .insert_snippet(&[range], snippet, window, cx)
            .log_err();
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use language::rust_lang;

    /// The target of the cursor that stands at `|`.
    fn target(marked: &str, cx: &mut TestAppContext) -> Option<Target> {
        let cursor = marked.find('|').expect("a cursor");
        let text = marked.replace('|', "");
        let buffer = cx.new(|cx| Buffer::local(text, cx).with_language(rust_lang(), cx));
        cx.run_until_parked();
        let (_, kinds) = postfix_of("rust").expect("Rust has postfix templates");
        buffer.read_with(cx, |buffer, _| {
            postfix_target(&buffer.snapshot(), cursor, kinds)
        })
    }

    #[gpui::test]
    fn the_expression_before_the_dot_is_taken_whole(cx: &mut TestAppContext) {
        let found = target("fn a() {\n    self.items.len().if|\n}\n", cx).expect("a target");
        assert_eq!(found.expression, "self.items.len()");
        assert!(found.is_statement);

        let found = target("fn a() {\n    let x = done.not|;\n}\n", cx).expect("a target");
        assert_eq!(found.expression, "done");
        assert!(!found.is_statement);

        let found = target("fn a() {\n    check(done.no|);\n}\n", cx).expect("a target");
        assert!(!found.is_statement);
    }

    #[gpui::test]
    fn nothing_is_offered_where_no_expression_stands(cx: &mut TestAppContext) {
        assert_eq!(target("fn a() {\n    // done.if|\n}\n", cx), None);
        assert_eq!(target("fn a() {\n    let x = \"done.if|\";\n}\n", cx), None);
        assert_eq!(target("fn a() {\n    for i in 0..n| {}\n}\n", cx), None);
        assert_eq!(target("fn a() {\n    .if|\n}\n", cx), None);
    }

    #[test]
    fn the_expression_cannot_break_the_snippet() {
        let text = expanded(&RUST[0], "map.get(\"$}\")", false, 2);
        let snippet = Snippet::parse(&text).expect("a snippet");
        assert_eq!(snippet.text, "if map.get(\"$}\") {\n  \n}");
    }

    #[test]
    fn every_postfix_body_is_a_snippet() {
        for language in ["rust", "python", "javascript", "go"] {
            let (templates, _) = postfix_of(language).expect("templates");
            for template in templates {
                Snippet::parse(&expanded(template, "value", false, 4)).expect("a snippet");
            }
        }
    }
}
