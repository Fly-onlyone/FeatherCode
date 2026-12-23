use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::server::{Reply, Server, ok, reply};
use super::{Answers, Project, body_text, settings};
use crate::{
    Globals, HttpError, NoInteraction, ScriptEngine, ScriptOutcome, ScriptPhase, ScriptRun,
    Selection, TestResult, VariableSource, environment_names,
};

/// Answers with the path, so that a test sees the values in it.
async fn start_echo() -> Server {
    Server::start(|received| ok(received.path())).await
}

#[tokio::test]
async fn a_project_without_trust_sends_nothing() {
    let server = start_echo().await;
    let project = Project::new();
    project.write("test.http", format!("GET {}\n", server.url("/")));
    let mut request = project.request("test.http");
    request.is_trusted = false;
    for error in [
        project
            .session
            .run(request.clone(), &NoInteraction)
            .await
            .unwrap_err(),
        project.session.to_curl(request.clone()).unwrap_err(),
        project
            .session
            .acquire_token(request, "id", crate::TokenKind::Access, &NoInteraction)
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(error, HttpError::NotTrusted), "{error}");
    }
    assert!(server.received().is_empty());
    assert!(project.history().is_empty());
}

#[tokio::test]
async fn the_environment_comes_from_the_nearest_files() {
    let server = start_echo().await;
    let mut project = Project::new();
    project.environment = Some("dev".to_string());
    project.write(
        "http-client.env.json",
        r#"{
            // comments are fine
            "$shared": {"shared": "s", "both": "shared"},
            "dev": {"base": "root", "both": "public", "object": {"a": 1, "b": 2}, "host.name": "dots", "url": "{{base}}-{{key}}"},
            "prod": {}
        }"#,
    );
    project.write(
        "http-client.private.env.json",
        r#"{"dev": {"key": "wrong"}, "local": {}}"#,
    );
    project.write(
        "a/http-client.private.env.json",
        "\u{feff}{\"dev\": {\"key\": \"mine\", \"both\": \"private\", \"object\": {\"b\": 3}}}",
    );
    let file = project.write(
        "a/b/test.http",
        format!(
            "GET {}\n",
            server.url(
                "/{{base}}/{{key}}/{{both}}/{{shared}}/{{object.a}}/{{$.object.b}}/{{['host.name']}}/{{url}}"
            )
        ),
    );
    let report = project
        .session
        .run(project.request("a/b/test.http"), &NoInteraction)
        .await
        .unwrap();
    assert!(report.results[0].response.is_ok(), "{report:?}");
    assert_eq!(server.paths(), ["/root/mine/private/s/1/3/dots/root-mine"]);
    assert_eq!(
        environment_names(&file, &project.root()).unwrap(),
        ["dev", "prod", "local"]
    );

    let mut request = project.request("a/b/test.http");
    request.environment = Some("staging".to_string());
    let error = project
        .session
        .run(request, &NoInteraction)
        .await
        .unwrap()
        .results
        .remove(0)
        .response
        .unwrap_err();
    assert!(error.to_string().contains("\"staging\""), "{error}");
}

#[tokio::test]
async fn the_order_of_the_scopes() {
    let server = start_echo().await;
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"a": "environment"}}"#);
    let names = ["a", "b", "c"];
    project.session.set_globals(Globals {
        variables: names[..2]
            .iter()
            .map(|name| (name.to_string(), json!("global")))
            .collect(),
        headers: vec![("X-Everywhere".to_string(), "yes".to_string())],
    });
    let text = format!(
        "### one\n@a = file\n@b = file\n@c = first\nGET {}\n\n###\n@c = second\nGET {}\n###\n@c = third\n",
        server.url("/{{a}}/{{b}}/{{c}}"),
        server.url("/{{c}}")
    );
    project.run(&text).await;
    assert_eq!(server.paths(), ["/environment/global/first", "/second"]);
    assert_eq!(server.received()[0].header("x-everywhere"), Some("yes"));

    project.write("other.http", text);
    project
        .run("import other.http\nrun #one (@a=run, @c=1,2)\n")
        .await;
    assert_eq!(server.paths().split_off(2), ["/run/global/1,2"]);
}

