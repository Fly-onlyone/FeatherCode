use std::rc::Rc;

use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use notifications::status_toast::StatusToast;
use project::Project;
use settings::SettingsStore;
use workspace::{
    MultiWorkspace, NotificationAction, NotificationRecord, Toast, notifications::NotificationId,
};

use super::*;

async fn init_panel(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<NotificationsPanel>,
    &mut VisualTestContext,
) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        init(cx);
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let id = cx.entity_id();
        let panel = cx.new(|cx| NotificationsPanel::new(id, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    cx.run_until_parked();
    (workspace, panel, cx)
}

fn listed(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    let id = workspace.entity_id();
    cx.update(|_, cx| {
        NotificationLog::entries(id, cx)
            .into_iter()
            .map(|entry| entry.record.text.to_string())
            .collect()
    })
}

#[gpui::test]
async fn test_toasts_and_balloons_stay_after_they_are_gone(cx: &mut TestAppContext) {
    let (workspace, _, cx) = init_panel(cx).await;

    workspace.update(cx, |workspace, cx| {
        let toast = StatusToast::new("Pushed 2 commits", cx, |this, _| this);
        workspace.toggle_status_toast(toast, cx);
        let id = NotificationId::named("disk".into());
        workspace.show_toast(Toast::new(id.clone(), "The disk is full"), cx);
        workspace.show_toast(Toast::new(id.clone(), "The disk is full"), cx);
        workspace.dismiss_toast(&id, cx);
    });
    cx.run_until_parked();

    // The newest is first and the same message is listed once.
    assert_eq!(
        listed(&workspace, cx),
        ["The disk is full", "Pushed 2 commits"]
    );
}

#[gpui::test]
async fn test_the_bell_has_a_dot_until_the_list_was_seen(cx: &mut TestAppContext) {
    let (workspace, _, cx) = init_panel(cx).await;
    assert!(cx.update(|_, cx| NotificationLog::unread_count(workspace.entity_id(), cx)) == 0);

    workspace.update(cx, |workspace, cx| {
        let id = NotificationId::named("done".into());
        workspace.show_toast(Toast::new(id, "Indexing finished"), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| NotificationLog::unread_count(workspace.entity_id(), cx)),
        1
    );

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<NotificationsPanel>(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| NotificationLog::unread_count(workspace.entity_id(), cx)),
        0
    );
}

#[gpui::test]
async fn test_clear_all_keeps_the_suggestions(cx: &mut TestAppContext) {
    let (workspace, _, cx) = init_panel(cx).await;
    let workspace_id = workspace.entity_id();
    cx.update(|_, cx| {
        NotificationLog::record(
            Some(workspace_id),
            NotificationRecord {
                text: "Open in a container?".into(),
                is_suggestion: true,
                actions: vec![NotificationAction {
                    label: "Open".into(),
                    run: Rc::new(|_: &mut Window, _: &mut App| {}),
                }],
                ..Default::default()
            },
            cx,
        );
        NotificationLog::record(
            Some(workspace_id),
            NotificationRecord {
                text: "Build failed".into(),
                severity: NotificationSeverity::Error,
                ..Default::default()
            },
            cx,
        );
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<NotificationsPanel>(window, cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(ClearAll);
    cx.run_until_parked();
    assert_eq!(listed(&workspace, cx), ["Open in a container?"]);
}
