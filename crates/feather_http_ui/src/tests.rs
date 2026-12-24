//! The editor and the window against servers of this computer. The engine works on Tokio, so these
//! tests wait for it in real time.

mod server;

use crate::{
    AddPublicVariable, ConvertCurl, ConvertCurlToRequest, CreateRequest, CreateRequestFromOpenApi,
    HttpClientPanel, OpenPrivateEnvironmentFile, PasteCurl, RunAllRequests, RunRequest,
    curl_dialog::CurlDialog,
    document::{HttpDocument, document_of},
    openapi_marks::OpenApiAddon,
    response_view::{ResponseTab, ResponseView},
    store::{EntryState, HttpStore, RequestEntry},
    toolbar::HttpToolbar,
};
use collections::HashMap;
use editor::{
    Addon as _, Editor, GotoDefinitionKind, HighlightKey, MultiBufferOffset, RunMarkState,
};
use gpui::{
    AppContext as _, ClipboardItem, Entity, Focusable as _, TestAppContext, VisualTestContext,
};
use language::{DiagnosticSeverity, ToOffset as _};
use multi_buffer::ToPoint as _;
use project::{HoverBlockKind, Project, trusted_worktrees};
use serde_json::json;
use server::{Reply, Server, reply};
use settings::KeymapFile;
use std::{path::PathBuf, time::Duration};
use workspace::{AppState, MultiWorkspace, Workspace};

struct Fixture {
    directory: tempfile::TempDir,
    app_state: std::sync::Arc<AppState>,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    store: Entity<HttpStore>,
    panel: Entity<HttpClientPanel>,
}

async fn open(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("project")).unwrap();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        gpui_tokio::init(cx);
        editor::init(cx);
        crate::init(cx);
        for keymap in [
            settings::DEFAULT_KEYMAP_PATH,
            "keymaps/feather/http_client.json",
        ] {
            cx.bind_keys(KeymapFile::load_asset_allow_partial_failure(keymap, cx).unwrap());
        }
        app_state
    });
    // The text of the editors comes from here, and the environment files from the disk.
    let fs = app_state.fs.as_fake();
    let root = directory.path().join("project");
    fs.insert_tree(&root, json!({ "api.http": "", ".git": {} }))
        .await;
    let project = Project::test(fs.clone(), [root.as_path()], cx).await;
    project.read_with(cx, |project, _| {
        let registry = project.languages();
        registry.add(languages::language(
            "http",
            tree_sitter_http::LANGUAGE.into(),
        ));
        registry.add(languages::language(
            "json",
            tree_sitter_json::LANGUAGE.into(),
        ));
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let store = cx.update(|_, cx| HttpStore::of_project(&project, cx));
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = HttpClientPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        let pane = workspace.active_pane().clone();
        let toolbar = pane.read(cx).toolbar().clone();
        let bar = cx.new(|_| HttpToolbar::new());
        toolbar.update(cx, |toolbar, cx| toolbar.add_item(bar, window, cx));
        panel
    });
    let fixture = Fixture {
        directory,
        app_state,
        project,
        workspace,
        store,
        panel,
    };
    (fixture, cx)
}

fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..3_000 {
        // The wait after the last typed letter goes by the clock of the test.
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("this never happened: {what}");
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join("project").join(name)
    }

    /// For the engine, which reads the disk, and for the editor.
    async fn write(&self, name: &str, content: &str) {
        std::fs::write(self.path(name), content).unwrap();
        self.app_state
            .fs
            .as_fake()
            .insert_file(self.path(name), content.as_bytes().to_vec())
            .await;
    }

    fn is_bar_shown(&self, cx: &mut VisualTestContext) -> bool {
        self.workspace.read_with(cx, |workspace, cx| {
            let toolbar = workspace.active_pane().read(cx).toolbar().read(cx);
            toolbar
                .item_of_type::<HttpToolbar>()
                .is_some_and(|bar| bar.read(cx).is_shown())
        })
    }

    async fn open_file(
        &self,
        text: &str,
        cx: &mut VisualTestContext,
    ) -> (Entity<Editor>, Entity<HttpDocument>) {
        let path = self.path("api.http");
        let item = self
            .workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap();
        assert!(self.is_bar_shown(cx), "the bar is there with the file");
        let editor = item.downcast::<Editor>().unwrap();
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text(text, window, cx);
            window.focus(&editor.focus_handle(cx), cx);
        });
        let document = editor
            .read_with(cx, |editor, _| document_of(editor))
            .expect("the file is a request file");
        let expected = !text.trim().is_empty();
        wait_until(cx, "the file is read", |cx| {
            document.read_with(cx, |document, _| document.has_requests() == expected)
        });
        (editor, document)
    }

    async fn open_other(&self, name: &str, cx: &mut VisualTestContext) -> Entity<Editor> {
        let path = self.path(name);
        let item = self
            .workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap();
        let editor = item.downcast::<Editor>().unwrap();
        editor.update_in(cx, |editor, window, cx| {
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        editor
    }

    /// The file and the text of the editor in front.
    fn active_text(&self, cx: &mut VisualTestContext) -> (String, String) {
        self.workspace.read_with(cx, |workspace, cx| {
            let editor = workspace
                .active_item(cx)
                .and_then(|item| item.act_as::<Editor>(cx));
            let Some(editor) = editor else {
                return Default::default();
            };
            let editor = editor.read(cx);
            let name = editor
                .buffer()
                .read(cx)
                .as_singleton()
                .and_then(|buffer| {
                    let file = buffer.read(cx).file()?;
                    Some(file.file_name(cx).to_string())
                })
                .unwrap_or_default();
            (name, editor.text(cx))
        })
    }

    fn put_cursor(&self, editor: &Entity<Editor>, before: &str, cx: &mut VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            let offset = MultiBufferOffset(editor.text(cx).find(before).unwrap());
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([offset..offset])
            });
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.run_until_parked();
    }

    fn entries<R>(&self, cx: &mut VisualTestContext, read: impl Fn(&RequestEntry) -> R) -> Vec<R> {
        self.store
            .read_with(cx, |store, _| store.entries().iter().map(read).collect())
    }

    fn wait_for_end(&self, count: usize, cx: &mut VisualTestContext) {
        wait_until(cx, "the requests ended", |cx| {
            let states = self.entries(cx, |entry| entry.state);
            states.len() == count && states.iter().all(|state| *state != EntryState::Running)
        });
        wait_until(cx, "the run ended", |cx| {
            !self.store.read_with(cx, |store, _| store.is_running())
        });
    }

    fn view(&self, cx: &mut VisualTestContext) -> Entity<ResponseView> {
        self.panel
            .read_with(cx, |panel, _| panel.view().cloned())
            .expect("a request is selected")
    }

    fn wait_for_body(&self, cx: &mut VisualTestContext) -> Entity<ResponseView> {
        let view = self.view(cx);
        wait_until(cx, "the body is shown", |cx| {
            view.read_with(cx, |view, _| view.has_body())
        });
        view
    }

    fn error(&self, cx: &mut VisualTestContext) -> String {
        self.entries(cx, |entry| {
            let result = entry.result.as_ref()?;
            Some(result.response.as_ref().err()?.message.clone())
        })
        .into_iter()
        .flatten()
        .collect()
    }
}

fn problems(
    document: &Entity<HttpDocument>,
    cx: &mut VisualTestContext,
) -> Vec<(DiagnosticSeverity, String, String)> {
    let buffer = document
        .read_with(cx, |document, _| document.buffer())
        .unwrap();
    buffer.read_with(cx, |buffer, _| {
        let text = buffer.text();
        buffer
            .buffer_diagnostics(None)
            .into_iter()
            .map(|entry| {
                let range = entry.range.start.to_offset(buffer)..entry.range.end.to_offset(buffer);
                (
                    entry.diagnostic.severity,
                    text[range].to_string(),
                    entry.diagnostic.message.to_string(),
                )
            })
            .collect()
    })
}