#[tokio::test]
async fn a_missing_variable_is_named_with_its_place() {
    let server = start_echo().await;
    let project = Project::new();
    project.write("body.txt", "x {{in file}} {{gone}}");
    let text = format!(
        "@x = {{{{nested}}}}\nGET {}\n  ?a={{{{one}}}}\nX-A: {{{{$random.nothing}}}} {{{{$env.FEATHER_NO_SUCH}}}}\nX-B: {{{{x}}}}\nX-C: {{{{$random.integer(5, 1)}}}}\n\n< body.txt\n",
        server.url("/")
    );
    let HttpError::Variables(problems) = project.send_error(&text).await else {
        panic!();
    };
    let found: Vec<_> = problems
        .iter()
        .map(|problem| {
            let content = std::fs::read_to_string(&problem.place.path).unwrap();
            assert_eq!(
                &content[problem.place.range.clone()],
                format!("{{{{{}}}}}", problem.expression)
            );
            (
                problem.expression.as_str(),
                problem
                    .place
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    let expected: Vec<_> = [
        ("one", "test.http"),
        ("$random.nothing", "test.http"),
        ("$env.FEATHER_NO_SUCH", "test.http"),
        ("nested", "test.http"),
        ("$random.integer(5, 1)", "test.http"),
        ("in file", "body.txt"),
        ("gone", "body.txt"),
    ]
    .into_iter()
    .map(|(name, file)| (name, file.to_string()))
    .collect();
    assert_eq!(found, expected);
    assert!(server.received().is_empty());

    for (text, part) in [
        (
            "@a = {{b}}\n@b = {{a}}\nGET http://x.test/{{a}}\n",
            "itself",
        ),
        ("GET http://x.test/{{}}\n", "no name"),
        ("GET http://x.test/{{$exampleServer}}\n", "JetBrains"),
        ("GET http://x.test/{{a b}}\n", "can't be read"),
    ] {
        let error = project.send_error(text).await.to_string();
        assert!(error.contains(part), "{error}");
        assert!(error.contains("Nothing was sent"), "{error}");
    }
}

#[tokio::test]
async fn built_in_variables() {
    let server = start_echo().await;
    let project = Project::new();
    project
        .send(&format!(
            "@id = {{{{$uuid}}}}\nGET {}\nX-Same: {{{{id}}}}\nX-Root: {{{{$projectRoot}}}}\nX-History: {{{{$historyFolder}}}}\n",
            server.url(
                "/{{id}}/{{$timestamp}}/{{$isoTimestamp}}/{{$random.integer(5, 6)}}/{{$random.alphabetic(3)}}/{{$random.hexadecimal(8)}}/{{$randomInt}}/{{$random.name.firstName}}"
            )
        ))
        .await;
    let received = &server.received()[0];
    let parts: Vec<_> = received.path().split('/').skip(1).collect();
    assert_eq!(received.header("x-same"), Some(parts[0]));
    assert_eq!(parts[0].len(), 36);
    assert!(parts[1].parse::<u64>().unwrap() > 1_700_000_000);
    assert!(parts[2].contains('T') && parts[2].ends_with('Z'));
    assert_eq!(parts[3], "5");
    assert_eq!(parts[4].len(), 3);
    assert!(parts[5].len() == 8 && u32::from_str_radix(parts[5], 16).is_ok());
    assert!(parts[6].parse::<u32>().unwrap() < 1000);
    assert!(!parts[7].is_empty());
    let root = project.root().to_string_lossy().into_owned();
    assert_eq!(received.header("x-root"), Some(root.as_str()));
    assert!(
        received
            .header("x-history")
            .unwrap()
            .ends_with("httpRequests")
    );
}

#[tokio::test]
async fn a_collection_sends_one_request_for_each_element() {
    let server = start_echo().await;
    let mut project = Project::new();
    project.private_environment(
        r#"{"dev": {"ids": [1, 2, 3], "none": [], "users": [{"name": "Ada", "age": 1}, {"name": "Bob", "age": 2}], "base": "/x"}}"#,
    );
    let report = project
        .run(&format!("GET {}\n", server.url("{{base}}/{{ids}}")))
        .await;
    let iterations: Vec<_> = report
        .results
        .iter()
        .map(|result| result.iteration)
        .collect();
    assert_eq!(iterations, [0, 1, 2]);
    assert_eq!(server.paths(), ["/x/1", "/x/2", "/x/3"]);

    project
        .run(&format!(
            "POST {}\n\n{{\"age\": {{{{$.users..age}}}}, \"user\": {{{{users[1]}}}}}}\n",
            server.url("/{{users[*].name}}")
        ))
        .await;
    let received = server.received();
    assert_eq!(received[3].path(), "/Ada");
    assert_eq!(
        received[3].text(),
        r#"{"age": 1, "user": {"name":"Bob","age":2}}"#
    );
    assert_eq!(received[4].path(), "/Bob");
    assert_eq!(received.len(), 5);

    for (path, part) in [
        ("/{{ids}}/{{users[*].name}}", "same length"),
        ("/{{none}}", "is empty"),
        ("/{{users[?(@.age > 5)].name}}", "finds nothing"),
    ] {
        let error = project
            .send_error(&format!("GET {}\n", server.url(path)))
            .await
            .to_string();
        assert!(error.contains(part), "{error}");
    }
    assert_eq!(server.received().len(), 5);
}

#[tokio::test]
async fn files_run_the_requests_of_other_files() {
    let server = start_echo().await;
    let project = Project::new();
    project.write(
        "shared/all.http",
        format!(
            "@name = default\n@folder = all\n### first\nGET {}\n### second\nGET {}\n",
            server.url("/{{folder}}/first/{{name}}"),
            server.url("/{{folder}}/second/{{name}}")
        ),
    );
    project.write("shared/more.http", "import all.http\nimport ../test.http\n");
    let report = project
        .run(&format!(
            "import shared/more.http\n@me = Ada\nrun #second (@name={{{{me}}}})\n### own\nGET {}\n###\nrun shared/all.http (@name = x)\nrun #first\n",
            server.url("/own")
        ))
        .await;
    assert_eq!(
        server.paths(),
        [
            "/all/second/Ada",
            "/own",
            "/all/first/x",
            "/all/second/x",
            "/all/first/default"
        ]
    );
    assert_eq!(report.results[0].name, "second");
    assert!(report.results[0].file.ends_with("all.http"));

    for (text, part) in [
        ("run #nobody\n", "\"nobody\""),
        ("run missing.http\n", "missing.http"),
        ("run test.http\n", "circle"),
        ("run a.http\n", "circle"),
        ("# nothing here\n", "no request"),
    ] {
        project.write(
            "a.http",
            format!("GET {}\n###\nrun ./x/../test.http\n", server.url("/a")),
        );
        let error = project
            .run_with(text, &NoInteraction)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(part), "{error}");
    }
    assert_eq!(server.received().len(), 5);
}

#[tokio::test]
async fn one_request_can_be_chosen_and_a_failure_can_stop_the_rest() {
    let server = start_echo().await;
    let project = Project::new();
    let text = format!(
        "GET {}\n### two\nGET {{{{missing}}}}\n### three\nGET {}\n",
        server.url("/1"),
        server.url("/3")
    );
    let report = project.run(&text).await;
    assert_eq!(report.results.len(), 3);
    assert!(report.results[1].has_failed());
    assert_eq!(server.paths(), ["/1", "/3"]);

    let mut request = project.request("test.http");
    request.stops_on_failure = true;
    let report = project.session.run(request, &NoInteraction).await.unwrap();
    assert_eq!(report.results.len(), 2);
    assert!(report.is_stopped);

    // The text of the editor counts, not the file.
    let changed = text.replace("/3", "/changed");
    for selection in [
        Selection::Request(2),
        Selection::At(changed.find("### three").unwrap() + 2),
        Selection::At(changed.len() - 1),
    ] {
        let mut request = project.request("test.http");
        request.text = Some(changed.clone());
        request.selection = selection;
        project.session.run(request, &NoInteraction).await.unwrap();
        assert_eq!(server.paths().last().unwrap(), "/changed");
    }
}

#[tokio::test]
async fn a_status_is_not_a_failure() {
    let server = Server::start(|_| reply("404 Not Found", "", "gone")).await;
    let project = Project::new();
    let result = project.run_one(&format!("GET {}\n", server.url("/"))).await;
    assert!(!result.has_failed());
    assert_eq!(result.response.unwrap().status, 404);
}

/// Everything that is private in the test of the history.
const SECRETS: &[&str] = &[
    "hunter2&more",
    "hunter2%26more",
    "aHVudGVyMiZtb3Jl",
    "tok-123456",
    "written-out",
    "bWU6d3JpdHRlbi1vdXQ=",
    "bWU6aHVudGVyMiZtb3Jl",
];

#[tokio::test]
async fn the_history_has_no_secrets() {
    let server = Server::start(|received| {
        let body = format!("{}{}", received.head, received.text());
        reply(
            "200 OK",
            "Content-Type: text/plain\r\nSet-Cookie: plain=1\r\nSet-Cookie: echo=tok-123456\r\n",
            &body,
        )
    })
    .await;
    let mut project = Project::new();
    project.write(
        "http-client.env.json",
        r#"{"dev": {"user": "me", "link": "x-{{token}}"}}"#,
    );
    project.private_environment(r#"{"dev": {"password": "hunter2&more", "token": "tok-123456"}}"#);
    let report = project
        .run(&format!(
            "### one\n# @no-redirect\nPOST {url}\nAuthorization: Basic {{{{user}}}} {{{{password}}}}\nX-Link: {{{{link}}}}\nX-User: {{{{user}}}}\n\n{{\"p\": \"{{{{password}}}}\", \"t\": \"tok-123456\"}}\n\
             ### two\nGET {plain}\nAuthorization: Basic me written-out\n\
             ### three\nGET {plain}\nAuthorization: Bearer {{{{token}}}}\n",
            url = server.url("/a?key={{token}}&q={{password}}"),
            plain = server.url("/b"),
        ))
        .await;
    for result in &report.results {
        assert!(result.response.is_ok(), "{result:?}");
        assert!(result.history_file.as_ref().unwrap().is_file());
    }
    // It was really sent.
    let first = &server.received()[0];
    assert_eq!(first.path(), "/a?key=tok-123456&q=hunter2%26more");
    assert_eq!(first.header("x-link"), Some("x-tok-123456"));

    let history = project.history();
    assert_eq!(history.len(), 5);
    for (name, content) in &history {
        let content = String::from_utf8(content.clone()).unwrap();
        for secret in SECRETS {
            assert!(!content.contains(secret), "{name} has {secret}:\n{content}");
        }
    }
    let log = project.log();
    let entries: Vec<_> = log.split("\n\n###\n\n").collect();
    assert_eq!(entries.len(), 4);
    assert!(entries[0].contains("Authorization: Bearer {{token}}\n"));
    assert!(entries[1].contains("Authorization: Basic ***\n"));
    let expected = format!(
        "# @no-redirect\nPOST {}\nAuthorization: Basic ***\nX-Link: {{{{link}}}}\nX-User: me\n\n{{\"p\": \"{{{{password}}}}\", \"t\": \"***\"}}\n\n<> ",
        server.url("/a?key={{token}}&q={{password}}")
    );
    assert!(entries[2].starts_with(&expected), "{}", entries[2]);

    // The cookie with the secret is not on the disk, and still sent.
    let last = project.send(&format!("GET {}\n", server.url("/c"))).await;
    assert!(body_text(&last).await.contains("echo=tok-123456"));
}

#[tokio::test]
async fn cookies_are_masked_in_the_history() {
    let server = Server::start(|received| {
        reply(
            "200 OK",
            "Content-Type: text/plain\r\nSet-Cookie: session=abcdef123456; Path=/\r\n",
            &format!("{}new: abcdef123456", received.head),
        )
    })
    .await;
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"theme": "solarized-dark"}}"#);
    project
        .send(&format!(
            "GET {}\nCookie: own=written-by-hand; theme={{{{theme}}}}\n",
            server.url("/")
        ))
        .await;

    let history = project.history();
    for (name, content) in history
        .iter()
        .filter(|(name, _)| name != crate::COOKIES_FILE)
    {
        let content = String::from_utf8_lossy(content);
        for cookie in ["written-by-hand", "abcdef123456"] {
            assert!(!content.contains(cookie), "{name} has {cookie}:\n{content}");
        }
    }
    assert!(
        project.log().contains("Cookie: own=***; theme={{theme}}\n"),
        "{}",
        project.log()
    );
    // It was really sent, and the cookie is kept for the next request.
    assert!(
        server.received()[0]
            .header("cookie")
            .is_some_and(|cookie| cookie.contains("own=written-by-hand"))
    );
    assert!(
        history
            .iter()
            .any(|(name, content)| name == crate::COOKIES_FILE
                && String::from_utf8_lossy(content).contains("abcdef123456"))
    );
}

#[tokio::test]
async fn a_request_can_stay_out_of_the_history() {
    let server = start_echo().await;
    let project = Project::new();
    let result = project
        .run_one(&format!("# @no-log\nGET {}\n", server.url("/")))
        .await;
    assert!(result.response.is_ok());
    assert_eq!(result.history_file, None);
    assert!(project.history().is_empty());
}

#[tokio::test]
async fn a_request_from_the_history_can_be_sent_again() {
    let server = start_echo().await;
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"key": "tok-123456"}}"#);
    project.write("data.txt", "from a file");
    project
        .run(&format!(
            "POST {}\nX-Key: {{{{key}}}}\n\n< data.txt\n",
            server.url("/again")
        ))
        .await;
    let mut request = project.request(".idea/httpRequests/http-requests-log.http");
    request.selection = Selection::Request(0);
    let report = project.session.run(request, &NoInteraction).await.unwrap();
    assert!(report.results[0].response.is_ok(), "{report:?}");
    let received = server.received();
    assert_eq!(received[0].head, received[1].head);
    assert_eq!(received[1].text(), "from a file");
}

