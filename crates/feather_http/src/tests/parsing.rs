use std::time::Duration;

use pretty_assertions::assert_eq;
use rand::rngs::StdRng;
use rand::{Rng as _, SeedableRng as _};

use crate::{
    BodyPart, HttpFile, HttpVersion, JsonPath, RequestKind, RunTarget, ScriptContent, Severity,
    Step, TemplatePart, curl_to_request, parse, template_parts,
};

const EVERYTHING: &str = r#"@host = example.test
import other.http
={%
import { log } from "logger"
%}

### First request
# A comment
# @no-redirect
// @timeout 5 m
// @connection-timeout 200 ms
< {%
    request.variables.set("a", 1)
%}
< scripts/before.js
POST https://{{host}}/api
    /users
    ?id=1
    &name=x HTTP/2 (Prior Knowledge)
Content-Type: application/json
// a comment between headers
X-Long: one;
    two
Empty:

{
  # not sent
  "a": "{{a}}"
}
< ./more.json
<@latin1 old.txt

> {% client.log("ä") %}
> after.js
>>! {{$historyFolder}}/out.json
<> 2021-03-21T151414.200.txt

###
# @name = second
example.test/get

###
# @name second
GET /path
Host: example.test
> after.js

###
run #First request (@host=a,b, @x = 2)
run ./folder/all.http

###
WEBSOCKET ws://example.test/socket

first
===
second

###
GRPC example.test:50051/pkg.Service/Method

{}
### Query
GRAPHQL http://example.test/graphql

query { a }
### Unusual
PURGE *
"#;

fn slice<'a>(text: &'a str, range: &std::ops::Range<usize>) -> &'a str {
    text.get(range.clone()).unwrap()
}

