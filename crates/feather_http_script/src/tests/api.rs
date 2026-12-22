use feather_http::TestResult;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::{Project, error, log};

#[tokio::test]
async fn logs_values_like_the_documentation() {
    let project = Project::new().await;
    let report = project
        .after(
            "application/json",
            r#"{"name": "Ada", "list": [1, 2]}"#,
            r#"client.log("one", 2, true, null, undefined);
console.log(response.body);
console.log(["1", "3"]);
console.log(new Error("bad"), new Map([["a", 1n]]), new Uint8Array([1, 2]));
const circle = {}; circle.self = circle; console.log(circle);"#,
        )
        .await;
    assert_eq!(
        log(&report),
        [
            "one 2 true null undefined",
            "{\n  \"name\": \"Ada\",\n  \"list\": [\n    1,\n    2\n  ]\n}",
            r#"["1","3"]"#,
            "bad {\n  \"a\": \"1\"\n} [\n  1,\n  2\n]",
            "[an object that contains itself]",
        ]
    );
}

#[tokio::test]
async fn tests_run_after_the_script_and_a_failure_is_a_result() {
    let project = Project::new().await;
    let report = project
        .after(
            "application/json",
            r#"{"headers": {}}"#,
            r#"client.test("status", function() {
    client.assert(response.status === 200, "Response status is not 200");
});
client.test("option", () => client.assert(response.body.hasOwnProperty("headers"), "missing"));
client.test("later", async () => { await sleep(1); client.assert(false); });
client.test("broken", () => { undefinedName; });
client.log("the script ends");"#,
        )
        .await;
    assert_eq!(log(&report), ["the script ends"]);
    let tests: Vec<_> = report
        .tests
        .iter()
        .map(|test| (test.name.as_str(), test.failure.as_deref()))
        .collect();
    assert_eq!(tests.len(), 4);
    assert_eq!(tests[0], ("status", Some("Response status is not 200")));
    assert_eq!(tests[1], ("option", None));
    assert_eq!(tests[2], ("later", Some("The assertion failed")));
    let failure = tests[3].1.unwrap();
    assert!(
        failure.starts_with("ReferenceError: undefinedName is not defined (test.http, line 9,"),
        "{failure}"
    );
}

#[tokio::test]
async fn exit_ends_the_script_and_cannot_be_caught() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"client.test("made before", () => {});
setTimeout(() => client.log("timer"), 1);
try { client.log("before"); client.exit(); } catch { client.log("caught"); } finally { client.log("finally"); }
client.log("after");"#,
        )
        .await;
    assert_eq!(log(&report), ["before"]);
    assert!(report.has_exited);
    assert_eq!(
        report.tests,
        [TestResult {
            name: "made before".to_string(),
            failure: None
        }]
    );
}

#[tokio::test]
async fn global_variables_keep_their_types() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const all = client.global;
client.log(all.isEmpty(), all.get("missing"));
all.set("text", "a"); all.set("number", 5); all.set("object", {b: [1, null]}); all.set("nothing", undefined);
client.log(all.get("text") + 1, all.get("number") + 1, all.get("object").b.length, all.get("nothing"));
all.clear("text");
client.log(all.isEmpty(), all.get("text"), client.variables.global.get("number"));
all.headers.set("X-One", 1); all.headers.set("X-Two", "2"); all.headers.set("x-one", "3"); all.headers.clear("X-Two");"#,
        )
        .await;
    assert_eq!(log(&report), ["true null", "a1 6 2 null", "false null 5"]);
    let globals = project.session.globals();
    assert_eq!(
        serde_json::Value::from(globals.variables),
        json!({"number": 5, "object": {"b": [1, null]}, "nothing": null})
    );
    assert_eq!(globals.headers, [("x-one".to_string(), "3".to_string())]);

    let report = project
        .before(r#"client.global.clearAll(); client.log(client.global.isEmpty()); client.global.set("f", () => 1);"#)
        .await;
    assert_eq!(report.log, ["true"]);
    assert!(error(&report).contains("a variable can't hold a function"));
    assert!(project.session.globals().variables.is_empty());
}