#[gpui::test]
async fn test_the_request_at_the_cursor_is_sent_with_its_environment(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let server = Server::start(|_| {
        Reply::Bytes(reply(
            "200 OK",
            "Content-Type: application/json\r\nX-From: test\r\n",
            r#"{"b":1.50,"a":[]}"#,
        ))
    });
    fixture
        .write(
            "http-client.env.json",
            &json!({ "dev": { "host": server.host() }, "prod": {} }).to_string(),
        )
        .await;
    let text = "### first\nGET http://{{host}}/first\n\n### second\nGET http://{{host}}/second\n\n\
                > {%\n    client.test(\"works\", () => {});\n    client.test(\"fails\", () => { client.assert(response.status === 201, \"no 201\") });\n    client.log(\"from the script\");\n%}\n";
    let (editor, document) = fixture.open_file(text, cx).await;
    wait_until(cx, "the environments are known", |cx| {
        document.read_with(cx, |document, _| document.environments() == ["dev", "prod"])
    });
    assert_eq!(problems(&document, cx).len(), 2, "no environment is chosen");
    let red_variables = |editor: &Editor, cx: &gpui::App| {
        editor
            .text_highlights(HighlightKey::FeatherUnresolvedVariable, cx)
            .map_or(0, |(_, ranges)| ranges.len())
    };
    assert_eq!(editor.read_with(cx, red_variables), 2);

    let path = fixture.path("api.http");
    fixture.store.update(cx, |store, cx| {
        store.set_environment(&path, Some("dev".to_string()), cx)
    });
    wait_until(cx, "the variables have values", |cx| {
        problems(&document, cx).is_empty()
    });
    assert_eq!(editor.read_with(cx, red_variables), 0);
    // Another window of the project, and the next start, know it as well.
    wait_until(cx, "the choice is stored", |cx| {
        let other = cx.new(|cx| HttpStore::new(fixture.project.clone(), cx));
        let environment = other.update(cx, |store, cx| store.environment(&path, cx));
        environment.as_deref() == Some("dev")
    });

    fixture.put_cursor(&editor, "GET http://{{host}}/second", cx);
    // The chord of the keymap.
    cx.simulate_keystrokes("ctrl-shift-f10");
    fixture.wait_for_end(1, cx);
    assert_eq!(server.paths(), ["/second"]);
    let entry = fixture.entries(cx, |entry| {
        (
            entry.name.to_string(),
            entry.method.to_string(),
            entry.status.map(|status| status.as_u16()),
            entry.has_failed(),
        )
    });
    assert_eq!(
        entry,
        [("second".to_string(), "GET".to_string(), Some(200), true)],
        "a failed test is a failure"
    );
    fixture.store.read_with(cx, |store, _| {
        assert_eq!(store.state_of(&path, "second"), RunMarkState::Failed);
        assert_eq!(store.state_of(&path, "first"), RunMarkState::Ready);
    });

    let view = fixture.wait_for_body(cx);
    let shown = |cx: &mut VisualTestContext| view.read_with(cx, |view, cx| view.shown_text(cx));
    assert_eq!(shown(cx), "{\n  \"b\": 1.50,\n  \"a\": []\n}");
    let show = |tab, cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| view.show_tab(tab, window, cx));
    };
    show(ResponseTab::Headers, cx);
    let headers = shown(cx);
    assert!(headers.starts_with("HTTP/1.1 200 OK\n"), "{headers}");
    assert!(headers.contains("x-from: test\n"), "{headers}");
    show(ResponseTab::Log, cx);
    assert_eq!(shown(cx), "from the script");
    show(ResponseTab::Details, cx);
    assert!(shown(cx).contains("Waiting for the server: "));
    fixture.store.read_with(cx, |store, _| {
        let result = store.entries()[0].result.as_ref().unwrap();
        let tests: Vec<_> = result
            .scripts
            .tests
            .iter()
            .map(|test| (test.name.as_str(), test.failure.is_some()))
            .collect();
        assert_eq!(tests, [("works", false), ("fails", true)]);
    });

    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.run_again(&crate::RunAgain, window, cx)
    });
    fixture.wait_for_end(2, cx);
    assert_eq!(server.paths(), ["/second", "/second"]);
}