#[test]
fn reads_every_construct_with_its_place() {
    let file = parse(EVERYTHING);
    assert!(file.diagnostics.is_empty(), "{:?}", file.diagnostics);
    assert_eq!(file.requests.len(), 7);
    assert_eq!(
        file.steps,
        [
            Step::Request(0),
            Step::Request(1),
            Step::Request(2),
            Step::Run(0),
            Step::Run(1),
            Step::Request(3),
            Step::Request(4),
            Step::Request(5),
            Step::Request(6)
        ]
    );

    let first = &file.requests[0];
    assert_eq!(first.unique_name, "First request");
    assert_eq!(
        slice(EVERYTHING, &first.name.as_ref().unwrap().range),
        "First request"
    );
    assert_eq!(
        slice(EVERYTHING, first.separator.as_ref().unwrap()),
        "### First request"
    );
    assert_eq!(first.method.as_ref().unwrap().value, "POST");
    assert_eq!(
        first.target.as_str(),
        "https://{{host}}/api/users?id=1&name=x"
    );
    assert_eq!(
        slice(EVERYTHING, &first.request_line),
        "POST https://{{host}}/api\n    /users\n    ?id=1\n    &name=x HTTP/2 (Prior Knowledge)"
    );
    let name = first.target.as_str().find("name=x").unwrap();
    assert_eq!(
        slice(EVERYTHING, &first.target.source_range(name..name + 6)),
        "name=x"
    );
    let version = first.version.as_ref().unwrap();
    assert_eq!(version.value, HttpVersion::Http2PriorKnowledge);
    assert_eq!(
        slice(EVERYTHING, &version.range),
        "HTTP/2 (Prior Knowledge)"
    );
    let headers: Vec<_> = first
        .headers
        .iter()
        .map(|header| (header.name.value.as_str(), header.value.as_str()))
        .collect();
    assert_eq!(
        headers,
        [
            ("Content-Type", "application/json"),
            ("X-Long", "one; two"),
            ("Empty", "")
        ]
    );
    assert_eq!(
        slice(EVERYTHING, &first.headers[1].range),
        "X-Long: one;\n    two"
    );

    assert!(first.tags.no_redirect);
    assert!(!first.tags.no_log);
    assert_eq!(first.tags.timeout, Some(Duration::from_secs(300)));
    assert_eq!(
        first.tags.connection_timeout,
        Some(Duration::from_millis(200))
    );

    let [ScriptContent::Inline(code), ScriptContent::File(path)] = [
        &first.pre_request_scripts[0].content,
        &first.pre_request_scripts[1].content,
    ] else {
        panic!("{:?}", first.pre_request_scripts);
    };
    assert_eq!(code.as_str(), "\n    request.variables.set(\"a\", 1)\n");
    assert_eq!(slice(EVERYTHING, &code.range()), code.as_str());
    assert_eq!(path.as_str(), "scripts/before.js");

    let body = first.body.as_ref().unwrap();
    let [
        BodyPart::Text(text),
        BodyPart::File(more),
        BodyPart::File(old),
    ] = body.parts.as_slice()
    else {
        panic!("{body:?}");
    };
    assert_eq!(text.as_str(), "{\n  \"a\": \"{{a}}\"\n}");
    let variable = text.as_str().find("{{a}}").unwrap();
    assert_eq!(
        slice(EVERYTHING, &text.source_range(variable..variable + 5)),
        "{{a}}"
    );
    assert_eq!(more.path.as_str(), "./more.json");
    assert!(!more.at_sign);
    assert_eq!(old.path.as_str(), "old.txt");
    assert_eq!(old.encoding.as_ref().unwrap().value, "latin1");
    assert_eq!(slice(EVERYTHING, &old.range), "<@latin1 old.txt");

    assert_eq!(first.response_handlers.len(), 2);
    let ScriptContent::Inline(code) = &first.response_handlers[0].content else {
        panic!();
    };
    assert_eq!(code.as_str(), " client.log(\"ä\") ");
    let output = first.output.as_ref().unwrap();
    assert!(output.overwrite);
    assert_eq!(output.path.as_str(), "{{$historyFolder}}/out.json");
    assert_eq!(first.references[0].as_str(), "2021-03-21T151414.200.txt");

    assert_eq!(file.requests[1].unique_name, "second #2");
    assert_eq!(file.requests[1].method_name(), "GET");
    assert_eq!(file.requests[2].unique_name, "second #3");
    assert_eq!(file.requests[2].target.as_str(), "/path");
    assert_eq!(file.requests[2].response_handlers.len(), 1);
    assert_eq!(file.requests[3].kind, RequestKind::WebSocket);
    assert_eq!(
        file.requests[3]
            .body
            .as_ref()
            .unwrap()
            .text()
            .unwrap()
            .as_str(),
        "first\n===\nsecond"
    );
    assert_eq!(file.requests[4].kind, RequestKind::Grpc);
    assert_eq!(file.requests[5].kind, RequestKind::GraphQl);
    assert_eq!(file.requests[6].method_name(), "PURGE");
    assert_eq!(file.requests[6].target.as_str(), "*");

    let RunTarget::Request(name) = &file.runs[0].target else {
        panic!();
    };
    assert_eq!(name.value, "First request");
    assert_eq!(slice(EVERYTHING, &name.range), "First request");
    let overrides: Vec<_> = file.runs[0]
        .overrides
        .iter()
        .map(|variable| (variable.name.value.as_str(), variable.value.as_str()))
        .collect();
    assert_eq!(overrides, [("host", "a,b"), ("x", "2")]);
    assert_eq!(
        slice(EVERYTHING, &file.runs[0].overrides[1].range),
        "@x = 2"
    );
    assert!(matches!(
        &file.runs[1].target,
        RunTarget::File(path) if path.as_str() == "./folder/all.http"
    ));
    assert_eq!(file.imports[0].path.as_str(), "other.http");
    assert_eq!(file.variables[0].name.value, "host");
    assert_eq!(file.variables[0].value.as_str(), "example.test");
    assert_eq!(file.common_scripts.len(), 1);
}