#[tokio::test]
async fn cookies_are_kept_in_the_file() {
    let server = Server::start(|received| {
        reply(
            "200 OK",
            &format!(
                "Set-Cookie: session={}; Path=/\r\n",
                received.path().trim_start_matches('/')
            ),
            "",
        )
    })
    .await;
    let project = Project::new();
    let path = crate::history_folder(&project.root()).join(crate::COOKIES_FILE);
    project
        .send(&format!("# @no-cookie-jar\nGET {}\n", server.url("/0")))
        .await;
    assert!(!path.exists());
    project.send(&format!("GET {}\n", server.url("/1"))).await;
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# domain\tpath\tname\tvalue\tdate\n127.0.0.1\t/\tsession\t1\t-1\n"
    );
    project
        .send(&format!(
            "GET {}\nCookie: own=x; other=y\n",
            server.url("/2")
        ))
        .await;
    assert_eq!(
        server.received()[2].header("cookie"),
        Some("own=x; other=y; session=1")
    );
    project
        .send(&format!("GET {}\nCookie: session=mine\n", server.url("/3")))
        .await;
    assert_eq!(server.received()[3].header("cookie"), Some("session=mine"));

    // What the user writes into the file counts at once.
    std::fs::write(&path, "127.0.0.1\t/\tedited\tyes\t-1\n").unwrap();
    project
        .send(&format!("# @no-cookie-jar\nGET {}\n", server.url("/4")))
        .await;
    assert_eq!(server.received()[4].header("cookie"), Some("edited=yes"));
}

