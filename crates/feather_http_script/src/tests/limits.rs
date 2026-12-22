use std::sync::Arc;
use std::time::{Duration, Instant};

use feather_http::NoInteraction;
use pretty_assertions::assert_eq;

use super::{Project, error, log};
use crate::ScriptLimits;
use crate::clock::{Clock, StopReason};

fn short_limits() -> ScriptLimits {
    ScriptLimits {
        running: Duration::from_millis(500),
        waiting: Duration::from_millis(200),
        ..ScriptLimits::default()
    }
}

#[tokio::test]
async fn an_endless_loop_is_stopped() {
    let project = Project::with(short_limits()).await;
    for script in [
        "client.global.set('kept', 1);\nclient.log('before');\nfor (;;) {}",
        "client.global.set('kept', 1);\nclient.log('before');\ntry { for (;;) {} } catch { client.log('caught'); }",
        "client.global.set('kept', 1);\nclient.log('before');\nconst again = () => queueMicrotask(again); again();",
        "client.global.set('kept', 1);\nclient.log('before');\nawait sleep(1); while (true) {}",
        "client.global.set('kept', 1);\nclient.log('before');\nsetTimeout(() => { for (;;) {} }, 1);",
    ] {
        let report = project.before(script).await;
        assert!(
            error(&report).starts_with("The script ran longer than 500 ms and was stopped"),
            "{script}: {}",
            error(&report)
        );
        assert_eq!(report.log, ["before"], "{script}");
        assert!(project.session.globals().variables.contains_key("kept"));
    }

    let report = project.before("let a = 1;\n  for (;;) {}").await;
    assert!(
        error(&report).contains("(test.http, line 3, "),
        "{}",
        error(&report)
    );
}

#[tokio::test]
async fn a_test_that_never_ends_is_a_failure() {
    let project = Project::with(short_limits()).await;
    let report = project
        .before("client.test('good', () => {}); client.test('endless', () => { for (;;) {} }); client.test('last', () => {});")
        .await;
    assert_eq!(report.tests.len(), 2);
    assert_eq!(report.tests[0].failure, None);
    let failure = report.tests[1].failure.as_deref().unwrap();
    assert!(failure.contains("ran longer than 500 ms"), "{failure}");
    assert!(report.error.is_some());
}

#[tokio::test]
async fn a_slow_regular_expression_is_stopped() {
    let project = Project::with(short_limits()).await;
    for script in [
        r#"/^(a+)+$/.test("a".repeat(50) + "b")"#,
        r#""a".repeat(50).replace(/(a*)*b/, "")"#,
        r#"new RegExp("(x+x+)+y").exec("x".repeat(60))"#,
    ] {
        let report = project.before(script).await;
        assert!(
            error(&report).starts_with("The script ran longer than 500 ms"),
            "{script}: {}",
            error(&report)
        );
    }
}

#[tokio::test]
async fn waiting_has_its_own_limit() {
    let project = Project::with(short_limits()).await;
    let started = Instant::now();
    let report = project
        .before("client.log('start'); await sleep(100); client.log('go on'); await sleep(1e12);")
        .await;
    assert_eq!(report.log, ["start", "go on"]);
    assert!(
        error(&report).starts_with("The script waited longer than 200 ms"),
        "{}",
        error(&report)
    );
    assert!(started.elapsed() < Duration::from_secs(20));

    let report = project.before("await new Promise(() => {});").await;
    assert_eq!(
        error(&report),
        "The script waits for something that never happens"
    );
}

#[tokio::test]
async fn too_much_memory_ends_the_script() {
    let limits = ScriptLimits {
        memory: 16 * 1024 * 1024,
        ..ScriptLimits::default()
    };
    let project = Project::with(limits).await;
    for script in [
        "const list = []; for (;;) list.push(new Array(1000).fill(1));",
        "const list = []; for (;;) list.push({ a: list.length });",
        "new Uint8Array(1 << 28);",
        "async function f() { await 1; const list = []; for (;;) list.push({}); } await f();",
        "const map = new Map(); for (let i = 0; ; i++) map.set(i, { i });",
    ] {
        let report = project.before(script).await;
        assert!(
            error(&report).contains("16 MB of memory"),
            "{script}: {}",
            error(&report)
        );
    }
    // The next script has a new engine.
    let report = project
        .before("client.log(new Array(1000).fill(1).length);")
        .await;
    assert_eq!(log(&report), ["1000"]);
}