#[test]
fn line_ends_a_mark_and_a_missing_last_line_end_change_nothing() {
    let summary = |file: &HttpFile| -> Vec<String> {
        file.requests
            .iter()
            .map(|request| {
                let body: Vec<_> = request
                    .body
                    .iter()
                    .flat_map(|body| &body.parts)
                    .map(|part| match part {
                        BodyPart::Text(text) => text.as_str().to_string(),
                        BodyPart::File(file) => format!("< {}", file.path.as_str()),
                    })
                    .collect();
                format!(
                    "{} {} {} {body:?}",
                    request.unique_name,
                    request.method_name(),
                    request.target.as_str()
                )
            })
            .collect()
    };
    let expected = summary(&parse(EVERYTHING));
    for text in [
        EVERYTHING.replace('\n', "\r\n"),
        EVERYTHING.replace('\n', "\r"),
        format!("\u{feff}{EVERYTHING}"),
        EVERYTHING.trim_end().to_string(),
        format!("###\n###\n{EVERYTHING}###\n###"),
    ] {
        let file = parse(&text);
        assert!(file.diagnostics.is_empty(), "{:?}", file.diagnostics);
        assert_eq!(summary(&file), expected);
        let first = &file.requests[0];
        assert_eq!(slice(&text, &first.headers[0].name.range), "Content-Type");
    }
}

#[test]
fn half_written_requests_say_what_is_missing() {
    for (text, message, place) in [
        ("GET", "The address is missing.", "GET"),
        (
            "GET http://x.test\nAccept",
            "A header needs the form \"Name: value\". The body starts after an empty line.",
            "Accept",
        ),
        (
            "GET http://x.test\n\n> {% client",
            "This script is not closed. Write %} at its end.",
            "> {%",
        ),
        (
            "GET http://x.test HTTP/9",
            "Only HTTP/1.1, HTTP/2 and HTTP/2 (Prior Knowledge) can be sent.",
            "HTTP/9",
        ),
        (
            "@name",
            "A variable needs the form \"@name = value\".",
            "@name",
        ),
        (
            "# @timeout soon\nGET http://x.test",
            "Write the time as a number with ms, s or m, for example \"@timeout 30 s\".",
            "@timeout soon",
        ),
    ] {
        let file = parse(text);
        let diagnostic = file
            .diagnostics
            .first()
            .unwrap_or_else(|| panic!("no diagnostic for {text}"));
        assert_eq!(diagnostic.message, message);
        assert_eq!(slice(text, &diagnostic.range), place);
        assert_eq!(diagnostic.severity, Severity::Error);
    }
}

#[test]
fn an_error_in_one_request_leaves_the_others_alone() {
    let file = parse("GET http://a.test\n\n> {% open\n### two\nGET http://b.test\n");
    assert_eq!(file.requests.len(), 2);
    assert_eq!(file.requests[1].target.as_str(), "http://b.test");
    assert_eq!(file.diagnostics.len(), 1);
}

/// Every place must lie in the text and between two characters, or the editor would fail.
fn check_places(text: &str, file: &HttpFile) {
    let check = |range: std::ops::Range<usize>| {
        assert!(
            text.get(range.clone()).is_some(),
            "{range:?} is not a place in {text:?}"
        );
    };
    for diagnostic in &file.diagnostics {
        check(diagnostic.range.clone());
    }
    for request in &file.requests {
        check(request.range.clone());
        check(request.request_line.clone());
        check(request.target.range());
        for header in &request.headers {
            check(header.range.clone());
            check(header.name.range.clone());
            check(header.value.range());
        }
        if let Some(body) = &request.body {
            check(body.range.clone());
            for part in &body.parts {
                match part {
                    BodyPart::Text(text) => {
                        check(text.range());
                        for part in template_parts(text.as_str()) {
                            if let TemplatePart::Expression { outer, .. } = part {
                                check(text.source_range(outer));
                            }
                        }
                    }
                    BodyPart::File(file) => check(file.range.clone()),
                }
            }
        }
        for script in request
            .pre_request_scripts
            .iter()
            .chain(&request.response_handlers)
        {
            check(script.range.clone());
        }
        for tag in &request.tags.written {
            check(tag.range.clone());
        }
    }
    for run in &file.runs {
        check(run.range.clone());
        for variable in &run.overrides {
            check(variable.range.clone());
        }
    }
    for variable in &file.variables {
        check(variable.range.clone());
        check(variable.value.range());
    }
}

#[test]
fn text_that_is_cut_anywhere_is_read() {
    for text in [EVERYTHING.to_string(), EVERYTHING.replace('\n', "\r\n")] {
        for (index, _) in text.char_indices() {
            let (start, end) = text.split_at(index);
            check_places(start, &parse(start));
            check_places(end, &parse(end));
        }
    }
}