#[gpui::test]
async fn test_all_requests_run_in_their_order(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let server = Server::start(|_| Reply::Bytes(reply("200 OK", "", "")));
    let host = server.host();
    fixture
        .open_file(
            &format!(
                "GET http://{host}/1\n### two\nGET http://{host}/2\n###\nrun #two\n###\nGET http://{host}/3\n"
            ),
            cx,
        )
        .await;
    cx.dispatch_action(RunAllRequests);
    fixture.wait_for_end(4, cx);
    assert_eq!(server.paths(), ["/1", "/2", "/2", "/3"]);
    assert_eq!(
        fixture.entries(cx, |entry| entry.name.to_string()),
        ["#1", "two", "two", "#3"]
    );
    let view = fixture.view(cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view.shown_text(cx)),
        "The response has no body."
    );
}

#[gpui::test]
async fn test_a_project_without_trust_sends_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let server = Server::start(|_| Reply::Bytes(reply("200 OK", "", "")));
    let host = server.host();
    fixture
        .write("http-client.env.json", r#"{"dev": {"a": 1}}"#)
        .await;
    cx.update(|_, cx| trusted_worktrees::init(HashMap::default(), cx));
    let (_, document) = fixture
        .open_file(&format!("GET http://{host}/{{{{a}}}}\n"), cx)
        .await;
    cx.dispatch_action(RunRequest);
    cx.dispatch_action(RunAllRequests);
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(server.received().is_empty());
    assert!(fixture.entries(cx, |entry| entry.id).is_empty());
    document.read_with(cx, |document, _| {
        assert!(document.environments().is_empty(), "no file is read");
    });
}

#[gpui::test]
async fn test_problems_are_shown_at_their_place(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let text = "# @timeout soon\nGET http://localhost/{{missing}}/{{$uuid}}\nno header\nX: {{set}}\n\n\
                > {% client.global.set(\"set\", 1) %}\n";
    let (editor, document) = fixture.open_file(text, cx).await;
    wait_until(cx, "the problems are there", |cx| {
        problems(&document, cx).len() == 3
    });
    let found = problems(&document, cx);
    let places: Vec<_> = found
        .iter()
        .map(|(severity, place, _)| (*severity, place.as_str()))
        .collect();
    assert_eq!(
        places,
        [
            (DiagnosticSeverity::ERROR, "@timeout soon"),
            (DiagnosticSeverity::WARNING, "{{missing}}"),
            (DiagnosticSeverity::ERROR, "no header"),
        ]
    );
    assert!(found[1].2.contains("{{missing}}"), "{found:?}");

    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("GET http://localhost/\n", window, cx)
    });
    wait_until(cx, "the problems are gone", |cx| {
        problems(&document, cx).is_empty()
    });
}

#[gpui::test]
async fn test_a_request_can_be_cancelled(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let server = Server::start(|_| Reply::Silence);
    let host = server.host();
    fixture
        .open_file(
            &format!("GET http://{host}/\n###\nGET http://{host}/2\n"),
            cx,
        )
        .await;
    cx.dispatch_action(RunAllRequests);
    wait_until(cx, "the request is on its way", |_| {
        server.received().len() == 1
    });
    assert!(fixture.store.read_with(cx, |store, _| store.is_running()));
    cx.simulate_keystrokes("ctrl-f2");
    wait_until(cx, "the connection is closed", |_| server.given_up() == 1);
    assert_eq!(
        fixture.entries(cx, |entry| entry.state),
        [EntryState::Cancelled],
        "the rest of the run is left out"
    );
    assert!(!fixture.store.read_with(cx, |store, _| store.is_running()));
}

