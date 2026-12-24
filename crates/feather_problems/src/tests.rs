use editor::Editor;
use gpui::{Entity, TestAppContext, VisualTestContext};
use language::{DiagnosticSourceKind, LanguageServerId, Point};
use project::Project;
use serde_json::json;
use util::path;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::*;

struct Problems<'a> {
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    panel: Entity<ProblemsPanel>,
    cx: &'a mut VisualTestContext,
}

async fn open_project(cx: &mut TestAppContext) -> Problems<'_> {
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
        .insert_tree(
            path!("/root"),
            json!({ "a.rs": "fn one() {}\nfn two() {}\n" }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = ProblemsPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    cx.run_until_parked();
    Problems {
        project,
        workspace,
        panel,
        cx,
    }
}

fn problem(row: u32, severity: DiagnosticSeverity, message: &str) -> lsp::Diagnostic {
    lsp::Diagnostic {
        range: lsp::Range::new(lsp::Position::new(row, 3), lsp::Position::new(row, 6)),
        severity: Some(severity),
        message: lsp::DiagnosticMessage::from(message),
        ..Default::default()
    }
}

impl Problems<'_> {
    fn report(&mut self, diagnostics: Vec<lsp::Diagnostic>) {
        let lsp_store = self
            .project
            .read_with(self.cx, |project, _| project.lsp_store());
        lsp_store.update(self.cx, |lsp_store, cx| {
            lsp_store
                .update_diagnostics(
                    LanguageServerId(0),
                    lsp::PublishDiagnosticsParams {
                        uri: lsp::Uri::from_file_path(path!("/root/a.rs"))
                            .expect("an absolute path"),
                        diagnostics,
                        version: None,
                    },
                    None,
                    DiagnosticSourceKind::Pushed,
                    &[],
                    cx,
                )
                .expect("the diagnostics are taken");
        });
        self.settle();
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.cx.executor().advance_clock(DEBOUNCE);
        }
        self.cx.run_until_parked();
    }

    fn show_panel(&mut self) {
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            workspace.focus_panel::<ProblemsPanel>(window, cx);
        });
        self.settle();
    }

    fn show_project_tab(&mut self) {
        self.panel.update_in(self.cx, |panel, window, cx| {
            panel.set_tab(Tab::Project, window, cx);
        });
    }

    fn rows(&mut self) -> Vec<String> {
        self.panel.read_with(self.cx, |panel, _| {
            (0..panel.tree.len())
                .filter_map(|index| panel.tree.row(index))
                .filter_map(|(path, item)| match item {
                    None => Some(path.as_ref()?.path.as_unix_str().to_string()),
                    Some(item) => {
                        let problem = panel.file(path.as_ref())?.problems.get(item)?;
                        Some(format!("  {}: {}", problem.row + 1, problem.summary))
                    }
                })
                .collect()
        })
    }

    fn badge(&mut self) -> Option<String> {
        let panel = self.panel.clone();
        self.cx
            .update(|window, cx| panel.read(cx).icon_label(window, cx))
    }
}

#[gpui::test]
async fn errors_of_the_project_are_counted_and_listed_by_severity(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.report(vec![
        problem(0, DiagnosticSeverity::WARNING, "unused"),
        problem(
            1,
            DiagnosticSeverity::ERROR,
            "mismatched types\nexpected u32",
        ),
    ]);
    // The count is there before the window was ever shown.
    assert_eq!(test.badge(), Some("1".to_string()));

    test.show_panel();
    test.show_project_tab();
    assert_eq!(
        test.rows(),
        ["a.rs", "  2: mismatched types", "  1: unused"]
    );

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.change_severities(window, cx, |severities| severities.warnings = false);
    });
    assert_eq!(test.rows(), ["a.rs", "  2: mismatched types"]);

    test.report(Vec::new());
    assert!(test.rows().is_empty());
    assert_eq!(test.badge(), None);
}

#[gpui::test]
async fn a_single_click_keeps_the_focus_and_enter_jumps(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.report(vec![problem(1, DiagnosticSeverity::ERROR, "broken")]);
    test.show_panel();
    test.show_project_tab();

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.update_list(window, cx, |tree| tree.select(1));
    });
    test.cx.run_until_parked();
    test.cx.update(|window, cx| {
        assert!(test.panel.focus_handle(cx).contains_focused(window, cx));
    });

    test.cx.dispatch_action(Confirm);
    test.settle();

    let editor = test
        .workspace
        .read_with(test.cx, |workspace, cx| {
            workspace.active_item(cx)?.act_as::<Editor>(cx)
        })
        .expect("an editor");
    let cursor = editor.update(test.cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head()
    });
    assert_eq!(cursor, Point::new(1, 3));
    test.cx.update(|window, cx| {
        assert!(editor.focus_handle(cx).contains_focused(window, cx));
    });
}

#[gpui::test]
async fn the_editor_opens_the_window_on_the_current_file(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.set_tab(Tab::Project, window, cx);
    });

    test.cx.dispatch_action(ShowCurrentFile);
    test.cx.run_until_parked();

    test.panel.update_in(test.cx, |panel, window, cx| {
        assert!(panel.tab == Tab::File);
        assert!(panel.focus_handle.contains_focused(window, cx));
    });
}
