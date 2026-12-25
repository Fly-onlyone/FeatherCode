use std::sync::Arc;

use editor::{actions::FindAllReferences, test::editor_lsp_test_context::EditorLspTestContext};
use gpui::{Entity, TestAppContext, VisualTestContext};
use indoc::indoc;
use language::rust_lang;
use project::Project;
use search::{
    SearchOptions,
    text_finder::{Scope, TextContext},
};
use serde_json::json;
use util::{path, paths::PathMatcher};
use workspace::{AppState, MultiWorkspace};

use super::*;

const SOURCE: &str = indoc! {r#"
    fn main() {
        let aˇbc = 123;
        let xyz = abc;
        let pqr = abc;
    }
"#};

struct References {
    cx: EditorLspTestContext,
    panel: Entity<FindPanel>,
}

/// An editor on `SOURCE`, whose server answers with the places named as row and columns.
async fn references(places: &'static [(u32, u32, u32)], cx: &mut TestAppContext) -> References {
    cx.update(super::init);
    let mut cx = EditorLspTestContext::new_rust(
        lsp::ServerCapabilities {
            references_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_state(SOURCE);
    cx.lsp
        .set_request_handler::<lsp::request::References, _, _>(async move |params, _| {
            let uri = params.text_document_position.text_document.uri;
            Ok(Some(
                places
                    .iter()
                    .map(|&(row, start, end)| lsp::Location {
                        uri: uri.clone(),
                        range: lsp::Range::new(
                            lsp::Position::new(row, start),
                            lsp::Position::new(row, end),
                        ),
                    })
                    .collect(),
            ))
        });
    let workspace = cx.workspace.clone();
    let panel = cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let panel = FindPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        })
    });
    References { cx, panel }
}

fn tabs(panel: &Entity<FindPanel>, cx: &mut VisualTestContext) -> Vec<(String, Vec<u32>)> {
    panel.read_with(cx, |panel, _| {
        panel
            .tabs
            .iter()
            .map(|tab| {
                let mut rows = tab
                    .results
                    .usages
                    .iter()
                    .map(|usage| usage.row)
                    .collect::<Vec<_>>();
                rows.sort_unstable();
                (tab.title.to_string(), rows)
            })
            .collect()
    })
}

#[gpui::test]
async fn the_declaration_is_not_a_usage_and_a_call_is_named_one(cx: &mut TestAppContext) {
    cx.update(super::init);
    let mut cx = EditorLspTestContext::new_rust(
        lsp::ServerCapabilities {
            references_provider: Some(lsp::OneOf::Left(true)),
            definition_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_state("fn abˇc() {}\nfn main() {\n    abc();\n    let value = abc;\n}\n");
    fn place(uri: lsp::Uri, row: u32, start: u32) -> lsp::Location {
        let range = lsp::Range::new(
            lsp::Position::new(row, start),
            lsp::Position::new(row, start + 3),
        );
        lsp::Location { uri, range }
    }
    // A server that sends the declaration although it is asked not to.
    cx.lsp
        .set_request_handler::<lsp::request::References, _, _>(async move |params, _| {
            assert!(!params.context.include_declaration);
            let uri = params.text_document_position.text_document.uri;
            Ok(Some(vec![
                place(uri.clone(), 0, 3),
                place(uri.clone(), 2, 4),
                place(uri, 3, 16),
            ]))
        });
    cx.lsp
        .set_request_handler::<lsp::request::GotoDefinition, _, _>(async move |params, _| {
            let uri = params.text_document_position_params.text_document.uri;
            Ok(Some(lsp::GotoDefinitionResponse::Scalar(place(uri, 0, 3))))
        });
    let workspace = cx.workspace.clone();
    let panel = cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let panel = FindPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        })
    });

    cx.dispatch_action(FindAllReferences::default());
    cx.run_until_parked();

    let mut found = panel.read_with(&cx.cx.cx, |panel, _| {
        panel
            .tabs
            .iter()
            .flat_map(|tab| tab.results.usages.iter())
            .map(|usage| (usage.row, usage.usage_type))
            .collect::<Vec<_>>()
    });
    found.sort_unstable();
    assert_eq!(found, [(2, UsageType::Call), (3, UsageType::Unclassified)]);
}

