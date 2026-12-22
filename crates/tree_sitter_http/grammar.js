/// <reference types="tree-sitter-cli/dsl" />
// @ts-check

// The format of the `.http` files of JetBrains IDEs. Based on the names and the structure of
// https://github.com/rest-nvim/tree-sitter-http (MIT, see LICENSE-MIT).
//
// The grammar only colours a file. `feather_http::parse` reads it for sending.

const PREC = {
  MARK: 1,
  LINE: 2,
  SEPARATOR: 10,
};

/** @param {RuleOrLiteral} rule */
const mark = (rule) => token(prec(PREC.MARK, rule));
/** @param {RuleOrLiteral} rule */
const line = (rule) => token(prec(PREC.LINE, rule));

/**
 * A request line with what follows it, up to the body.
 * @param {GrammarSymbols<string>} $
 * @param {RuleOrLiteral} first
 */
const head = ($, first) =>
  seq(
    optional($._space),
    first,
    optional(field("version", $.http_version)),
    $._line_end,
    optional($._url_lines),
    optional($._header_lines),
  );

/**
 * @param {GrammarSymbols<string>} $
 * @param {RuleOrLiteral} body
 */
const tail = ($, body) =>
  seq(
    optional(
      choice(
        seq($._blank, repeat(choice($._blank, $.comment)), optional(body)),
        field("body", alias($._file_body, $.raw_body)),
      ),
    ),
    optional($._epilogue),
  );