#[tokio::test]
async fn reads_every_scope_of_variables() {
    let mut project = Project::new().await;
    project.write(
        "http-client.env.json",
        r#"{"dev": {"host": "example.org", "url": "https://{{host}}/", "ids": [1, 2]}}"#,
    );
    project.environment = Some("dev".to_string());
    let result = project
        .run_one(&format!(
            "@greeting = Hello {{{{host}}}}\n\n###\n< {{%\n\
             client.log(request.environment.get(\"url\"), request.environment.get(\"ids\"), request.environment.get(\"no\"));\n\
             client.log(client.variables.environment.get(\"host\"), client.variables.file.get(\"greeting\"), client.variables.file.get(\"no\"));\n\
             request.variables.set(\"own\", 7);\n\
             client.log(client.variables.request.get(\"own\"), request.variables.get(\"no\"));\n\
             client.variables.environment.set(\"host\", \"x\");\n%}}\nGET {}\n",
            project.server.url("/")
        ))
        .await;
    assert_eq!(
        result.scripts.log,
        [
            "https://example.org/ [1,2] null",
            "example.org Hello example.org null",
            "7 null"
        ]
    );
    assert!(error(&result.scripts).contains("can't change environment variables"));
}

#[tokio::test]
async fn sees_the_request_before_and_after_it_is_sent() {
    let project = Project::new().await;
    let url = project.server.url("/{{id}}");
    let result = project
        .run_one(&format!(
            "< {{%\n\
             client.log(request.method, request.url.getRaw() === \"{url}\", request.url.tryGetSubstituted().endsWith(\"/{{{{id}}}}\"));\n\
             request.variables.set(\"id\", 7);\n\
             client.log(request.url.tryGetSubstituted().endsWith(\"/7\"), request.body.getRaw(), request.body.tryGetSubstituted());\n\
             const header = request.headers.findByName(\"x-id\");\n\
             client.log(header.name, header.getRawValue(), header.tryGetSubstitutedValue(), request.headers.all().length, request.headers.findByName(\"no\"));\n\
             client.log(request.iteration());\n%}}\n\
             POST {url}\nX-Id: {{{{id}}}}\n\nbody {{{{id}}}}\n\n\
             > {{%\nclient.log(request.url().endsWith(\"/7\"), request.body(), request.headers.findByName(\"X-Id\").value(), request.templateValue(0), request.templateValue(9), request.variables.get(\"id\"));\n%}}\n"
        ))
        .await;
    assert_eq!(
        log(&result.scripts),
        [
            "POST true true",
            "true body {{id}} body 7",
            "X-Id {{id}} 7 1 null",
            "0",
            "true body 7 7 7 null 7",
        ]
    );
}

#[tokio::test]
async fn sees_status_headers_and_cookies() {
    let project = Project::new().await;
    project.server.reply(
        "Content-Type: text/plain; charset=ISO-8859-1\r\nX-A: 1\r\nX-A: 2\r\n\
         Set-Cookie: id=a=b; Path=/; HttpOnly\r\nSet-Cookie: other=2; Secure; Max-Age=5\r\n",
        b"caf\xe9",
    );
    let result = project
        .run_one(&format!(
            "GET {}\n\n> {{%\n\
             client.log(response.status, response.contentType.mimeType, response.contentType.charset, response.body);\n\
             client.log(response.headers.valueOf(\"x-a\"), response.headers.valuesOf(\"X-A\"), response.headers.valueOf(\"no\"), response.headers.valuesOf(\"no\"));\n\
             const [cookie] = response.cookiesByName(\"id\");\n\
             client.log(response.cookies().length, cookie.value, cookie.path, cookie.httpOnly, response.cookies()[1].maxAge);\n%}}\n",
            project.server.url("/")
        ))
        .await;
    assert_eq!(
        log(&result.scripts),
        [
            "201 text/plain ISO-8859-1 café",
            r#"1 ["1","2"] null []"#,
            "2 a=b / true 5",
        ]
    );
}

#[tokio::test]
async fn reads_the_body_by_its_type() {
    let project = Project::new().await;
    let kind = "client.log(typeof response.body, response.body)";
    for (content_type, body, expected) in [
        ("application/problem+json", "[1]", "object [1]"),
        ("application/json", "{broken", "string {broken"),
        ("text/html", "<p>", "string <p>"),
        ("application/xml", "<a>", "string <a>"),
        ("application/atom+xml", "<a/>", "object <a/>"),
    ] {
        let report = project.after(content_type, body, kind).await;
        assert_eq!(log(&report), [expected], "{content_type}");
    }
}

