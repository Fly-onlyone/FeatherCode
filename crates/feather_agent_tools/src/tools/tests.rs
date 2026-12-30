use super::*;
use crate::{
    TOOLS_WITHOUT_QUESTION,
    test_support::{Fixture, finish, parse},
};
use gpui::{Task, TestAppContext};
use project::trusted_worktrees;
use serde_json::Value;
use util::path;

fn run<T: McpServerTool + 'static>(
    tool: T,
    input: Value,
    cx: &mut TestAppContext,
) -> Task<Result<ToolResponse<T::Output>>> {
    let input = serde_json::from_value(input).unwrap();
    cx.spawn(async move |mut cx| tool.run(input, &mut cx).await)
}

#[gpui::test]
async fn every_tool_refuses_an_untrusted_project(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    cx.update(|cx| trusted_worktrees::init(Default::default(), cx));
    let (_project, session) = fixture.rust_project(cx).await;
    let before = fixture.disk_text(path!("/project/main.rs"));
    let file = path!("/project/main.rs");
    let symbol = json!({ "file": file, "line": 1, "symbol": "main" });
    let rename = json!({ "file": file, "line": 1, "symbol": "main", "new_name": "start" });
    let calls = [
        run(
            GetFileProblems(session.clone()),
            json!({ "files": [file] }),
            cx,
        ),
        run(
            ReformatFile(session.clone()),
            json!({ "files": [file] }),
            cx,
        ),
        run(RenameRefactoring(session.clone()), rename, cx),
        run(
            SearchSymbol(session.clone()),
            json!({ "query": "main", "file": file }),
            cx,
        ),
        run(GetSymbolInfo(session.clone()), symbol, cx),
        run(
            GetRunConfigurations(session.clone()),
            json!({ "folder": path!("/project") }),
            cx,
        ),
        run(
            KeepSessionRunning(session.clone()),
            json!({ "reason": "waits", "minutes": 5 }),
            cx,
        ),
        run(ReleaseSession(session), json!({}), cx),
    ];
    for call in calls {
        let answer = parse(finish(call, cx).await);
        assert_eq!(answer, Err(routing::NOT_TRUSTED.to_string()));
    }
    assert_eq!(fixture.keeper.kept.take(), None);
    assert_eq!(fixture.disk_text(file), before);
}

#[gpui::test]
async fn a_session_is_kept_and_released(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (_project, session) = fixture.rust_project(cx).await;
    let call = run(
        KeepSessionRunning(session.clone()),
        json!({ "reason": " waits for\nthe \u{202e}director\u{7}  ", "minutes": 90 }),
        cx,
    );
    let answer = parse(finish(call, cx).await).unwrap();
    let (reason, until) = fixture.keeper.kept.borrow().clone().unwrap();
    assert_eq!(reason, "waits for the director");
    let minutes = (until - Local::now()).num_minutes();
    assert!((88..=90).contains(&minutes), "{minutes}");
    assert_eq!(
        answer["kept_until"],
        until.format("%Y-%m-%d %H:%M").to_string()
    );

    for was_kept in [true, false] {
        let call = run(ReleaseSession(session.clone()), json!({}), cx);
        let answer = parse(finish(call, cx).await).unwrap();
        assert_eq!(answer["was_kept"], was_kept);
        assert_eq!(answer["is_kept_by_user"], false);
    }
}

#[gpui::test]
async fn the_limits_of_keeping_a_session_hold(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (_project, session) = fixture.rust_project(cx).await;
    for (reason, minutes, error) in [
        (" \n\t".to_string(), 5, "`reason` is empty"),
        ("a".repeat(201), 5, "`reason` has 201 characters"),
        ("waits".to_string(), 0, "between 1 and 1440"),
        ("waits".to_string(), 1441, "between 1 and 1440"),
    ] {
        let call = run(
            KeepSessionRunning(session.clone()),
            json!({ "reason": reason, "minutes": minutes }),
            cx,
        );
        let answer = parse(finish(call, cx).await).unwrap_err();
        assert!(answer.contains(error), "{answer}");
        assert_eq!(*fixture.keeper.kept.borrow(), None);
    }
    for (reason, minutes) in [("ä".repeat(200), 1), ("waits".to_string(), 1440)] {
        let call = run(
            KeepSessionRunning(session.clone()),
            json!({ "reason": reason, "minutes": minutes }),
            cx,
        );
        parse(finish(call, cx).await).unwrap();
    }
}

#[gpui::test]
async fn the_number_of_files_is_limited(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (_project, session) = fixture.rust_project(cx).await;
    for count in [0, 51] {
        let files = vec![path!("/project/main.rs"); count];
        let calls = [
            run(
                GetFileProblems(session.clone()),
                json!({ "files": files }),
                cx,
            ),
            run(ReformatFile(session.clone()), json!({ "files": files }), cx),
        ];
        for call in calls {
            let answer = parse(finish(call, cx).await).unwrap_err();
            assert_eq!(answer, "Give 1 to 50 files in one call.");
        }
    }
}

#[test]
fn only_tools_that_change_no_file_run_without_a_question() {
    fn describe<T: McpServerTool>(tool: &T, tools: &mut Vec<(&'static str, bool)>) {
        let schema = schemars::schema_for!(T::Input);
        let description = schema.get("description").and_then(Value::as_str);
        assert!(description.is_some_and(|text| !text.is_empty()));
        let annotations = tool.annotations();
        tools.push((T::NAME, annotations.destructive_hint == Some(true)));
    }

    let session = ToolSession {
        project: gpui::WeakEntity::new_invalid(),
        keeper: std::rc::Rc::new(crate::test_support::TestKeeper::default()),
    };
    let mut tools = Vec::new();
    describe(&GetFileProblems(session.clone()), &mut tools);
    describe(&ReformatFile(session.clone()), &mut tools);
    describe(&RenameRefactoring(session.clone()), &mut tools);
    describe(&SearchSymbol(session.clone()), &mut tools);
    describe(&GetSymbolInfo(session.clone()), &mut tools);
    describe(&GetRunConfigurations(session.clone()), &mut tools);
    describe(&KeepSessionRunning(session.clone()), &mut tools);
    describe(&ReleaseSession(session), &mut tools);
    assert_eq!(tools.len(), 8);
    for (name, changes_files) in tools {
        assert_eq!(!changes_files, TOOLS_WITHOUT_QUESTION.contains(&name));
    }
}