module.exports = grammar({
  name: "http",

  extras: () => [],
  externals: ($) => [$._line_end],
  inline: ($) => [$._item],

  rules: {
    document: ($) =>
      seq(optional(alias($._first_section, $.section)), repeat($.section)),

    // A file can start without a separator.
    _first_section: ($) =>
      choice(
        seq(repeat1($._item), optional(field("request", $.request))),
        field("request", $.request),
      ),

    section: ($) =>
      seq(
        field("separator", $.request_separator),
        repeat($._item),
        optional(field("request", $.request)),
      ),

    request_separator: ($) =>
      seq(
        token(prec(PREC.SEPARATOR, /###+/)),
        optional($._space),
        optional(field("name", alias($._line_text, $.request_name))),
        $._line_end,
      ),

    _item: ($) =>
      choice(
        $._blank,
        field("name_tag", alias($.name_comment, $.comment)),
        $.comment,
        $.variable_declaration,
        $.import_directive,
        $.run_directive,
        $.common_script,
        $.pre_request_script,
      ),

    // Comments and tags

    comment: ($) =>
      seq(
        $._comment_mark,
        optional($._space),
        optional(
          choice(
            seq(
              field("tag", $.tag),
              optional($._space),
              optional("="),
              optional($._space),
              optional(field("value", alias($._line_text, $.tag_value))),
            ),
            $._line_text,
          ),
        ),
        $._line_end,
      ),

    name_comment: ($) =>
      seq(
        $._comment_mark,
        optional($._space),
        field("tag", alias(mark("@name"), $.tag)),
        optional($._space),
        optional("="),
        optional($._space),
        field("name", alias($._line_text, $.request_name)),
        $._line_end,
      ),

    _comment_mark: () => mark(/[ \t]*(#|\/\/)/),
    tag: () => mark(/@[A-Za-z][A-Za-z0-9_-]*/),
    _line_text: () => /[^\s=]([^\r\n]*[^\s])?/,

    // What stands above a request

    variable_declaration: ($) =>
      seq(
        mark(/[ \t]*@/),
        field("name", alias(/[^\s={@][^\s={]*/, $.identifier)),
        optional($._space),
        "=",
        optional($._space),
        optional(field("value", $.value)),
        $._line_end,
      ),

    import_directive: ($) =>
      seq(
        alias(mark(/[ \t]*import[ \t]+/), "import"),
        field("path", $.path),
        $._line_end,
      ),

    run_directive: ($) =>
      seq(
        alias(mark(/[ \t]*run[ \t]+/), "run"),
        choice(
          seq(
            mark("#"),
            optional($._space),
            field("name", alias($._run_target, $.request_name)),
          ),
          field("path", alias($._run_target, $.path)),
        ),
        optional($.overrides),
        $._line_end,
      ),

    _run_target: ($) =>
      seq($._run_piece, repeat(seq(optional($._space), $._run_piece))),
    _run_piece: ($) => choice(/[^\s{(#][^\s{(]*/, "{", "(", $._variable),

    overrides: ($) =>
      seq(
        alias(mark(/[ \t]*\([ \t]*@/), "("),
        $.override,
        repeat(seq(alias(mark(/,[ \t]*@/), ","), $.override)),
        ")",
      ),
    override: ($) =>
      seq(
        field("name", alias(/[^\s={@,()][^\s={,()]*/, $.identifier)),
        optional($._space),
        "=",
        optional(field("value", alias($._override_value, $.value))),
      ),
    _override_value: ($) =>
      repeat1(choice(/[^{,)\r\n \t]+/, "{", ",", $._space, $._variable)),

    common_script: ($) =>
      seq(
        alias(mark(/[ \t]*=\{%/), "={%"),
        optional($.script_content),
        "%}",
        $._line_end,
      ),

    pre_request_script: ($) =>
      seq(
        alias(mark(/[ \t]*<[ \t]*/), "<"),
        choice($.script, field("path", $.path)),
        $._line_end,
      ),

    script: ($) => seq(line("{%"), optional($.script_content), "%}"),
    script_content: () => repeat1(choice(/[^%]+/, "%")),

    // The request

    request: ($) =>
      choice(
        seq(
          head(
            $,
            choice(
              seq(
                field("method", $.method),
                $._space,
                field("url", $.target_url),
              ),
              field("url", $.target_url),
            ),
          ),
          tail(
            $,
            field("body", choice($.json_body, $.xml_body, $.raw_body)),
          ),
        ),
        seq(
          head(
            $,
            seq(
              field(
                "method",
                alias(choice("WEBSOCKET", "GRPC", "RSOCKET"), $.method),
              ),
              $._space,
              field("url", $.target_url),
            ),
          ),
          tail($, field("body", alias($._messages, $.messages))),
        ),
        seq(
          head(
            $,
            seq(
              field("method", alias("GRAPHQL", $.method)),
              $._space,
              field("url", $.target_url),
            ),
          ),
          tail(
            $,
            seq(
              field("body", $.graphql_body),
              optional(field("variables", $.json_body)),
            ),
          ),
        ),
      ),

    _url_lines: ($) =>
      repeat1(
        seq(
          $._space,
          field("url_continuation", $.target_url),
          optional(field("version", $.http_version)),
          $._line_end,
        ),
      ),

    _header_lines: ($) =>
      seq(
        choice(field("header", $.header), $.comment),
        repeat(
          choice(
            field("header", $.header),
            $.comment,
            // The value above goes on, also behind a comment.
            seq(
              $._space,
              field("header_continuation", $.value),
              $._line_end,
            ),
          ),
        ),
      ),

    method: () => /[A-Z][A-Z0-9_-]*/,

    http_version: () =>
      mark(/[ \t]+HTTP\/[0-9.]+([ \t]+\(Prior Knowledge\))?/),

    target_url: ($) => $._text,

    header: ($) =>
      seq(
        field("name", $.header_name),
        optional($._space),
        ":",
        optional($._space),
        optional(field("value", $.value)),
        $._line_end,
      ),

    header_name: ($) => repeat1(choice(/[^\s:{}#<>]+/, $._variable)),

    // Bodies. Their lines end at a separator or at a mark such as "> ".

    json_body: ($) =>
      prec.right(
        seq(
          mark(/[ \t]*[\[{]/),
          repeat($._body_piece),
          $._line_end,
          repeat($._body_line),
        ),
      ),

    xml_body: ($) =>
      prec.right(
        seq(
          mark(/[ \t]*<[A-Za-z!?\/]/),
          repeat($._body_piece),
          $._line_end,
          repeat($._body_line),
        ),
      ),

    raw_body: ($) =>
      prec.right(
        seq(choice($._text_line, $.file_reference), repeat($._body_line)),
      ),

    _file_body: ($) =>
      prec.right(seq($.file_reference, repeat($._body_line))),

    // The query ends where the variables start: at a brace after an empty line.
    graphql_body: ($) => prec.right(seq($._text_line, optional($._query_rest))),
    _query_rest: ($) =>
      prec.right(
        choice(
          seq(
            choice($._text_line, $.comment, $.file_reference),
            optional($._query_rest),
          ),
          seq($._blank, optional($._query_after_blank)),
        ),
      ),
    _query_after_blank: ($) =>
      prec.right(
        choice(
          seq(
            choice(
              alias($._plain_line, $.text_line),
              $.comment,
              $.file_reference,
            ),
            optional($._query_rest),
          ),
          seq($._blank, optional($._query_after_blank)),
        ),
      ),
    _plain_line: ($) => seq(/[^\r\n{]+/, repeat($._body_piece), $._line_end),

    _messages: ($) =>
      prec.right(
        seq($._message, repeat(choice($._message, $.comment, $._blank))),
      ),
    _message: ($) =>
      choice($.json_body, $.xml_body, $.raw_body, $.message_separator),
    message_separator: ($) => seq(line(/===([ \t][^\r\n]*)?/), $._line_end),

    file_reference: ($) =>
      seq(
        choice(
          alias(line(/<[ \t]+/), "<"),
          seq(
            alias(line("<@"), "<@"),
            optional(field("encoding", alias(/[^\s]+/, $.encoding))),
            $._space,
          ),
        ),
        field("path", $.path),
        $._line_end,
      ),

    _body_line: ($) =>
      choice($._text_line, $._blank, $.comment, $.file_reference),
    _text_line: ($) => seq(repeat1($._body_piece), $._line_end),
    _body_piece: ($) => choice(/[^\r\n{]+/, "{", $._variable),

    // What stands below a request

    _epilogue: ($) =>
      prec.right(
        seq(
          choice($.response_handler, $.output_file, $.response_reference),
          repeat(
            choice(
              $.response_handler,
              $.output_file,
              $.response_reference,
              $.comment,
              $._blank,
              alias($._text_line, $.ignored_text),
            ),
          ),
        ),
      ),

    response_handler: ($) =>
      seq(
        choice(
          seq(
            alias(line(/>[ \t]+/), ">"),
            choice($.script, field("path", $.path)),
          ),
          seq(alias(line(">{%"), ">{%"), optional($.script_content), "%}"),
        ),
        $._line_end,
      ),

    output_file: ($) =>
      seq(
        alias(line(/>>([ \t]+|![ \t]*)/), ">>"),
        field("path", $.path),
        $._line_end,
      ),

    response_reference: ($) =>
      seq(alias(line(/<>[ \t]+/), "<>"), field("path", $.path), $._line_end),

    // Text with variables

    value: ($) => $._text,
    path: ($) => $._text,
    _text: ($) => seq($._piece, repeat(seq(optional($._space), $._piece))),
    _piece: ($) => choice(/[^\s{]+/, "{", $._variable),

    _variable: ($) => choice($.variable, $.dynamic_variable),
    variable: () => mark(/\{\{[^\r\n{}]*\}\}/),
    dynamic_variable: () =>
      token(prec(PREC.LINE, /\{\{[ \t]*\$[^\r\n{}.\[][^\r\n{}]*\}\}/)),

    _space: () => /[ \t]+/,
    _blank: () => /[ \t]*\r?\n/,
  },
});