#[tokio::test]
async fn reads_streams_line_by_line() {
    let project = Project::new().await;
    let report = project
        .after(
            "application/x-ndjson",
            "{\"price\": 1}\n\nplain\r\n{\"price\": 3}\n",
            r#"let count = 0;
response.body.onEachLine((line, unsubscribe) => {
    count++;
    client.log(line.price ?? line);
    client.test("line " + count, () => client.assert(count === 2));
    if (count === 2) unsubscribe();
}, () => client.log("finished"));
client.log("subscribed");"#,
        )
        .await;
    assert_eq!(log(&report), ["subscribed", "1", "plain", "finished"]);
    assert_eq!(report.tests.len(), 2);
    assert!(report.tests.iter().all(|test| test.failure.is_none()));

    let report = project
        .after(
            "text/event-stream",
            "event: a\ndata: {\"x\": 1}\n\n: comment\ndata: text\n\n",
            "response.body.onEachLine((line) => client.log(line.x ?? line)); response.body.onEachMessage(() => {});",
        )
        .await;
    assert!(error(&report).contains("response.body.onEachMessage() isn't available in Feather"));

    let report = project
        .after(
            "text/event-stream",
            "event: a\ndata: {\"x\": 1}\n\n: comment\ndata: text\n\n",
            "response.body.onEachLine((line) => client.log(line.x ?? line));",
        )
        .await;
    assert_eq!(log(&report), ["1", "text"]);
}

const FOOD: &str = r#"<?xml version="1.0"?><menu xmlns:p="urn:p"><food id="f1" class="a b" name="n"><name>Belgian &amp; Waffles</name><calories>650</calories></food><food type="all"><name>Toast</name></food><p:extra>1</p:extra></menu>"#;

#[tokio::test]
async fn reads_xml_as_a_document() {
    let project = Project::new().await;
    let report = project
        .after(
            "text/xml",
            FOOD,
            r#"const foods = response.body.getElementsByTagName("food");
client.log(foods.length, foods[0].getElementsByTagName("name")[0].textContent.trim());
client.log(response.body.getElementById("f1").tagName, response.body.getElementsByClassName("b").length, response.body.getElementsByName("n")[0].id, foods[0].className);
client.log(foods[1]);
client.log(new XMLSerializer().serializeToString(response.body).length > 100);
const root = response.body.documentElement, first = root.firstChild, second = first.nextSibling;
client.log(root.nodeName, root.nodeType, first.nodeValue, first.parentNode === root, second.previousSibling === first, root.lastChild.nodeName, first.ownerDocument === response.body);
client.log(root.hasChildNodes(), root.contains(second), first.getRootNode() === response.body, first.isConnected, first.isSameNode(first), first.isEqualNode(first.cloneNode(true)), first.compareDocumentPosition(second), root.lookupNamespaceURI("p"), root.lookupPrefix("urn:p"), root.isDefaultNameSpace(null));
const made = response.body.createElement("made"); made.id = "m"; made.className = "c"; made.textContent = "<&";
root.insertBefore(made, first); root.removeChild(first); root.replaceChild(response.body.createElement("other"), second); root.normalize();
client.log(response.body.documentElement);"#,
        )
        .await;
    assert_eq!(
        log(&report),
        [
            "2 Belgian & Waffles",
            "food 1 f1 a b",
            r#"<food type="all"><name>Toast</name></food>"#,
            "true",
            "menu 1 null true true p:extra true",
            "true true true true true true 4 urn:p p true",
            r#"<menu xmlns:p="urn:p"><made id="m" class="c">&lt;&amp;</made><other/><p:extra>1</p:extra></menu>"#,
        ]
    );
}

#[tokio::test]
async fn selects_with_xpath_and_json_path() {
    let project = Project::new().await;
    let report = project
        .after(
            "text/xml",
            FOOD,
            r#"client.log(xpath(response.body, '//food[@type="all"][1]/name/text()'));
client.log(xpath(response.body, "count(//food)"), xpath(response.body, "//food/name/text()"), xpath(response.body, "//none"), xpath(response.body, "//food/@id"));
client.log(xpath("<a><b/></a>", "//b"), xpath(response.body, "//p:extra/text()"));
xpath(response.body, "//[");"#,
        )
        .await;
    assert_eq!(
        report.log,
        [
            "Toast",
            r#"2 ["Belgian & Waffles","Toast"] null f1"#,
            "<b/> 1",
        ]
    );
    assert!(report.error.is_some());

    let report = project
        .after(
            "application/json",
            r#"{"slideshow": {"slides": [{"title": "Wake", "n": 1}, {"title": "Up", "n": 2}]}}"#,
            r#"client.log(jsonPath(response.body, "$.slideshow.slides[0].title"));
client.log(jsonPath(response.body, "$..title"), jsonPath(response.body, "$.slideshow.slides[?(@.n > 1)].title"), jsonPath(response.body, "$.no"));
client.log(jsonPath([5, 6], "$[1]"), jsonPath('{"a": 1}', "a"), jsonPath({a: 1}, "$").a);
jsonPath({}, "$[");"#,
        )
        .await;
    assert_eq!(
        report.log,
        ["Wake", r#"["Wake","Up"] ["Up"] null"#, "6 1 1"]
    );
    assert!(error(&report).starts_with("The JSONPath $[ can't be read"));
}

#[tokio::test]
async fn parses_documents_from_text() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const page = new DOMParser().parseFromString("<p>one<br><b class=x>two</b></p>", "text/html");
client.log(page.getElementsByClassName("x")[0].textContent);
try { new DOMParser().parseFromString("<a><b></a>", "application/xml"); } catch (error) { client.log(error.message.startsWith("The text can't be read as application/xml")); }
const bomb = '<!DOCTYPE a [<!ENTITY x "xx"><!ENTITY f SYSTEM "file:///etc/passwd">]><a>&f;</a>';
new DOMParser().parseFromString(bomb, "application/xml");"#,
        )
        .await;
    assert_eq!(report.log, ["two", "true"]);
    assert!(error(&report).contains("entity"));
}

