use feather_http::{HttpError, NoInteraction};
use pretty_assertions::assert_eq;
use serde_json::json;

use super::{Project, error};

#[tokio::test]
async fn a_script_changes_the_request_it_stands_before() {
    let mut project = Project::new().await;
    project.write(
        "http-client.private.env.json",
        r#"{"dev": {"secret": "key"}}"#,
    );
    project.environment = Some("dev".to_string());
    let result = project
        .run_one(&format!(
            "### sign\n< {{%\n\
             const signature = crypto.hmac.sha256()\n\
                 .withTextSecret(request.environment.get(\"secret\"))\n\
                 .updateWithText(request.body.tryGetSubstituted())\n\
                 .digest().toHex();\n\
             request.variables.set(\"signature\", signature);\n\
             request.variables.set(\"path\", \"users\");\n\
             client.global.headers.set(\"X-Global\", \"everywhere\");\n%}}\n\
             POST {}\nX-Signature: {{{{signature}}}}\n\n\
             The quick brown fox jumps over the lazy dog\n",
            project.server.url("/{{path}}")
        ))
        .await;
    assert_eq!(result.scripts.error, None);
    assert_eq!(result.response.unwrap().status.as_u16(), 201);
    let received = project.server.received();
    let request = received[0].to_lowercase();
    assert!(request.starts_with("post /users http/1.1"), "{request}");
    assert!(
        request.contains(
            "x-signature: f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        ),
        "{request}"
    );
    assert!(request.contains("x-global: everywhere"), "{request}");
}

#[tokio::test]
async fn global_variables_reach_later_requests_and_other_environments() {
    let mut project = Project::new().await;
    project.write(
        "http-client.env.json",
        r#"{"one": {"name": "first"}, "two": {"name": "second"}}"#,
    );
    project
        .server
        .reply_with("application/json", r#"{"token": "my-secret-token"}"#);
    let text = |script: &str| {
        format!(
            "### login\nPOST {}\n\n> {{%\n\
             client.global.set(\"auth_token\", response.body.token);\n%}}\n\
             ### use\nGET {}\nX-Token: {{{{auth_token}}}}\n\n> {{%\n{script}\n%}}\n",
            project.server.url("/login"),
            project.server.url("/use"),
        )
    };
    let first = text(
        "client.log(client.global.get('auth_token')); client.global.set('name', 'global'); client.global.set('count', 1);",
    );
    let second = text(
        "client.log(request.environment.get('name'), client.global.get('name'), client.global.get('count') + 1); client.global.clear('count');",
    );
    project.environment = Some("one".to_string());
    let report = project.run(&first).await;
    assert_eq!(report.results[1].scripts.log, ["my-secret-token"]);
    project.environment = Some("two".to_string());
    let report = project.run(&second).await;
    assert_eq!(report.results[1].scripts.error, None);
    assert_eq!(report.results[1].scripts.log, ["second global 2"]);

    assert!(
        project.server.received()[1]
            .to_lowercase()
            .contains("x-token: my-secret-token")
    );
    assert_eq!(
        serde_json::Value::from(project.session.globals().variables),
        json!({"auth_token": "my-secret-token", "name": "global"})
    );
}

#[tokio::test]
async fn scripts_run_in_their_order_and_share_only_variables() {
    let project = Project::new().await;
    project.write("second.js", "client.log('second', typeof leaked, typeof Array.prototype.mine, request.variables.get('a'));\nclient.test('from second', () => {});");
    let result = project
        .run_one(&format!(
            "< {{%\nleaked = 1; Array.prototype.mine = 1; client.log('first'); request.variables.set('a', 5);\n\
             client.test('from first', () => client.log('test of first'));\n%}}\n\
             < second.js\nGET {}\n\n\
             > {{%\nclient.log('third', typeof leaked);\n%}}\n> second.js\n",
            project.server.url("/")
        ))
        .await;
    assert_eq!(result.scripts.error, None);
    assert_eq!(
        result.scripts.log,
        [
            "first",
            "test of first",
            "second undefined undefined 5",
            "third undefined",
            "second undefined undefined 5",
        ]
    );
    let names: Vec<_> = result
        .scripts
        .tests
        .iter()
        .map(|test| test.name.as_str())
        .collect();
    assert_eq!(names, ["from first", "from second", "from second"]);
}

#[tokio::test]
async fn an_error_before_the_request_stops_it_and_keeps_the_log() {
    let project = Project::new().await;
    let result = project
        .run_one(&format!(
            "< {{%\nclient.test('kept', () => {{}});\nclient.log('kept');\nclient.assert(false, 'not today');\n%}}\n\
             < {{% client.log('never'); %}}\nGET {}\n",
            project.server.url("/")
        ))
        .await;
    assert!(matches!(result.response, Err(HttpError::Script(_))));
    assert_eq!(result.scripts.log, ["kept"]);
    assert_eq!(result.scripts.tests.len(), 1);
    assert!(
        error(&result.scripts).starts_with("not today (test.http, line 4, "),
        "{}",
        error(&result.scripts)
    );
    assert!(project.server.received().is_empty());
}

#[tokio::test]
async fn errors_have_their_place_in_the_request_file() {
    let project = Project::new().await;
    let report = project
        .before("let first = 1;\nlet é = 'ü'; missing.call();")
        .await;
    assert_eq!(
        error(&report),
        "ReferenceError: missing is not defined (test.http, line 3, column 14)"
    );
    assert_eq!(project.marked(&report), "missing");

    let report = project.before("let first = 1;\r\nlet second = ;").await;
    assert!(error(&report).starts_with("SyntaxError: "));
    assert!(
        error(&report).ends_with("(test.http, line 3, column 14)"),
        "{}",
        error(&report)
    );
    assert_eq!(project.marked(&report), ";");

    // On the line of the braces the columns before them count, too.
    let text = format!("GET {}\n\n> {{% missing(); %}}\n", project.server.url("/"));
    let report = project.run_one(&text).await.scripts;
    assert_eq!(
        error(&report),
        "ReferenceError: missing is not defined (test.http, line 3, column 6)"
    );
    assert_eq!(project.marked(&report), "missing");

    project.write("handler.js", "\n\nmissing();\n");
    let text = format!("GET {}\n\n> handler.js\n", project.server.url("/"));
    let report = project.run_one(&text).await.scripts;
    assert_eq!(
        error(&report),
        "ReferenceError: missing is not defined (handler.js, line 3, column 1)"
    );
}

#[tokio::test]
async fn places_come_from_the_text_in_the_editor() {
    let project = Project::new().await;
    let mut request = project.request("saved");
    request.text = Some(format!(
        "\n\n< {{%\nmissing();\n%}}\nGET {}\n",
        project.server.url("/")
    ));
    let report = project.session.run(request, &NoInteraction).await.unwrap();
    assert!(
        error(&report.results[0].scripts).ends_with("(test.http, line 4, column 1)"),
        "{}",
        error(&report.results[0].scripts)
    );
}

#[tokio::test]
async fn an_error_that_nobody_waits_for_is_shown() {
    let project = Project::new().await;
    for (script, expected) in [
        (
            "(async () => { throw new Error('lost'); })();",
            "lost (test.http, line 2,",
        ),
        (
            "setTimeout(() => { throw new Error('late'); }, 1);",
            "late (test.http, line 2,",
        ),
        (
            "queueMicrotask(() => { throw new Error('job'); });",
            "job (test.http, line 2,",
        ),
        ("throw 'only text';", "only text"),
        ("throw { code: 5 };", "{\n  \"code\": 5\n}"),
    ] {
        let report = project.before(script).await;
        assert!(
            error(&report).starts_with(expected),
            "{script}: {}",
            error(&report)
        );
        assert!(report.error_place.is_some());
    }
    let report = project
        .before("const later = Promise.reject(new Error('caught')); await sleep(5); try { await later; } catch {}")
        .await;
    assert_eq!(report.error, None);
}

#[tokio::test]
async fn a_list_sends_one_request_for_each_element() {
    let project = Project::new().await;
    let report = project
        .run(&format!(
            "< {{%\nrequest.variables.set(\"clients\", [{{id: 1, name: \"George\"}}, {{id: 2, name: \"John\"}}]);\n%}}\n\
             POST {}\nContent-Type: application/json\n\n\
             {{\"id\": {{{{$.clients..id}}}}, \"name\": \"{{{{$.clients..name}}}}\"}}\n\n\
             > {{%\nconst current = request.variables.get(\"clients\")[request.iteration()];\n\
             client.log(request.iteration(), current.name, request.templateValue(0), request.templateValue(1));\n%}}\n",
            project.server.url("/clients")
        ))
        .await;
    assert_eq!(report.results.len(), 2);
    assert_eq!(report.results[0].scripts.log, ["0 George 1 George"]);
    assert_eq!(report.results[1].scripts.log, ["1 John 2 John"]);
    assert_eq!(project.server.paths(), ["/clients", "/clients"]);
}

#[tokio::test]
async fn a_script_without_declarations_runs_like_in_a_browser() {
    let project = Project::new().await;
    let report = project
        .before("count = 1; var response = 2; with ({ count: 5 }) { client.log(count, response, this === globalThis); }")
        .await;
    assert_eq!(super::log(&report), ["5 2 true"]);
}
