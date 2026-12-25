use editor::test::editor_lsp_test_context::EditorLspTestContext;
use gpui::{Entity, TestAppContext};

use super::*;

const SOURCE: &str = "trait Shape {}\nstruct ˇSquare;\nimpl Shape for Square {}\nfn main() {}\n";

fn line_range(line: u32) -> lsp::Range {
    lsp::Range::new(lsp::Position::new(line, 0), lsp::Position::new(line, 5))
}

fn type_item(name: &str, uri: lsp::Uri, line: u32) -> lsp::TypeHierarchyItem {
    lsp::TypeHierarchyItem {
        name: name.to_string(),
        kind: lsp::SymbolKind::CLASS,
        tags: None,
        detail: None,
        uri,
        range: line_range(line),
        selection_range: line_range(line),
        data: None,
    }
}

fn call_item(name: &str, uri: lsp::Uri, line: u32) -> lsp::CallHierarchyItem {
    lsp::CallHierarchyItem {
        name: name.to_string(),
        kind: lsp::SymbolKind::FUNCTION,
        tags: None,
        detail: None,
        uri,
        range: line_range(line),
        selection_range: line_range(line),
        data: None,
    }
}

async fn open(
    capabilities: lsp::ServerCapabilities,
    cx: &mut TestAppContext,
) -> (EditorLspTestContext, Entity<HierarchyPanel>) {
    cx.update(init);
    let mut cx = EditorLspTestContext::new_rust(capabilities, cx).await;
    cx.set_state(SOURCE);
    let panel = cx.update_workspace(|workspace, window, cx| {
        let panel = HierarchyPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    cx.run_until_parked();
    (cx, panel)
}

fn shown(panel: &Entity<HierarchyPanel>, cx: &mut EditorLspTestContext) -> Vec<(String, usize)> {
    panel.read_with(&cx.cx.cx, |panel, _| panel.shown())
}

fn set_type_handlers(cx: &EditorLspTestContext) {
    cx.set_request_handler::<lsp::request::TypeHierarchyPrepare, _, _>(|uri, _, _| async move {
        Ok(Some(vec![type_item("Square", uri, 1)]))
    });
    cx.set_request_handler::<lsp::request::TypeHierarchySupertypes, _, _>(
        |uri, params, _| async move {
            Ok((params.item.name == "Square").then(|| vec![type_item("Shape", uri, 0)]))
        },
    );
    cx.set_request_handler::<lsp::request::TypeHierarchySubtypes, _, _>(
        |uri, params, _| async move {
            Ok((params.item.name == "Shape").then(|| vec![type_item("Square", uri, 1)]))
        },
    );
}

#[gpui::test]
async fn test_type_hierarchy_shows_supertypes_above(cx: &mut TestAppContext) {
    let (mut cx, panel) = open(Default::default(), cx).await;
    set_type_handlers(&cx);

    cx.dispatch_action(TypeHierarchy);
    cx.run_until_parked();

    assert_eq!(
        shown(&panel, &mut cx),
        [("Shape".to_string(), 0), ("Square".to_string(), 1)]
    );

    panel.update(&mut cx.cx.cx, |panel, cx| {
        panel.set_view(View::Supertypes, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        shown(&panel, &mut cx),
        [("Square".to_string(), 0), ("Shape".to_string(), 1)]
    );
}

#[gpui::test]
async fn test_server_without_type_hierarchy_says_so(cx: &mut TestAppContext) {
    let (mut cx, panel) = open(Default::default(), cx).await;
    // A real server answers so. The fake one leaves a request without a handler unanswered.
    cx.set_request_handler::<lsp::request::TypeHierarchyPrepare, _, _>(|_, _, _| async move {
        Err(lsp::ResponseError::method_not_found("textDocument/prepareTypeHierarchy").into())
    });

    cx.dispatch_action(TypeHierarchy);
    cx.run_until_parked();

    assert!(shown(&panel, &mut cx).is_empty());
    panel.read_with(&cx.cx.cx, |panel, _| {
        assert_eq!(
            panel.sentence(),
            "The language server of this file has no type hierarchy."
        );
    });
}

#[gpui::test]
async fn test_a_busy_server_is_not_called_one_without_type_hierarchy(cx: &mut TestAppContext) {
    let (mut cx, panel) = open(Default::default(), cx).await;
    cx.set_request_handler::<lsp::request::TypeHierarchyPrepare, _, _>(|_, _, _| async move {
        Err(anyhow::anyhow!("content modified"))
    });

    cx.dispatch_action(TypeHierarchy);
    cx.run_until_parked();

    panel.read_with(&cx.cx.cx, |panel, _| {
        assert_eq!(
            panel.sentence(),
            "The language server could not answer. Try Refresh in a moment."
        );
    });
}

/// A server like rust-analyzer: symbols, definitions and implementations, no type hierarchy.
async fn open_without_type_hierarchy(
    cx: &mut TestAppContext,
) -> (EditorLspTestContext, Entity<HierarchyPanel>) {
    let (cx, panel) = open(
        lsp::ServerCapabilities {
            document_symbol_provider: Some(lsp::OneOf::Left(true)),
            definition_provider: Some(lsp::OneOf::Left(true)),
            implementation_provider: Some(lsp::ImplementationProviderCapability::Simple(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_request_handler::<lsp::request::TypeHierarchyPrepare, _, _>(|_, _, _| async move {
        Err(lsp::ResponseError::method_not_found("textDocument/prepareTypeHierarchy").into())
    });
    cx.set_request_handler::<lsp::request::DocumentSymbolRequest, _, _>(|_, _, _| async move {
        Ok(Some(lsp::DocumentSymbolResponse::Nested(vec![
            symbol("Shape", lsp::SymbolKind::INTERFACE, 0, 6, 11),
            symbol("Square", lsp::SymbolKind::STRUCT, 1, 7, 13),
        ])))
    });
    cx.set_request_handler::<lsp::request::GotoImplementation, _, _>(|uri, _, _| async move {
        Ok(Some(lsp::GotoDefinitionResponse::Array(vec![
            lsp::Location {
                uri,
                range: lsp::Range::new(lsp::Position::new(2, 15), lsp::Position::new(2, 21)),
            },
        ])))
    });
    (cx, panel)
}

#[allow(deprecated)]
fn symbol(
    name: &str,
    kind: lsp::SymbolKind,
    line: u32,
    start: u32,
    end: u32,
) -> lsp::DocumentSymbol {
    let range = lsp::Range::new(
        lsp::Position::new(line, start),
        lsp::Position::new(line, end),
    );
    lsp::DocumentSymbol {
        name: name.to_string(),
        detail: None,
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range: range,
        children: None,
    }
}

#[gpui::test]
async fn test_implementations_stand_in_for_a_type_hierarchy(cx: &mut TestAppContext) {
    let (mut cx, panel) = open_without_type_hierarchy(cx).await;

    cx.dispatch_action(TypeHierarchy);
    cx.run_until_parked();

    let rows = shown(&panel, &mut cx);
    assert_eq!(rows.first(), Some(&("Square".to_string(), 0)), "{rows:?}");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[1].0.starts_with("impl Shape for Square"), "{rows:?}");
    panel.read_with(&cx.cx.cx, |panel, _| {
        assert!(panel.tab().is_some_and(|tab| tab.from_implementations));
    });
}

#[gpui::test]
async fn test_a_trait_named_in_an_impl_is_the_top(cx: &mut TestAppContext) {
    let (mut cx, panel) = open_without_type_hierarchy(cx).await;
    cx.set_state("trait Shape {}\nstruct Square;\nimpl Shˇape for Square {}\nfn main() {}\n");
    cx.set_request_handler::<lsp::request::GotoDefinition, _, _>(|uri, _, _| async move {
        Ok(Some(lsp::GotoDefinitionResponse::Scalar(lsp::Location {
            uri,
            range: lsp::Range::new(lsp::Position::new(0, 6), lsp::Position::new(0, 11)),
        })))
    });

    cx.dispatch_action(TypeHierarchy);
    cx.run_until_parked();

    let rows = shown(&panel, &mut cx);
    assert_eq!(rows.first(), Some(&("Shape".to_string(), 0)), "{rows:?}");
}

#[gpui::test]
async fn test_inherited_members_are_those_the_class_does_not_have(cx: &mut TestAppContext) {
    let (mut cx, _panel) = open(
        lsp::ServerCapabilities {
            document_symbol_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_request_handler::<lsp::request::DocumentSymbolRequest, _, _>(|_, _, _| async move {
        let mut shape = symbol("Shape", lsp::SymbolKind::INTERFACE, 0, 6, 11);
        shape.children = Some(vec![
            symbol("area", lsp::SymbolKind::METHOD, 0, 12, 13),
            symbol("sides", lsp::SymbolKind::FIELD, 0, 13, 14),
        ]);
        let mut square = symbol("Square", lsp::SymbolKind::STRUCT, 1, 7, 13);
        square.children = Some(vec![symbol("area", lsp::SymbolKind::METHOD, 1, 13, 14)]);
        Ok(Some(lsp::DocumentSymbolResponse::Nested(vec![
            shape, square,
        ])))
    });
    cx.set_request_handler::<lsp::request::TypeHierarchyPrepare, _, _>(
        |uri, params, _| async move {
            let line = params.text_document_position_params.position.line;
            let name = if line == 0 { "Shape" } else { "Square" };
            Ok(Some(vec![type_item(name, uri, line)]))
        },
    );
    cx.set_request_handler::<lsp::request::TypeHierarchySupertypes, _, _>(
        |uri, params, _| async move {
            // The name of the trait, as its document symbol has it.
            let mut shape = type_item("Shape", uri, 0);
            shape.selection_range =
                lsp::Range::new(lsp::Position::new(0, 6), lsp::Position::new(0, 11));
            Ok((params.item.name == "Square").then(|| vec![shape]))
        },
    );

    let project = cx.update_workspace(|workspace, _, _| workspace.project().clone());
    let buffer = cx.update_editor(|editor, _, cx| {
        editor
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("a single file")
    });
    let inherited = cx
        .cx
        .cx
        .spawn(|mut cx| async move { queries::inherited(&project, buffer, &mut cx).await })
        .await
        .expect("the server answers");

    let found = inherited
        .iter()
        .map(|group| {
            let members = group
                .members
                .iter()
                .map(|member| member.name.to_string())
                .collect::<Vec<_>>();
            (group.class.to_string(), group.from.to_string(), members)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [(
            "Square".to_string(),
            "Shape".to_string(),
            vec!["sides".to_string()]
        )]
    );
}

#[gpui::test]
async fn test_call_hierarchy_loads_on_opening_and_pin_keeps_it(cx: &mut TestAppContext) {
    let (mut cx, panel) = open(
        lsp::ServerCapabilities {
            call_hierarchy_provider: Some(lsp::CallHierarchyServerCapability::Simple(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_request_handler::<lsp::request::CallHierarchyPrepare, _, _>(|uri, _, _| async move {
        Ok(Some(vec![call_item("helper", uri, 1)]))
    });
    cx.set_request_handler::<lsp::request::CallHierarchyIncomingCalls, _, _>(
        |uri, params, _| async move {
            let caller = match params.item.name.as_str() {
                "helper" => "main",
                // A caller that is called by what it calls.
                _ => "helper",
            };
            Ok(Some(vec![lsp::CallHierarchyIncomingCall {
                from: call_item(caller, uri, if caller == "main" { 3 } else { 1 }),
                from_ranges: Vec::new(),
            }]))
        },
    );

    cx.dispatch_action(CallHierarchy);
    cx.run_until_parked();
    assert_eq!(
        shown(&panel, &mut cx),
        [("helper".to_string(), 0), ("main".to_string(), 1)]
    );

    // Opening `main` asks for its callers, among which `helper` is seen to repeat.
    panel.update(&mut cx.cx.cx, |panel, cx| panel.toggle_node(1, cx));
    cx.run_until_parked();
    panel.read_with(&cx.cx.cx, |panel, _| {
        let tab = panel.tab().expect("a tab is open");
        let repeated = tab.nodes.last().expect("a caller was added");
        assert_eq!(repeated.detail, "recursive");
        assert_eq!(repeated.children, Some(Vec::new()));
    });

    panel.update(&mut cx.cx.cx, |panel, cx| panel.toggle_pin(cx));
    cx.update_workspace(|_, window, cx| {
        window.dispatch_action(Box::new(CallHierarchy), cx);
    });
    cx.run_until_parked();
    panel.read_with(&cx.cx.cx, |panel, _| {
        assert_eq!(panel.tabs.len(), 2);
    });
}

#[gpui::test]
async fn test_a_file_is_a_leaf_of_the_callers_and_a_failure_is_said_plainly(
    cx: &mut TestAppContext,
) {
    let (mut cx, panel) = open(
        lsp::ServerCapabilities {
            call_hierarchy_provider: Some(lsp::CallHierarchyServerCapability::Simple(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_request_handler::<lsp::request::CallHierarchyPrepare, _, _>(|uri, _, _| async move {
        Ok(Some(vec![call_item("helper", uri, 1)]))
    });
    cx.set_request_handler::<lsp::request::CallHierarchyIncomingCalls, _, _>(
        |uri, params, _| async move {
            if params.item.name != "helper" {
                return Err(anyhow::anyhow!("Cannot read properties of undefined"));
            }
            // As TypeScript names the code of a file that is in no function.
            let start = lsp::Position::new(0, 0);
            let file = lsp::CallHierarchyItem {
                kind: lsp::SymbolKind::MODULE,
                selection_range: lsp::Range::new(start, start),
                ..call_item("main.ts", uri.clone(), 0)
            };
            Ok(Some(vec![
                lsp::CallHierarchyIncomingCall {
                    from: file,
                    from_ranges: vec![line_range(3)],
                },
                lsp::CallHierarchyIncomingCall {
                    from: call_item("main", uri, 3),
                    from_ranges: Vec::new(),
                },
            ]))
        },
    );

    cx.dispatch_action(CallHierarchy);
    cx.run_until_parked();

    panel.read_with(&cx.cx.cx, |panel, _| {
        let tab = panel.tab().expect("a tab is open");
        let file = tab
            .nodes
            .iter()
            .find(|node| node.name == "main.ts")
            .expect("the file is listed");
        assert_eq!(file.children, Some(Vec::new()));
        // The line of the call, not the first one of the file.
        assert!(file.detail.ends_with(":4"), "{}", file.detail);
    });

    let main = panel.read_with(&cx.cx.cx, |panel, _| {
        panel
            .tab()
            .and_then(|tab| tab.nodes.iter().position(|node| node.name == "main"))
            .expect("the function is listed")
    });
    panel.update(&mut cx.cx.cx, |panel, cx| panel.toggle_node(main, cx));
    cx.run_until_parked();
    panel.read_with(&cx.cx.cx, |panel, _| {
        let notice = panel.tab().and_then(|tab| tab.notice.clone());
        assert_eq!(
            notice.as_deref(),
            Some("The language server could not answer. Try Refresh in a moment.")
        );
    });
}