#[tokio::test]
async fn the_response_goes_to_a_file() {
    let server = start_echo().await;
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"name": "out"}}"#);
    let url = server.url("/x");
    for expected in ["out.txt", "out-1.txt", "out-2.txt"] {
        let result = project
            .run_one(&format!("GET {url}\n\n>> results/{{{{name}}}}.txt\n"))
            .await;
        let file = result.output_file.unwrap();
        assert!(file.ends_with(expected), "{}", file.display());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "/x");
    }
    project.write("results/out.txt", "a longer text than before");
    project
        .run_one(&format!(
            "GET {url}\n\n>>! {{{{$projectRoot}}}}/results/out.txt\n"
        ))
        .await;
    assert_eq!(
        std::fs::read_to_string(project.root().join("results/out.txt")).unwrap(),
        "/x"
    );
    let result = project
        .run_one(&format!(
            "GET {url}\n\n>> {{{{$historyFolder}}}}/kept.txt\n"
        ))
        .await;
    assert!(result.output_file.unwrap().is_file());

    let outside = project.directory.path().join("outside.txt");
    let count = server.received().len();
    std::fs::create_dir_all(project.root().join(".git/hooks")).unwrap();
    for path in [
        "../outside.txt".to_string(),
        outside.to_string_lossy().into_owned(),
        ".git/hooks/pre-commit".to_string(),
        ".GIT/config".to_string(),
    ] {
        let error = project
            .send_error(&format!("GET {url}\n\n>> {path}\n"))
            .await;
        assert!(matches!(error, HttpError::WriteNotAllowed(_)), "{error}");
    }
    assert_eq!(server.received().len(), count);
    let answers = Answers {
        allows_write: true,
        ..Answers::default()
    };
    project
        .run_with(&format!("GET {url}\n\n>> ../outside.txt\n"), &answers)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "/x");
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_does_not_lead_out_of_the_project() {
    let server = start_echo().await;
    let project = Project::new();
    let outside = project.directory.path().join("elsewhere");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, project.root().join("link")).unwrap();
    std::os::unix::fs::symlink(
        project.directory.path().join("new.txt"),
        project.root().join("dangling.txt"),
    )
    .unwrap();
    for path in ["link/file.txt", "dangling.txt"] {
        let error = project
            .send_error(&format!("GET {}\n\n>>! {path}\n", server.url("/")))
            .await;
        assert!(matches!(error, HttpError::WriteNotAllowed(_)), "{error}");
    }
}

