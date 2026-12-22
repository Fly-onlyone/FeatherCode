//! The grammar of JetBrains `.http` files. It colours them; `feather_http` reads them.
//!
//! `src/parser.c`, `src/grammar.json` and `src/node-types.json` come out of `grammar.js` with
//! `tree-sitter generate --abi 14` (0.27.3), which needs no C compiler.

use tree_sitter_language::LanguageFn;

unsafe extern "C" {
    fn tree_sitter_http() -> *const ();
}

// SAFETY: this is the function that the generated parser defines.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_http) };

#[cfg(test)]
mod tests {
    use tree_sitter::{Parser, Tree};

    const EVERYTHING: &str = r#"@host = example.test
@id={{$random.uuid}}
@empty =
import other.http
={%
import { log } from "logger"
%}

### First request
# A comment
# @no-redirect
// @timeout 5 m
< {%
    request.variables.set("a", 100 % 7)
%}
< scripts/before.js
POST https://{{host}}/api
    /users
    ?id=1 HTTP/2 (Prior Knowledge)
Content-Type: application/json
// a comment between headers
X-Long: one;
  # a comment in a value
    two
Empty:
{{name}}: value

{
  # not sent
  "a": "{{a}}", "b": {"c": {}},

  "d": {{{e}}}
}
< ./more.json
<@latin1 old.txt

> {% client.log("ä") %}
> after.js
>{% client.log(1) %}
>>! {{$historyFolder}}/out.json
>> out-{{a}}.json
<> 2021-03-21T151414.200.txt
text that is not sent

###
# @name = second
example.test/get

###
# @name second
GET /path
Host: example.test
> after.js

### Form
POST example.test
< ./body.txt

###
POST example.test

--boundary
Content-Disposition: form-data; name="a"

>quoted
--boundary--

### Runs
run #First request (@host=a,b, @x = 2)
run #two (words)
run ./folder/all.http(@y={{z}})

###
WEBSOCKET ws://example.test/socket

{"first": 1}
===
=== wait-for-server
second {{x}}
===
<third/>

###
GRPC example.test:50051/pkg.Service/Method
Authorization: Bearer {{token}}

{}
### Query
GRAPHQL http://example.test/graphql

query Q($a: Int) {
  a(b: $a) { c }
}

fragment F on T { d }

{
  "a": 1
}

> {% client.test("a", () => {}) %}
### Markup
PUT example.test HTTP/1.1

<!DOCTYPE html>
<html></html>
### Unusual
PURGE *"#;

    fn parse(text: &str) -> Tree {
        let mut parser = Parser::new();
        parser.set_language(&super::LANGUAGE.into()).unwrap();
        parser.parse(text, None).unwrap()
    }

    /// The texts of all nodes of a kind.
    fn texts<'a>(tree: &Tree, text: &'a str, kind: &str) -> Vec<&'a str> {
        let mut found = Vec::new();
        let mut pending = vec![tree.root_node()];
        while let Some(node) = pending.pop() {
            if node.kind() == kind {
                found.push((node.start_byte(), &text[node.byte_range()]));
            }
            for index in 0..node.child_count() {
                pending.extend(node.child(index));
            }
        }
        found.sort();
        found.into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn every_construct_is_read_without_an_error() {
        for text in [
            EVERYTHING.to_string(),
            format!("{EVERYTHING}\n"),
            EVERYTHING.replace('\n', "\r\n"),
        ] {
            let tree = parse(&text);
            assert!(
                !tree.root_node().has_error(),
                "{}",
                tree.root_node().to_sexp()
            );
        }
        let tree = parse(EVERYTHING);
        assert_eq!(texts(&tree, EVERYTHING, "request").len(), 10);
        assert_eq!(
            texts(&tree, EVERYTHING, "method"),
            [
                "POST",
                "GET",
                "POST",
                "POST",
                "WEBSOCKET",
                "GRPC",
                "GRAPHQL",
                "PUT",
                "PURGE"
            ]
        );
        assert_eq!(texts(&tree, EVERYTHING, "script_content").len(), 5);
        assert_eq!(texts(&tree, EVERYTHING, "ignored_text").len(), 1);
        assert_eq!(
            texts(&tree, EVERYTHING, "dynamic_variable"),
            ["{{$random.uuid}}", "{{$historyFolder}}"]
        );
        assert_eq!(
            texts(&tree, EVERYTHING, "http_version"),
            [" HTTP/2 (Prior Knowledge)", " HTTP/1.1"]
        );
    }

    #[test]
    fn bodies_are_told_apart() {
        let tree = parse(EVERYTHING);
        let json = texts(&tree, EVERYTHING, "json_body");
        assert_eq!(json.len(), 4, "{json:?}");
        assert!(json[0].starts_with("{\n  # not sent"));
        assert!(json[0].ends_with("<@latin1 old.txt\n\n"));
        assert_eq!(json[1].trim(), "{\"first\": 1}");
        // The variables of a query start at a brace after an empty line.
        assert_eq!(json[3].trim(), "{\n  \"a\": 1\n}");
        let query = texts(&tree, EVERYTHING, "graphql_body");
        assert!(query[0].starts_with("query Q"));
        assert!(query[0].trim_end().ends_with("fragment F on T { d }"));
        assert_eq!(texts(&tree, EVERYTHING, "xml_body").len(), 2);
        assert_eq!(texts(&tree, EVERYTHING, "raw_body").len(), 3);
    }

    #[test]
    fn an_unfinished_request_leaves_the_others_alone() {
        for unfinished in ["GET ", "@x", "POST x\n\n> {%", "<", "{{", "GET x\nA"] {
            let text = format!("### one\nGET example.test\n\n### two\n{unfinished}");
            let tree = parse(&text);
            assert_eq!(
                texts(&tree, &text, "request").first(),
                Some(&"GET example.test\n\n"),
                "{unfinished:?}"
            );
        }
    }
}