#[gpui::test]
async fn find_usages_fills_the_find_window(cx: &mut TestAppContext) {
    let mut test = references(&[(1, 8, 11), (2, 14, 17)], cx).await;
    test.cx.dispatch_action(FindAllReferences::default());
    test.cx.run_until_parked();

    assert_eq!(
        tabs(&test.panel, &mut test.cx),
        [("Usages of abc".to_string(), vec![1, 2])]
    );
    test.cx.update(|window, cx| {
        assert!(test.panel.focus_handle(cx).contains_focused(window, cx));
    });
}

#[gpui::test]
async fn usages_of_a_side_window_show_in_the_main_window(cx: &mut TestAppContext) {
    let mut test = references(&[(1, 8, 11), (2, 14, 17)], cx).await;
    let main_window = test
        .cx
        .update(|window, _| window.window_handle())
        .downcast::<MultiWorkspace>()
        .expect("the root is a MultiWorkspace");
    let app: &mut TestAppContext = &mut test.cx;
    let (side_window, side) = workspace::feather_side_windows::open_for_test(main_window, app);
    let usages = test.cx.update_editor(|editor, _, cx| {
        let buffer = editor
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("the editor shows one file");
        let snapshot = buffer.read(cx).snapshot();
        let range =
            snapshot.anchor_before(Point::new(2, 14))..snapshot.anchor_after(Point::new(2, 17));
        Usages {
            kind: UsagesKind::Usages,
            target: "abc".into(),
            symbol: None,
            locations: vec![language::Location { buffer, range }],
            at_caret: false,
        }
    });
    let app: &mut TestAppContext = &mut test.cx;
    gpui::AnyWindowHandle::from(side_window)
        .update(app, |_, window, cx| {
            side.update(cx, |side, cx| present_usages(usages, side, window, cx));
        })
        .expect("the side window is open");
    test.cx.run_until_parked();

    assert_eq!(
        tabs(&test.panel, &mut test.cx),
        [("Usages of abc".to_string(), vec![2])]
    );
    test.cx.update(|window, cx| {
        assert!(test.panel.focus_handle(cx).contains_focused(window, cx));
        assert_eq!(cx.active_window(), Some(main_window.into()));
    });
}

#[gpui::test]
async fn usages_at_the_caret_open_a_popup_that_hands_them_on(cx: &mut TestAppContext) {
    // A server that was asked to leave the declaration out.
    let mut test = references(&[(2, 14, 17), (3, 14, 17)], cx).await;
    test.cx.dispatch_action(FindAllReferences {
        always_open_multibuffer: false,
        open_results_in: None,
    });
    test.cx.run_until_parked();

    let workspace = test.cx.workspace.clone();
    let popup = test.cx.update(|_, cx| {
        workspace
            .read(cx)
            .active_modal::<UsagesPopup>(cx)
            .expect("the popup")
    });
    let listed = test
        .cx
        .update(|_, cx| popup.read(cx).picker.read(cx).delegate.items.len());
    assert_eq!(listed, 2);
    assert!(tabs(&test.panel, &mut test.cx).is_empty());

    test.cx.dispatch_action(menu::SecondaryConfirm);
    test.cx.run_until_parked();

    assert_eq!(
        tabs(&test.panel, &mut test.cx),
        [("Usages of abc".to_string(), vec![2, 3])]
    );
    test.cx.update(|_, cx| {
        assert!(workspace.read(cx).active_modal::<UsagesPopup>(cx).is_none());
    });
}