#[gpui::test]
async fn test_a_stream_takes_typed_messages(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let host = server::start_echo_socket();
    fixture
        .open_file(&format!("WEBSOCKET ws://{host}/\n\nhello\n"), cx)
        .await;
    cx.dispatch_action(RunRequest);
    let texts = |cx: &mut VisualTestContext| -> Vec<String> {
        fixture
            .entries(cx, |entry| {
                entry
                    .messages
                    .iter()
                    .filter_map(|message| match &message.content {
                        feather_http::StreamContent::Text(text) => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .concat()
    };
    wait_until(cx, "the first answer arrives", |cx| {
        texts(cx) == ["hello", "echo: hello"]
    });
    let view = fixture.view(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.tab()),
        ResponseTab::Messages
    );
    view.update_in(cx, |view, window, cx| {
        view.type_message("typed", window, cx)
    });
    wait_until(cx, "the second answer arrives", |cx| {
        texts(cx) == ["hello", "echo: hello", "typed", "echo: typed"]
    });
    assert!(fixture.store.read_with(cx, |store, _| store.is_running()));
    view.update(cx, |view, cx| view.close_stream(cx));
    fixture.wait_for_end(1, cx);
    assert!(!fixture.entries(cx, |entry| entry.has_failed())[0]);
}

#[gpui::test]
async fn test_a_private_value_is_not_shown(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let environment = "{\n  \"dev\": {\n    \"host\": \"localhost\"\n  }\n}\n";
    fixture.write("http-client.env.json", environment).await;
    fixture
        .write(
            "http-client.private.env.json",
            r#"{"dev": {"token": "top-secret"}}"#,
        )
        .await;
    let path = fixture.path("api.http");
    fixture.store.update(cx, |store, cx| {
        store.set_environment(&path, Some("dev".to_string()), cx)
    });
    let text = "GET http://{{host}}/\nAuthorization: Bearer {{token}}\n";
    let (editor, document) = fixture.open_file(text, cx).await;
    let buffer = document
        .read_with(cx, |document, _| document.buffer())
        .unwrap();
    let provider = editor
        .read_with(cx, |editor, _| editor.semantics_provider())
        .unwrap();
    let anchor = |inside: &str, cx: &mut VisualTestContext| {
        buffer.read_with(cx, |buffer, _| {
            buffer.anchor_before(text.find(inside).unwrap() + 1)
        })
    };
    let mut hovers = Vec::new();
    for variable in ["host", "token"] {
        let position = anchor(variable, cx);
        let hover = cx
            .update(|_, cx| provider.hover(&buffer, position, cx))
            .unwrap()
            .await
            .unwrap();
        assert_eq!(hover[0].contents[0].kind, HoverBlockKind::PlainText);
        hovers.push(hover[0].contents[0].text.clone());
    }
    assert!(hovers[0].starts_with("host = localhost\n"), "{hovers:?}");
    assert!(hovers[0].contains("http-client.env.json"), "{hovers:?}");
    assert!(hovers[1].contains("private"), "{hovers:?}");
    assert!(!hovers[1].contains("top-secret"), "{hovers:?}");
    document.read_with(cx, |document, _| {
        assert!(!format!("{:?}", document.variables()).contains("top-secret"));
    });

    let position = anchor("host", cx);
    let links = cx
        .update(|_, cx| provider.definitions(&buffer, position, GotoDefinitionKind::Symbol, cx))
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    let target = &links[0].target;
    let written: String = target.buffer.read_with(cx, |buffer, _| {
        buffer.text_for_range(target.range.clone()).collect()
    });
    assert_eq!(written, "\"host\"");
}

#[gpui::test]
async fn test_a_curl_command_becomes_a_request(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let command = "curl -X POST 'http://localhost/a' \\\n  -H 'Content-Type: application/json' \\\n  -d '{\"a\": 1}'";
    let (editor, document) = fixture
        .open_file("### one\nGET http://localhost/\n", cx)
        .await;
    cx.write_to_clipboard(ClipboardItem::new_string(command.to_string()));
    cx.dispatch_action(PasteCurl);
    cx.run_until_parked();
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert!(
        text.starts_with("### one\nGET http://localhost/\n\n###\nPOST http://localhost/a\n"),
        "{text}"
    );
    assert!(text.trim_end().ends_with("{\"a\": 1}"), "{text}");

    // Pasted as it is, the command is named as a problem and can be converted in its place.
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text(format!("### two\n{command}\n"), window, cx)
    });
    wait_until(cx, "the command is found", |cx| {
        document.read_with(cx, |document, _| document.curl().is_some())
    });
    let found = problems(&document, cx);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].2.contains("cURL"), "{found:?}");
    cx.dispatch_action(ConvertCurl);
    cx.run_until_parked();
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert!(
        text.starts_with("### two\nPOST http://localhost/a\n"),
        "{text}"
    );
    assert!(!text.contains("curl"), "{text}");
}

