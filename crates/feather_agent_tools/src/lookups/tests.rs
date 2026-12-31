use super::*;
use crate::test_support::{Fixture, call, capabilities, finish, uri, wait};
use futures::{StreamExt as _, future};
use gpui::{Task, TestAppContext};
use language::FakeLspAdapter;
use serde_json::Value;
use util::path;

const MAIN: &str = path!("/project/main.rs");
const OTHER: &str = path!("/project/other.rs");

fn symbol_server(name: &str) -> FakeLspAdapter {
    let symbol_name = name.to_string();
    FakeLspAdapter {
        capabilities: lsp::ServerCapabilities {
            workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
            definition_provider: Some(lsp::OneOf::Left(true)),
            hover_provider: Some(lsp::HoverProviderCapability::Simple(true)),
            ..capabilities()
        },
        initializer: Some(Box::new(move |server| {
            let symbol_name = symbol_name.clone();
            server.set_request_handler::<lsp::request::WorkspaceSymbolRequest, _, _>(
                move |params, _| {
                    assert_eq!(params.query, "oth");
                    #[allow(deprecated)]
                    let symbol = lsp::SymbolInformation {
                        name: symbol_name.clone(),
                        kind: lsp::SymbolKind::TYPE_PARAMETER,
                        tags: None,
                        deprecated: None,
                        location: lsp::Location::new(
                            uri(OTHER),
                            lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 8)),
                        ),
                        container_name: Some("project".to_string()),
                    };
                    let second = lsp::SymbolInformation {
                        name: "another".to_string(),
                        ..symbol.clone()
                    };
                    future::ready(Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![
                        symbol.clone(),
                        symbol,
                        second,
                    ]))))
                },
            );
            server.set_request_handler::<lsp::request::GotoDefinition, _, _>(|_, _| {
                future::ready(Ok(Some(lsp::GotoDefinitionResponse::Scalar(
                    lsp::Location::new(
                        uri(OTHER),
                        lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 8)),
                    ),
                ))))
            });
            server.set_request_handler::<lsp::request::HoverRequest, _, _>(|_, _| {
                future::ready(Ok(Some(lsp::Hover {
                    contents: lsp::HoverContents::Markup(lsp::MarkupContent {
                        kind: lsp::MarkupKind::Markdown,
                        value: "It does another thing.".to_string(),
                    }),
                    range: None,
                })))
            });
        })),
        ..Default::default()
    }
}

fn search(session: &ToolSession, limit: usize, cx: &mut TestAppContext) -> Task<Result<Value>> {
    let session = session.clone();
    call(
        async move |cx| search_symbol(&session, "oth", MAIN, limit, cx).await,
        cx,
    )
}

