(comment) @comment

(comment
  tag: (tag) @attribute)

(comment
  value: (tag_value) @string)

(request_separator) @punctuation.special

(request_name) @title

(method) @keyword

(http_version) @constant

(target_url) @link_uri

(header_name) @property

(header
  value: (value) @string)

(request
  header_continuation: (value) @string)

(variable_declaration
  value: (value) @string)

(override
  value: (value) @string)

(identifier) @variable

(path) @string

(encoding) @constant

(message_separator) @punctuation.special

(ignored_text) @comment

[
  "import"
  "run"
] @keyword

[
  "<"
  "<@"
  ">"
  ">>"
  "<>"
  "="
  "#"
] @operator

[
  "{%"
  "={%"
  ">{%"
  "%}"
] @punctuation.special

[
  ":"
  ","
] @punctuation.delimiter

[
  "("
  ")"
] @punctuation.bracket

(variable) @variable.special

(dynamic_variable) @constant.builtin