#[gpui::test]
async fn test_a_huge_body_is_shown_in_part(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let body = format!("[{}1]", "1,".repeat(3 * 1024 * 1024));
    let server = Server::start(move |_| {
        Reply::Bytes(reply("200 OK", "Content-Type: application/json\r\n", &body))
    });
    fixture
        .open_file(&format!("# @no-log\nGET http://{}/\n", server.host()), cx)
        .await;
    cx.dispatch_action(RunRequest);
    fixture.wait_for_end(1, cx);
    let view = fixture.wait_for_body(cx);
    view.read_with(cx, |view, cx| {
        let note = view.body_note().unwrap();
        assert!(note.starts_with("This response has 6.0 MB."), "{note}");
        assert!(note.contains("without formatting"), "{note}");
        let text = view.shown_text(cx);
        assert!(text.len() < 5 * 1024 * 1024, "{}", text.len());
        assert!(text.lines().all(|line| line.len() <= 10_000));
    });
}

#[gpui::test]
async fn test_a_place_outside_the_project_is_asked_about(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let server = Server::start(|_| Reply::Bytes(reply("200 OK", "", "content")));
    fixture
        .open_file(
            &format!("GET http://{}/\n\n>> ../outside.txt\n", server.host()),
            cx,
        )
        .await;
    let outside = fixture.directory.path().join("outside.txt");
    cx.dispatch_action(RunRequest);
    wait_until(cx, "the question is asked", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    fixture.wait_for_end(1, cx);
    assert!(fixture.error(cx).contains("not allowed"));
    assert!(server.received().is_empty());
    assert!(!outside.exists());

    cx.dispatch_action(RunRequest);
    wait_until(cx, "the question is asked again", |cx| {
        cx.has_pending_prompt()
    });
    cx.simulate_prompt_answer("Write");
    fixture.wait_for_end(2, cx);
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "content");
}

#[gpui::test]
async fn test_a_private_environment_file_is_kept_out_of_git(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_file("GET http://localhost/\n", cx).await;
    cx.dispatch_action(OpenPrivateEnvironmentFile);
    wait_until(cx, "the question is asked", |cx| cx.has_pending_prompt());
    let fs = fixture.app_state.fs.clone();
    let ignore_file = fixture.path(".gitignore");
    assert!(
        !fs.is_file(&ignore_file).await,
        "nothing happens before the answer"
    );
    cx.simulate_prompt_answer("Add to .gitignore");
    cx.run_until_parked();
    assert_eq!(
        fs.load(&ignore_file).await.unwrap(),
        "http-client.private.env.json\n"
    );
    let created = fs
        .load(&fixture.path("http-client.private.env.json"))
        .await
        .unwrap();
    assert!(created.contains("\"dev\""), "{created}");
}

