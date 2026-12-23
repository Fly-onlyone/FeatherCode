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
        Err(anyhow::anyhow!("Unrecognized method"))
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