#[gpui::test]
async fn the_only_usage_is_listed_when_the_caret_is_on_it(cx: &mut TestAppContext) {
    let mut test = references(&[(2, 14, 17)], cx).await;
    test.cx.set_state(indoc! {r#"
        fn main() {
            let abc = 123;
            let xyz = aˇbc;
        }
    "#});
    test.cx.dispatch_action(FindAllReferences {
        always_open_multibuffer: false,
        open_results_in: None,
    });
    test.cx.run_until_parked();

    let workspace = test.cx.workspace.clone();
    let popup = test.cx.update(|_, cx| {
        workspace
            .read(cx)
            .active_modal::<UsagesPopup>(cx)
            .expect("the popup")
    });
    let listed = test
        .cx
        .update(|_, cx| popup.read(cx).picker.read(cx).delegate.items.len());
    assert_eq!(listed, 1);
}

#[gpui::test]
async fn a_search_without_usages_opens_nothing(cx: &mut TestAppContext) {
    let mut test = references(&[], cx).await;
    test.cx.dispatch_action(FindAllReferences::default());
    test.cx.run_until_parked();

    assert!(tabs(&test.panel, &mut test.cx).is_empty());
    test.cx.update(|window, cx| {
        assert_eq!(test.panel.read(cx).icon(window, cx), None);
    });
}

struct Search<'a> {
    app_state: Arc<AppState>,
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    panel: Entity<FindPanel>,
    cx: &'a mut VisualTestContext,
}

async fn search_project(tree: serde_json::Value, cx: &mut TestAppContext) -> Search<'_> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        super::init(cx);
        app_state
    });
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), tree)
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(rust_lang());
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = FindPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    cx.run_until_parked();
    Search {
        app_state,
        workspace,
        project,
        panel,
        cx,
    }
}

fn request(text: &str) -> FindRequest {
    FindRequest {
        text: text.to_string(),
        options: SearchOptions::default(),
        file_mask: String::new(),
        exclude: PathMatcher::default(),
        scope: Scope::Project,
        context: TextContext::Anywhere,
        replacement: None,
        replace_all: false,
    }
}