#[tokio::test]
async fn scripts_without_an_engine() {
    let server = start_echo().await;
    let project = Project::new();
    let error = project
        .send_error(&format!("< {{% x() %}}\nGET {}\n", server.url("/")))
        .await;
    assert!(matches!(error, HttpError::ScriptsNotAvailable), "{error}");
    assert!(error.to_string().contains("Scripts are not available"));
    assert!(server.received().is_empty());

    let result = project
        .run_one(&format!("GET {}\n\n> {{% x() %}}\n", server.url("/")))
        .await;
    assert!(result.response.is_ok());
    assert!(result.scripts.is_unavailable);
    assert!(result.notes[0].contains("Scripts are not available"));
}

/// Stands in for the real engine: each line of a script is one command.
#[derive(Default)]
struct LineEngine {
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl ScriptEngine for LineEngine {
    async fn run(&self, run: ScriptRun) -> Result<ScriptOutcome, HttpError> {
        let mut scopes = run.scopes.clone();
        let mut outcome = ScriptOutcome::default();
        let code = run
            .common
            .iter()
            .chain(&run.scripts)
            .map(|script| script.code.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for line in code.lines() {
            let words: Vec<_> = line.split_whitespace().collect();
            match words.as_slice() {
                ["variable", name, value] => {
                    scopes
                        .request
                        .insert(name.to_string(), serde_json::from_str(value).unwrap());
                }
                ["global", name, value] => {
                    scopes
                        .globals
                        .variables
                        .insert(name.to_string(), Value::from(*value));
                }
                ["see", "url"] => self.seen.lock().push(format!(
                    "{:?} {} {:?} {:?}",
                    run.phase,
                    run.request.url.raw,
                    run.substitute(&run.request.url.raw, &scopes),
                    run.request.url.substituted
                )),
                ["see", "templates"] => self.seen.lock().push(format!(
                    "{} {}",
                    run.request.iteration,
                    Value::from(run.request.template_values.clone())
                )),
                ["see", "file", name] => self
                    .seen
                    .lock()
                    .push(format!("{:?}", run.file_variable(name, &scopes))),
                ["see", "status"] => self.seen.lock().push(
                    run.response
                        .as_ref()
                        .map(|response| response.status.to_string())
                        .unwrap_or_default(),
                ),
                ["test", name] => outcome.tests.push(TestResult {
                    name: name.to_string(),
                    failure: (*name == "bad").then(|| "it is bad".to_string()),
                }),
                ["log", text] => outcome.log.push(text.to_string()),
                ["exit"] => {
                    outcome.has_exited = true;
                    break;
                }
                ["fail"] => outcome.error = Some("broken".to_string()),
                _ => {}
            }
        }
        assert_eq!(
            run.phase == ScriptPhase::AfterResponse,
            run.response.is_some()
        );
        outcome.globals = scopes.globals;
        outcome.request_variables = scopes.request;
        Ok(outcome)
    }
}

#[tokio::test]
async fn scripts_change_variables_and_report_tests() {
    let server = start_echo().await;
    let engine = Arc::new(LineEngine::default());
    let project = Project::with(settings(), Some(engine.clone()));
    project.write("after.txt", "global token from-response\ntest good\n");
    let url = server.url("/{{id}}/{{$uuid}}");
    let report = project
        .run(&format!(
            "={{%\nlog common\n%}}\n@me = Ada\n###\n< {{%\nvariable id [7,8]\nsee url\nsee file me\n%}}\nGET {url}\n\n\
             > {{%\nsee status\nsee templates\nexit\nlog never\n%}}\n> after.txt\n\
             ### next\nGET {next}\n\n> {{%\ntest bad\n%}}\n\
             ### broken\n< {{% fail %}}\nGET {next}\n",
            next = server.url("/{{token}}")
        ))
        .await;
    assert_eq!(report.results.len(), 4);
    let paths = server.paths();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].starts_with("/7/") && paths[1].starts_with("/8/"));
    let seen = engine.seen.lock().clone();
    let raw = &url;
    assert!(
        seen[0].starts_with(&format!("BeforeRequest {raw} Some(\"{}", server.url("/7/"))),
        "{}",
        seen[0]
    );
    assert!(seen[0].ends_with("\") None"), "{}", seen[0]);
    assert_eq!(seen[1], "Some(\"Ada\")");
    assert_eq!(seen[2], "200 OK");
    let sent = paths[0].trim_start_matches("/7/");
    assert_eq!(seen[3], format!("0 [7,\"{sent}\"]"));
    assert!(seen[5].starts_with("1 [8,"));

