((json_body) @injection.content
  (#set! injection.language "json"))

((script_content) @injection.content
  (#set! injection.language "javascript"))

; These two languages come from extensions.
((xml_body) @injection.content
  (#set! injection.language "xml"))

((graphql_body) @injection.content
  (#set! injection.language "graphql"))