#[gpui::test]
async fn symbols_are_found_with_their_place(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(symbol_server("other"));
    let (_project, session) = fixture.rust_project(cx).await;
    let task = search(&session, 50, cx);
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(answer["status"], "searched");
    assert_eq!(answer["symbols"].as_array().unwrap().len(), 2);
    assert_eq!(
        answer["symbols"][0],
        json!({
            "name": "other",
            "kind": "type parameter",
            "container": "project",
            "path": OTHER,
            "line": 1,
        })
    );
    assert_eq!(answer.get("note"), None);

    let task = search(&session, 1, cx);
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(answer["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(
        answer["note"],
        "These are 1 of 2. Use a longer name to see fewer."
    );
}

#[gpui::test]
async fn a_server_that_indexes_gives_no_empty_list(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = fixture.rust_server(symbol_server("other"));
    let (_project, session) = fixture.rust_project(cx).await;
    let task = search(&session, 50, cx);
    let server = servers.next().await.unwrap();
    cx.run_until_parked();
    server.start_progress("indexing").await;
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(answer["status"], "not_ready");
    assert_eq!(answer.get("symbols"), None);

    let task = search(&session, 50, cx);
    wait(Duration::from_secs(5), cx);
    server.end_progress("indexing");
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(answer["status"], "searched");
}

#[gpui::test]
async fn an_error_of_the_server_is_no_empty_list(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(FakeLspAdapter {
        capabilities: lsp::ServerCapabilities {
            workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
            ..capabilities()
        },
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::WorkspaceSymbolRequest, _, _>(|_, _| {
                future::ready(Err(anyhow!("the index is broken")))
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let task = search(&session, 50, cx);
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("the index is broken"), "{error}");
}

#[gpui::test]
async fn a_server_that_dies_is_named(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut servers = fixture.rust_server(FakeLspAdapter {
        name: "mortal",
        capabilities: lsp::ServerCapabilities {
            workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
            ..capabilities()
        },
        initializer: Some(Box::new(|server| {
            server.set_request_handler::<lsp::request::WorkspaceSymbolRequest, _, _>(|_, _| {
                future::pending()
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    let task = search(&session, 50, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_secs(5), cx);
    assert!(!task.is_ready());
    server.crash();
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("mortal has ended unexpectedly"), "{error}");

    let task = search(&session, 50, cx);
    let server = servers.next().await.unwrap();
    wait(Duration::from_secs(5), cx);
    server.crash();
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("mortal has ended again"), "{error}");
}

#[gpui::test]
async fn a_symbol_is_explained(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(symbol_server("other"));
    let (_project, session) = fixture.rust_project(cx).await;
    let task = call(
        async move |cx| symbol_info(&session, MAIN, 2, "one", None, cx).await,
        cx,
    );
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(
        answer,
        json!({
            "status": "found",
            "definitions": [
                { "path": OTHER, "line": 1, "column": 4, "code": "fn other() {}" }
            ],
            "documentation": "It does another thing.",
        })
    );
}

#[gpui::test]
async fn run_configurations_come_without_the_values_of_variables(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (_project, session) = fixture.rust_project(cx).await;
    let folder = path!("/project");
    let list = |cx: &mut TestAppContext| {
        let session = session.clone();
        call(
            async move |cx| run_configurations(&session, folder, cx).await,
            cx,
        )
    };
    let task = list(cx);
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(answer["configurations"], json!([]));

    // Nothing tells Feather about this new file.
    fixture.fs.pause_events();
    fixture
        .fs
        .insert_tree(
            path!("/project/.run"),
            json!({ "Serve.run.xml": r#"<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="Serve" type="CargoCommandRunConfiguration" factoryName="Cargo Command" folderName="Web">
    <option name="command" value="run --bin serve" />
    <envs>
      <env name="API_KEY" value="very secret" />
    </envs>
    <method v="2" />
  </configuration>
</component>"# }),
        )
        .await;
    let task = list(cx);
    let answer = finish(task, cx).await.unwrap();
    assert!(!answer.to_string().contains("very secret"), "{answer}");
    let configuration = &answer["configurations"][0];
    assert_eq!(configuration["name"], "Serve");
    assert_eq!(configuration["type"], "Cargo");
    assert_eq!(configuration["folder"], "Web");
    assert_eq!(configuration["stored_in"], ".run/Serve.run.xml");
    assert_eq!(
        configuration["fields"],
        json!({ "Command": "run --bin serve" })
    );
    assert_eq!(configuration["environment_variables"], json!(["API_KEY"]));
}

#[gpui::test]
async fn the_text_of_a_file_is_not_told(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let _servers = fixture.rust_server(symbol_server("other"));
    let (_project, session) = fixture.rust_project(cx).await;
    let secret = path!("/project/.env");
    fixture
        .fs
        .insert_file(secret, b"KEY=hidden\n".to_vec())
        .await;
    let ask = |file: &'static str, cx: &mut TestAppContext| {
        let session = session.clone();
        call(
            async move |cx| symbol_info(&session, file, 1, "x", None, cx).await,
            cx,
        )
    };
    let task = ask(secret, cx);
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("`private_files`"), "{error}");
    assert!(!error.contains("hidden"), "{error}");
    let task = ask(path!("/project/notes.txt"), cx);
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("`x` is not in line 1"), "{error}");
    assert!(!error.contains("a note"), "{error}");

    let session = session.clone();
    let task = call(
        async move |cx| search_symbol(&session, "oth", secret, 50, cx).await,
        cx,
    );
    let error = format!("{:#}", finish(task, cx).await.unwrap_err());
    assert!(error.contains("`private_files`"), "{error}");
}

/// A definition can lie in a private file, although the question was about another one.
#[gpui::test]
async fn a_definition_in_a_private_file_comes_without_its_text(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let secret = path!("/project/.env.rs");
    let _servers = fixture.rust_server(FakeLspAdapter {
        capabilities: lsp::ServerCapabilities {
            definition_provider: Some(lsp::OneOf::Left(true)),
            ..capabilities()
        },
        initializer: Some(Box::new(move |server| {
            server.set_request_handler::<lsp::request::GotoDefinition, _, _>(move |_, _| {
                future::ready(Ok(Some(lsp::GotoDefinitionResponse::Scalar(
                    lsp::Location::new(uri(secret), lsp::Range::default()),
                ))))
            });
        })),
        ..Default::default()
    });
    let (_project, session) = fixture.rust_project(cx).await;
    fixture
        .fs
        .insert_file(secret, b"KEY=hidden\n".to_vec())
        .await;
    cx.run_until_parked();
    let task = call(
        async move |cx| symbol_info(&session, MAIN, 2, "one", None, cx).await,
        cx,
    );
    let answer = finish(task, cx).await.unwrap();
    assert_eq!(
        answer["definitions"],
        json!([{ "path": secret, "line": 1, "column": 1 }])
    );
}