#[gpui::test]
async fn test_the_outline_has_one_entry_for_each_request(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let text = "GET http://localhost/start\n\n### named\nPOST http://localhost/\n\n{\"key\": {\"inner\": 1}}\n\n\
                ### separator\n# @name tagged\nGET http://localhost/\n\n###\nhttp://localhost/bare\n\n### without a request\n";
    let (_, document) = fixture.open_file(text, cx).await;
    let buffer = document
        .read_with(cx, |document, _| document.buffer())
        .unwrap();
    wait_until(cx, "the language is there", |cx| {
        buffer.read_with(cx, |buffer, _| {
            buffer
                .language()
                .is_some_and(|language| language.name() == "HTTP Request")
                && !buffer.is_parsing()
        })
    });
    let outline: Vec<(String, usize)> = buffer.read_with(cx, |buffer, _| {
        buffer
            .snapshot()
            .outline(None)
            .items
            .into_iter()
            .map(|item| (item.text.to_string(), item.depth))
            .collect()
    });
    let names: Vec<_> = outline
        .iter()
        .map(|(name, depth)| (name.as_str(), *depth))
        .collect();
    assert_eq!(
        names,
        [
            ("GET http://localhost/start", 0),
            ("named", 0),
            ("tagged", 0),
            ("http://localhost/bare", 0),
        ]
    );
    // A request ends with its last line, not where the next one starts.
    let last_rows: Vec<u32> = buffer.read_with(cx, |buffer, _| {
        let snapshot = buffer.snapshot();
        snapshot
            .outline_items_as_points_containing(0..snapshot.len(), false, None)
            .into_iter()
            .map(|item| item.range.end.row)
            .collect()
    });
    assert_eq!(last_rows, [0, 5, 9, 12]);
}

#[gpui::test]
async fn test_alt_enter_on_an_address_generates_a_request(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture
        .write(
            "client.txt",
            "url = \"https://example.test/items/{{$env.PATH}}\"\n",
        )
        .await;
    let editor = fixture.open_other("client.txt", cx).await;
    fixture.put_cursor(&editor, "example.test", cx);
    wait_until(cx, "the action is offered", |cx| {
        editor.read_with(cx, |editor, _| {
            editor.has_available_code_actions_for_selection()
        })
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.toggle_code_actions(&Default::default(), window, cx)
    });
    wait_until(cx, "the menu is open", |cx| {
        editor.read_with(cx, |editor, _| editor.context_menu_visible())
    });
    let applied = editor.update_in(cx, |editor, window, cx| {
        editor.confirm_code_action(&Default::default(), window, cx)
    });
    applied.unwrap().detach();
    wait_until(cx, "the request is written", |cx| {
        fixture.active_text(cx).0 == "generated-requests.http"
            && fixture.active_text(cx).1 == "GET https://example.test/items/%7B%7B$env.PATH%7D%7D\n"
    });
}

#[gpui::test]
async fn test_an_endpoint_of_an_api_description_becomes_a_request(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture
        .write(
            "api.yaml",
            "openapi: 3.0.0\nservers:\n  - url: https://example.test\npaths:\n  /items:\n    get: {}\n",
        )
        .await;
    fixture.open_other("api.yaml", cx).await;
    cx.dispatch_action(CreateRequestFromOpenApi);
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    wait_until(cx, "the request is written", |cx| {
        let (name, text) = fixture.active_text(cx);
        name == "generated-requests.http" && text.contains("GET https://example.test/items\n")
    });
}

#[gpui::test]
async fn test_a_typed_curl_command_becomes_a_request(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, _) = fixture.open_file("GET http://localhost/\n", cx).await;
    cx.write_to_clipboard(ClipboardItem::new_string("not a command".to_string()));
    cx.dispatch_action(ConvertCurlToRequest);
    cx.run_until_parked();
    let dialog = fixture
        .workspace
        .read_with(cx, |workspace, cx| workspace.active_modal::<CurlDialog>(cx))
        .expect("the dialog is open");
    assert_eq!(dialog.read_with(cx, |dialog, cx| dialog.command(cx)), "");
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_command("wget example.test", window, cx)
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(dialog.read_with(cx, |dialog, _| dialog.error().is_some()));
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        "GET http://localhost/\n"
    );

    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_command("curl https://example.test/a", window, cx)
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert!(
        text.starts_with("GET http://localhost/\n\n###\n# curl https://example.test/a\n"),
        "{text}"
    );
    assert!(text.contains("\nGET https://example.test/a"), "{text}");
}