impl Search<'_> {
    fn run(&mut self, request: FindRequest) {
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            show_search(request, workspace, window, cx);
        });
        self.cx.run_until_parked();
    }

    /// The listed results of the active tab, as file and line.
    fn found(&mut self) -> Vec<String> {
        self.panel.read_with(self.cx, |panel, _| {
            panel.tab().map_or_else(Vec::new, |tab| {
                tab.results
                    .ordered()
                    .into_iter()
                    .filter_map(|index| tab.results.usages.get(index))
                    .map(|usage| format!("{}:{}", usage.file_name, usage.row + 1))
                    .collect()
            })
        })
    }

    async fn contents(&mut self, path: &str) -> String {
        self.app_state
            .fs
            .load(path.as_ref())
            .await
            .expect("the file can be read")
    }

    fn replace_all(&mut self) {
        self.panel.update_in(self.cx, |panel, window, cx| {
            panel.replace_all(&ReplaceAll, window, cx);
        });
        self.cx.run_until_parked();
    }

    fn answer(&mut self, button: &str) {
        self.cx.simulate_prompt_answer(button);
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn find_text_searches_the_project_into_a_tab(cx: &mut TestAppContext) {
    let mut test = search_project(json!({ "a.rs": "fn Needle() {}\n// needle\n" }), cx).await;

    test.cx.dispatch_action(FindText {
        query: "needle".into(),
    });
    test.cx.run_until_parked();

    let title = test.panel.read_with(test.cx, |panel, _| {
        panel.tab().map(|tab| tab.title.to_string())
    });
    assert_eq!(title.as_deref(), Some("Occurrences of 'needle'"));
    // Usages in comments are a group of their own, above the others.
    assert_eq!(test.found(), ["a.rs:2", "a.rs:1"]);
}

#[gpui::test]
async fn comments_and_string_literals_are_told_apart(cx: &mut TestAppContext) {
    let mut test = search_project(
        json!({ "a.rs": "// needle\nfn needle() {}\nconst S: &str = \"needle\";\n" }),
        cx,
    )
    .await;

    for (context, expected) in [
        (TextContext::Anywhere, vec!["a.rs:2", "a.rs:1", "a.rs:3"]),
        (TextContext::InComments, vec!["a.rs:1"]),
        (TextContext::InStringLiterals, vec!["a.rs:3"]),
        (TextContext::ExceptCommentsAndStringLiterals, vec!["a.rs:2"]),
    ] {
        test.run(FindRequest {
            context,
            ..request("needle")
        });
        let mut found = test.found();
        found.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(found, expected, "{context:?}");
    }
}

#[gpui::test]
async fn a_directory_and_a_file_mask_narrow_the_search(cx: &mut TestAppContext) {
    let mut test = search_project(
        json!({
            "b.rs": "needle",
            "src": { "c.rs": "needle", "d.toml": "needle" },
        }),
        cx,
    )
    .await;

    test.run(FindRequest {
        scope: Scope::Directory("src".to_string()),
        ..request("needle")
    });
    assert_eq!(test.found(), ["c.rs:1", "d.toml:1"]);

    test.run(FindRequest {
        scope: Scope::Directory("src".to_string()),
        file_mask: "*.toml".to_string(),
        ..request("needle")
    });
    assert_eq!(test.found(), ["d.toml:1"]);

    test.run(FindRequest {
        scope: Scope::ChangedFiles,
        ..request("needle")
    });
    assert_eq!(test.found(), Vec::<String>::new());
}

#[gpui::test]
async fn a_cancelled_replacement_changes_nothing(cx: &mut TestAppContext) {
    let mut test = search_project(json!({ "a.rs": "needle needle\n" }), cx).await;
    test.run(FindRequest {
        replacement: Some("thread".to_string()),
        ..request("needle")
    });

    test.replace_all();
    test.answer("Cancel");

    assert_eq!(test.contents(path!("/root/a.rs")).await, "needle needle\n");
    assert_eq!(test.found(), ["a.rs:1", "a.rs:1"]);
}

#[gpui::test]
async fn excluded_results_are_not_replaced(cx: &mut TestAppContext) {
    let mut test = search_project(json!({ "a.rs": "needle\n", "b.rs": "needle\n" }), cx).await;
    test.run(FindRequest {
        replacement: Some("thread".to_string()),
        ..request("needle")
    });
    // The first usage is selected, which is the one of `a.rs`.
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.update_tab(window, cx, |tab| tab.results.toggle_excluded());
    });

    test.replace_all();
    test.answer("Replace");

    assert_eq!(test.contents(path!("/root/a.rs")).await, "needle\n");
    assert_eq!(test.contents(path!("/root/b.rs")).await, "thread\n");
    assert_eq!(test.found(), ["a.rs:1"]);
}

#[gpui::test]
async fn a_text_that_changed_since_the_search_is_left_alone(cx: &mut TestAppContext) {
    let mut test = search_project(json!({ "a.rs": "needle\nneedle\n" }), cx).await;
    test.run(FindRequest {
        replacement: Some("thread".to_string()),
        ..request("needle")
    });
    let project = test.project.clone();
    let buffer = project
        .update(test.cx, |project, cx| {
            project.open_local_buffer(path!("/root/a.rs"), cx)
        })
        .await
        .expect("the file opens");
    buffer.update(test.cx, |buffer, cx| {
        buffer.edit([(0..6, "NEEDLE")], None, cx);
    });

    test.replace_all();
    test.answer("Replace");

    // The buffer had changes of its own, so nothing is written.
    buffer.read_with(test.cx, |buffer, _| {
        assert_eq!(buffer.text(), "NEEDLE\nthread\n");
        assert!(buffer.is_dirty());
    });
    assert_eq!(test.contents(path!("/root/a.rs")).await, "needle\nneedle\n");
    test.panel.read_with(test.cx, |panel, _| {
        let notice = panel
            .tab()
            .and_then(|tab| tab.notice.clone())
            .expect("a notice");
        assert!(
            notice.contains("Replaced 1 occurrence in 1 file."),
            "{notice}"
        );
        assert!(notice.contains("not saved"), "{notice}");
        assert!(notice.contains("left alone"), "{notice}");
    });
}