#[tokio::test]
async fn deep_recursion_ends_the_script() {
    let project = Project::new().await;
    for script in [
        "function f() { f(); }\nf();",
        "const f = async () => { await f(); }; await f();",
        "const o = { toString() { return `${o}`; } }; String(o);",
        "JSON.parse('['.repeat(1e6));",
        "let list = []; for (let i = 0; i < 1e5; i++) list = [list]; JSON.stringify(list);",
    ] {
        let report = project.before(script).await;
        assert_eq!(
            error(&report).split(" (test.http").next(),
            Some("The functions of the script call each other too deeply"),
            "{script}"
        );
    }
    // A script may catch it, as in every other engine.
    let report = project
        .before("function f() { f(); }\ntry { f(); } catch (error) { client.log(error.name); }")
        .await;
    assert_eq!(log(&report), ["RangeError"]);
}

#[tokio::test]
async fn deep_json_of_a_server_ends_nothing_but_the_script() {
    let project = Project::new().await;
    let body = "[".repeat(200_000) + &"]".repeat(200_000);
    let report = project
        .after(
            "application/json",
            &body,
            "client.log(response.body.length);",
        )
        .await;
    assert!(report.error.is_some());

    let body = "[".repeat(300) + &"]".repeat(300);
    let report = project
        .after(
            "application/json",
            &body,
            "client.log(response.body.length); client.global.set('a', response.body);",
        )
        .await;
    assert_eq!(report.log, ["1"]);
    assert!(error(&report).starts_with("The value is nested too deeply"));
}

#[tokio::test]
async fn the_log_and_the_variables_have_a_limit() {
    let project = Project::new().await;
    let report = project
        .before(
            "const line = 'x'.repeat(1024 * 1024); for (let i = 0; i < 10; i++) client.log(line);",
        )
        .await;
    assert_eq!(log(&report).len(), 5);
    assert!(report.log[4].starts_with("The log is longer than 4 MB"));

    let report = project
        .before(
            "const text = 'x'.repeat(10 * 1024 * 1024);\n\
             for (let i = 0; i < 20; i++) client.global.set('same', text);\n\
             client.log('replacing is fine');\n\
             for (let i = 0; i < 20; i++) client.global.set('a' + i, text);",
        )
        .await;
    assert_eq!(report.log, ["replacing is fine"]);
    assert!(error(&report).starts_with("The variables of a script can hold up to 64 MB"));
}

#[tokio::test]
async fn reads_large_and_binary_bodies() {
    let project = Project::with(ScriptLimits {
        body: 12 * 1024 * 1024,
        ..ScriptLimits::default()
    })
    .await;
    // Larger than what the session keeps in memory.
    let report = project
        .after(
            "text/plain",
            vec![b'x'; 10 * 1024 * 1024],
            "client.log(response.body.length, crypto.sha256().updateWithText(response.body).digest().toHex().length);",
        )
        .await;
    assert_eq!(log(&report), ["10485760 64"]);

    let report = project
        .after(
            "text/plain",
            vec![b'x'; 13 * 1024 * 1024],
            "client.log(response.status);\nresponse.body;",
        )
        .await;
    assert_eq!(report.log, ["201"]);
    assert!(
        error(&report).starts_with("The response body has 13 MB. A script can read up to 12 MB"),
        "{}",
        error(&report)
    );

    let report = project
        .after(
            "application/octet-stream",
            [0u8, 159, 146, 150, 255, 65],
            "client.log(typeof response.body, response.body.length, response.body.endsWith('A'));",
        )
        .await;
    assert_eq!(log(&report), ["string 6 true"]);
}

#[tokio::test]
async fn dropping_the_run_ends_the_script() {
    let project = Project::new().await;
    for script in ["for (;;) {}", "await sleep(1e6);"] {
        let text = format!("< {{%\n{script}\n%}}\nGET {}\n", project.server.url("/"));
        let run = project.session.run(project.request(&text), &NoInteraction);
        let started = Instant::now();
        tokio::time::timeout(Duration::from_millis(200), run)
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(project.server.received().is_empty());
    }
    // The session still works.
    let report = project.before("client.log('next');").await;
    assert_eq!(log(&report), ["next"]);
}

#[test]
fn cancelling_ends_a_wait() {
    let clock = Arc::new(Clock::new(Duration::from_secs(60), Duration::from_secs(60)));
    let thread = std::thread::spawn({
        let clock = clock.clone();
        move || clock.wait(Duration::from_secs(60))
    });
    let started = Instant::now();
    clock.cancel();
    thread.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(clock.stop_reason(), Some(StopReason::Cancelled));
}

#[tokio::test]
async fn a_script_does_not_block_the_runtime() {
    let limits = ScriptLimits {
        running: Duration::from_secs(2),
        ..ScriptLimits::default()
    };
    let project = Project::with(limits).await;
    let started = Instant::now();
    let timer = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        started.elapsed()
    };
    // The test runs on one thread, so the timer is late when the script keeps it busy.
    let (report, elapsed) = tokio::join!(project.before("for (;;) {}"), timer);
    assert!(report.error.is_some());
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
}