#[test]
fn random_text_is_read() {
    const PIECES: &[&str] = &[
        "###",
        "\n",
        "\r\n",
        "\r",
        " ",
        "\t",
        "GET",
        "get",
        "http://",
        "a.test",
        "/",
        "?",
        "&",
        "=",
        ":",
        "#",
        "//",
        "@",
        "@name",
        "@timeout",
        "{{",
        "}}",
        "{%",
        "%}",
        "={%",
        "<",
        "<@",
        "<>",
        ">",
        ">>",
        ">>!",
        "run",
        "import",
        "(",
        ")",
        "(@a=1",
        ",",
        "HTTP/1.1",
        "(Prior Knowledge)",
        "--part",
        "ä",
        "\u{feff}",
        "日本",
        "\"",
        "'",
        "\\",
        "$",
        "$random.",
        "[",
        "]",
        "..",
        "*",
        "%",
        "%41",
        "^",
        "curl",
        "-d",
        "-H",
        "\u{0}",
    ];
    let mut random = StdRng::seed_from_u64(12);
    for _ in 0..4000 {
        let length = random.random_range(0..40);
        let text: String = (0..length)
            .map(|_| PIECES[random.random_range(0..PIECES.len())])
            .collect();
        check_places(&text, &parse(&text));
        JsonPath::parse(&text).ok();
        curl_to_request(&format!("curl {text}")).ok();
    }
}

#[test]
fn finds_variables_between_other_braces() {
    let expressions = |text: &str| -> Vec<String> {
        template_parts(text)
            .into_iter()
            .filter_map(|part| match part {
                TemplatePart::Expression { inner, .. } => Some(text[inner].to_string()),
                TemplatePart::Text(_) => None,
            })
            .collect()
    };
    assert_eq!(expressions("{\"a\":{{ x }}}"), ["x"]);
    assert_eq!(expressions("{{{x}}}"), ["x"]);
    assert_eq!(expressions("{{a {{b}}"), ["b"]);
    assert!(expressions("{\"a\":{\"b\":{}}} {{\n}}").is_empty());
}

#[test]
fn json_paths_select_like_the_documentation_says() {
    let value = serde_json::json!({
        "host": {"url": "a", "x.y": "b"},
        "users": [
            {"id": 1, "name": "Ada", "tags": ["x"]},
            {"id": 2, "name": "Bob"},
            {"id": 3, "name": "Cid", "tags": []}
        ]
    });
    for (path, expected, is_definite) in [
        ("$.v.host.url", serde_json::json!(["a"]), true),
        ("v.host.['x.y']", serde_json::json!(["b"]), true),
        ("v['users'][-1].id", serde_json::json!([3]), true),
        (
            "v.users[*].name",
            serde_json::json!(["Ada", "Bob", "Cid"]),
            false,
        ),
        ("$.v..id", serde_json::json!([1, 2, 3]), false),
        ("v.users[0,2].id", serde_json::json!([1, 3]), false),
        ("v.users[1:].id", serde_json::json!([2, 3]), false),
        ("v.users[::-1].id", serde_json::json!([3, 2, 1]), false),
        (
            "v.users[?(@.id > 1 && @.tags)].id",
            serde_json::json!([3]),
            false,
        ),
        (
            "v.users[?(@.name == 'Ada' || !@.tags)].id",
            serde_json::json!([1, 2]),
            false,
        ),
        ("v.nothing", serde_json::json!([]), true),
    ] {
        let parsed = JsonPath::parse(path).unwrap();
        assert_eq!(parsed.variable, "v");
        let found: Vec<_> = parsed.select(&value).into_iter().cloned().collect();
        assert_eq!(serde_json::Value::from(found), expected, "{path}");
        assert_eq!(parsed.is_definite(), is_definite, "{path}");
    }
    for path in ["", "$", "a.", "a[", "a['b", "a[?", "a b", "a[?(@.x ~ 1)]"] {
        assert!(JsonPath::parse(path).is_err(), "{path}");
    }
}