    // The first script ended itself, so the token was never set.
    assert!(matches!(
        report.results[2].response,
        Err(HttpError::Variables(_))
    ));
    assert_eq!(report.results[0].scripts.log, ["common", "common"]);
}

#[tokio::test]
async fn a_global_variable_reaches_the_next_request() {
    let server = start_echo().await;
    let engine = Arc::new(LineEngine::default());
    let project = Project::with(settings(), Some(engine));
    let report = project
        .run(&format!(
            "GET {}\n\n> {{%\nglobal token {{{{$env.PATH}}}}\ntest good\ntest bad\nlog done\n%}}\n\
             ### next\n< {{%\nvariable token \"other\"\n%}}\nPOST {}\n\n{{{{token}}}}\n\
             ### broken\n< {{%\nfail\n%}}\nGET {}\n",
            server.url("/1"),
            server.url("/2"),
            server.url("/3")
        ))
        .await;
    let first = &report.results[0];
    assert!(first.response.is_ok());
    assert!(first.has_failed());
    assert_eq!(first.scripts.log, ["done"]);
    assert_eq!(first.scripts.tests.len(), 2);
    // A value that came from a server is not looked through for more variables.
    assert_eq!(server.received()[1].text(), "{{$env.PATH}}");
    assert!(matches!(
        report.results[2].response,
        Err(HttpError::Script(_))
    ));
    assert_eq!(server.paths(), ["/1", "/2"]);
    assert_eq!(
        project.session.globals().variables.get("token"),
        Some(&json!("{{$env.PATH}}"))
    );
}