#[gpui::test]
async fn test_a_request_and_a_variable_are_added_without_saving(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let environments = "{\n  \"dev\": {\n    \"host\": \"a\" // kept\n  }\n}\n";
    fixture.write("http-client.env.json", environments).await;
    let (editor, _) = fixture.open_file("GET http://localhost/\n", cx).await;
    cx.dispatch_action(CreateRequest);
    cx.run_until_parked();
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert!(
        text.starts_with("GET http://localhost/\n\n###\nGET https://example.com/items"),
        "{text}"
    );

    cx.dispatch_action(AddPublicVariable);
    wait_until(cx, "the variable is typed", |cx| {
        let (name, text) = fixture.active_text(cx);
        name == "http-client.env.json" && text.contains("\"a\", // kept\n    \"variable\": \"\"")
    });
    let on_disk = fixture
        .app_state
        .fs
        .load(&fixture.path("http-client.env.json"))
        .await
        .unwrap();
    assert_eq!(on_disk, environments);
}

#[gpui::test]
async fn test_a_response_has_a_status_line_and_folds(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let server = Server::start(|_| {
        Reply::Bytes(reply(
            "200 OK",
            "Content-Type: application/json\r\n",
            r#"{"outer": {"inner": [1, 2, 3]}}"#,
        ))
    });
    fixture
        .open_file(&format!("# @no-log\nGET http://{}/\n", server.host()), cx)
        .await;
    cx.dispatch_action(RunRequest);
    fixture.wait_for_end(1, cx);
    let view = fixture.wait_for_body(cx);
    let line = view.read_with(cx, |view, cx| view.status_line(cx)).unwrap();
    assert!(
        line.starts_with("Response code: 200 (OK); Time: "),
        "{line}"
    );
    assert!(line.ends_with("Content length: 31 bytes (31 B)"), "{line}");
    let folded = view.update_in(cx, |view, window, cx| view.folded_text(window, cx));
    assert!(!folded.contains("inner"), "{folded}");
}

#[gpui::test]
async fn test_the_icon_beside_an_operation_makes_its_request(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let yaml = "openapi: 3.0.0\nservers:\n  - url: https://example.test\npaths:\n  /items:\n    get: {}\n    post: {}\n";
    fixture.write("api.yaml", yaml).await;
    fixture
        .write("other.json", r#"{"paths": {"/items": {"get": {}}}}"#)
        .await;
    let marks = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let addon = editor
                .addon::<OpenApiAddon>()
                .expect("the file can have marks");
            addon
                .run_marks(cx)
                .into_iter()
                .map(|mark| {
                    let row = mark.position.to_point(&snapshot).row;
                    (row, mark.label.to_string(), mark.on_click)
                })
                .collect::<Vec<_>>()
        })
    };

    let other = fixture.open_other("other.json", cx).await;
    assert!(marks(&other, cx).is_empty(), "this is no API description");

    let editor = fixture.open_other("api.yaml", cx).await;
    wait_until(cx, "the marks are there", |cx| {
        marks(&editor, cx).len() == 2
    });
    let found = marks(&editor, cx);
    assert_eq!(
        (found[1].0, found[1].1.as_str()),
        (6, "Generate request in HTTP Client: POST /items")
    );

    // The marks follow the text.
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text(yaml.replace("    get: {}\n", ""), window, cx)
    });
    wait_until(cx, "one mark is left", |cx| marks(&editor, cx).len() == 1);
    let (row, _, on_click) = marks(&editor, cx).remove(0);
    assert_eq!(row, 5);
    cx.update(|window, cx| on_click(window, cx));
    wait_until(cx, "the request is written", |cx| {
        let (name, text) = fixture.active_text(cx);
        name == "generated-requests.http" && text.contains("POST https://example.test/items\n")
    });
    assert!(
        fixture
            .entries(cx, |entry| entry.name.to_string())
            .is_empty(),
        "nothing was sent"
    );
}