#[tokio::test]
async fn has_url_parameters_and_base64() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const parameters = new URLSearchParams("foo=1&bar=2");
client.log(parameters.has("bar"), parameters.has("param"), parameters.get("foo"), parameters.get("no"));
parameters.append("foo", 3);
client.log(parameters.getAll("foo"), [...parameters.values()], [...parameters.keys()], parameters.size);
const pairs = new URLSearchParams([["planet", "tatooine"], ["year", "2"]]); pairs.set("year", 3); pairs.delete("planet");
client.log(pairs.toString(), new URLSearchParams({b: "ü &=", a: "x"}).toString(), [...new URLSearchParams("?a+b=%C3%BC+%")]);
const sorted = new URLSearchParams("b=2&a=1&b=1"); sorted.sort(); sorted.forEach((value, name) => client.log(name, value));
client.log(btoa("Hello, world"), Window.atob(Window.btoa("Hello, world")), atob("SGk="));
client.log(string2byteArray("é"));
btoa("€");"#,
        )
        .await;
    assert_eq!(
        report.log,
        [
            "true false 1 null",
            r#"["1","3"] ["1","2","3"] ["foo","bar","foo"] 3"#,
            "year=3 b=%C3%BC+%26%3D&a=x [\n  [\n    \"a b\",\n    \"ü %\"\n  ]\n]",
            "a 1",
            "b 2",
            "b 1",
            "SGVsbG8sIHdvcmxk Hello, world Hi",
            "[\n  195,\n  169\n]",
        ]
    );
    assert!(report.error.is_some());
}

#[tokio::test]
async fn has_built_in_variables() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"client.log($uuid.length, $random.uuid !== $random.uuid, typeof $timestamp, $isoTimestamp.endsWith("Z"), $randomInt < 1000);
const number = $random.integer(5, 7), part = $random.float(1.5, 2.5);
client.log(number === 5 || number === 6, part >= 1.5 && part < 2.5, $random.integer() < 1000);
client.log($random.alphabetic(5).length, $random.alphanumeric(6).length, /^[0-9a-f]{4}$/.test($random.hexadecimal(4)), $random.email.includes("@"), $random.address.city.length > 0);
client.log(typeof $env.PATH, $env.FEATHER_HAS_NO_SUCH_VARIABLE);
for (const read of [() => $random.beer.name, () => $random.locale.name.fullName("fr"), () => $exampleServer, () => $random.integer(5, 1), () => $random.alphabetic("a"), () => $auth.token("id")]) {
    try { read(); client.log("no error"); } catch (error) { client.log(error.message); }
}"#,
        )
        .await;
    let log = log(&report);
    assert_eq!(
        log[..4].to_vec(),
        [
            "36 true number true true",
            "true true true",
            "5 6 true true true",
            "string undefined",
        ]
    );
    assert_eq!(
        log[4],
        "Feather has no built-in variable $random.beer.name."
    );
    assert_eq!(log[5], "$random.locale isn't available in Feather.");
    assert!(log[6].contains("$exampleServer"), "{}", log[6]);
    assert!(log[7].contains("the smaller one first"), "{}", log[7]);
    assert!(log[8].contains("needs numbers"), "{}", log[8]);
    assert!(
        log[9].contains("There is no token of \"id\" yet"),
        "{}",
        log[9]
    );
}