#[tokio::test]
async fn copies_a_request_as_curl_and_back() {
    let server = Server::start(|_| Reply::from(ok(""))).await;
    let mut project = Project::new();
    project.private_environment(r#"{"dev": {"key": "it's"}}"#);
    project.write(
        "test.http",
        format!(
            "PUT {}\nX-Key: {{{{key}}}}\nAuthorization: Bearer {{{{$auth.token(\"id\")}}}}\nContent-Type: application/json\n\n{{\n  \"a\": 1\n}}\n",
            server.url("/a?b=c d")
        ),
    );
    let command = project
        .session
        .to_curl(project.request("test.http"))
        .unwrap();
    assert_eq!(
        command,
        format!(
            "curl -X PUT \\\n  '{}' \\\n  -L \\\n  -H 'x-key: it'\\''s' \\\n  -H 'authorization: Bearer {{{{$auth.token(\"id\")}}}}' \\\n  -H 'content-type: application/json' \\\n  --data-raw '{{\n  \"a\": 1\n}}'",
            server.url("/a?b=c%20d")
        )
    );
    assert!(server.received().is_empty());

    let converted = crate::curl_to_request(&command).unwrap();
    assert_eq!(
        converted.request,
        format!(
            "PUT {}\nx-key: it's\nauthorization: Bearer {{{{$auth.token(\"id\")}}}}\ncontent-type: application/json\n\n{{\n  \"a\": 1\n}}\n",
            server.url("/a?b=c%20d")
        )
    );
    assert!(converted.notes.is_empty(), "{:?}", converted.notes);
}

#[tokio::test]
async fn an_editor_learns_about_the_variables_without_sending() {
    let mut project = Project::new();
    project.write(
        "http-client.env.json",
        r#"{"$shared": {"all": 1}, "dev": {"host": "example.test", "auth": "Bearer {{token}}"}}"#,
    );
    project.private_environment(r#"{"dev": {"token": "top-secret"}}"#);
    let text = "@local = {{host}}/x\nGET {{local}}/{{gone}}\nX: {{token}} {{gone}}\n\n{{fromScript}}\n\n\
                > {% client.global.set('fromScript', 1) %}\n###\nrun #1 (@a={{missing}})\n";
    let mut run = project.request("test.http");
    run.text = Some(text.to_string());

    let inspection = project.session.inspect(&run).unwrap();
    let problems: Vec<_> = inspection
        .problems
        .iter()
        .map(|problem| &text[problem.place.range.clone()])
        .collect();
    assert_eq!(problems, ["{{gone}}", "{{gone}}", "{{missing}}"]);
    let variables: Vec<_> = inspection
        .variables
        .iter()
        .map(|variable| (variable.name.as_str(), variable.value.as_deref()))
        .collect();
    assert_eq!(
        variables,
        [
            ("all", Some("1")),
            ("host", Some("example.test")),
            ("auth", Some("Bearer {{token}}")),
            ("token", None),
            ("local", Some("{{host}}/x")),
        ]
    );

    let describe = |expression: &str| {
        project
            .session
            .describe_variable(&run, 25, expression)
            .unwrap()
    };
    let local = describe("local");
    assert_eq!(local.value.as_deref(), Some("example.test/x"));
    assert_eq!(local.source, Some(VariableSource::File(0..19)));
    for private in ["token", "auth"] {
        let described = describe(private);
        assert_eq!(described.value, None, "{described:?}");
        assert_eq!(described.problem, None);
        assert!(!format!("{described:?}").contains("top-secret"));
    }
    let gone = describe("gone.deeper");
    assert_eq!(gone.name, "gone");
    assert!(gone.problem.is_some());
    assert_eq!(describe("$uuid").source, Some(VariableSource::Dynamic));

    run.is_trusted = false;
    assert!(matches!(
        project.session.inspect(&run),
        Err(HttpError::NotTrusted)
    ));
}