#[tokio::test]
async fn waits_for_timers() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const cancelled = setTimeout(() => client.log("never"), 5);
setTimeout((name) => client.log(name), 30, "last");
setTimeout(() => client.log("first"), 0);
clearTimeout(cancelled);
const start = Date.now();
await sleep(20);
client.log("slept", Date.now() - start >= 15);"#,
        )
        .await;
    assert_eq!(log(&report), ["first", "slept true", "last"]);
}

#[tokio::test]
async fn forbidden_functions_say_so() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"for (const name of ["exec", "execFile", "execSync", "execFileSync", "spawn", "spawnSync"]) {
    try { globalThis[name]("ls"); } catch (error) { client.log(error.message === `${name}() isn't available in Feather: scripts can't start programs.`); }
}
for (const run of [() => fetch("http://localhost"), () => new XMLHttpRequest(), () => new WebSocket("ws://x")]) {
    try { run(); } catch (error) { client.log(error.message.includes("no network access")); }
}
client.log(typeof process, typeof std, typeof os, typeof Deno, typeof java, typeof bjson);
require("fs");"#,
        )
        .await;
    let mut expected = vec!["true"; 9];
    expected.push("undefined undefined undefined undefined undefined undefined");
    assert_eq!(report.log, expected);
    assert!(error(&report).starts_with("require() isn't available in Feather"));
}

#[tokio::test]
async fn constructed_code_stays_in_the_sandbox() {
    let project = Project::new().await;
    let report = project
        .before(
            r#"const outer = client.log.constructor.constructor("return this")();
client.log(outer === globalThis, eval("typeof process"), new Function("return typeof exec")());
const found = Object.getOwnPropertyNames(globalThis).filter((name) => /host|native|kit/i.test(name));
client.log(found);
try { eval("exec('ls')"); } catch (error) { client.log(error.message.includes("can't start programs")); }"#,
        )
        .await;
    assert_eq!(log(&report), ["true undefined function", "[]", "true"]);
}

#[tokio::test]
async fn a_response_stays_data() {
    let project = Project::new().await;
    let report = project
        .after(
            "application/json",
            r#"{"__proto__": {"polluted": 1}, "constructor": {"prototype": {"polluted": 2}}, "code": "{% client.exit() %}", "toJSON": "x"}"#,
            r#"client.log(Object.keys(response.body).length, response.body.polluted, ({}).polluted);
client.global.set("body", response.body);
client.log(client.global.get("body").polluted, ({}).polluted, Object.hasOwn(client.global.get("body"), "__proto__"));
client.log(jsonPath(response.body, "$").polluted, Object.keys(jsonPath(response.body, "$['__proto__']")));
client.global.set("__proto__", {polluted: 3});
client.log(({}).polluted, client.global.get("__proto__").polluted, client.global.get("constructor"));
client.global.set("code", response.body.code);"#,
        )
        .await;
    assert_eq!(
        log(&report),
        [
            "4 undefined undefined",
            "undefined undefined true",
            r#"undefined ["polluted"]"#,
            "undefined 3 null",
        ]
    );
    let globals = project.session.globals();
    assert_eq!(
        globals.variables.get("code"),
        Some(&json!("{% client.exit() %}"))
    );
    assert_eq!(
        globals.variables.get("body").unwrap()["__proto__"],
        json!({"polluted": 1})
    );
}

#[tokio::test]
async fn keeps_every_kind_of_unicode() {
    let project = Project::new().await;
    let text =
        "e\u{301} ß 漢字 \u{1f469}\u{200d}\u{1f4bb} \u{202e}rtl\u{202c} \u{2028} \u{feff} \u{0}end";
    let body = serde_json::to_string(&json!({ "text": text })).unwrap();
    let report = project
        .after(
            "application/json",
            body,
            r#"client.log(response.body.text);
client.global.set("ключ 😀", response.body.text);
client.log(client.global.get("ключ 😀") === response.body.text, "\ud800x");
client.global.set("half", {value: "\udfff"});
client.test("naïve 😀", () => client.assert(false, "ü\u0000"));"#,
        )
        .await;
    assert_eq!(log(&report), [text, "true \u{fffd}x"]);
    let globals = project.session.globals();
    assert_eq!(globals.variables.get("ключ 😀"), Some(&json!(text)));
    assert_eq!(
        globals.variables.get("half"),
        Some(&json!({"value": "\u{fffd}"}))
    );
    assert_eq!(report.tests[0].name, "naïve 😀");
    assert_eq!(report.tests[0].failure.as_deref(), Some("ü\0"));
}
