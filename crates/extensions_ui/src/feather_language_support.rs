//! Installs the extension of a language when its first file opens, without asking.
//!
//! The rules for what may be installed are in the extension store. This module decides which
//! files count, whether their project is trusted, and what the user gets to read.

use std::{path::Path, sync::Arc};

use collections::HashMap;
use db::kvp::KeyValueStore;
use editor::Editor;
use extension_host::{ExtensionStore, LanguageSupport, RequiredToolchain, UnknownFile};
use gpui::{App, AppContext as _, Context, Entity, SharedString};
use language::{Buffer, File, LanguageName, PLAIN_TEXT};
use project::{
    Project,
    lsp_store::LspStoreEvent,
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use util::ResultExt as _;
use workspace::{
    Event as WorkspaceEvent, Toast, Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

struct FailedInstallNotice;
struct MissingToolchainNotice;

const MAXIMUM_FIRST_LINE_LENGTH: usize = 256;

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        if window.is_none() {
            return;
        }
        let lsp_store = workspace.project().read(cx).lsp_store();
        cx.subscribe(&lsp_store, |workspace, _, event, cx| {
            if let LspStoreEvent::LanguageDetected { buffer, .. } = event {
                support_language_of(workspace, buffer.clone(), cx);
            }
        })
        .detach();
        cx.subscribe_self(|workspace, event, cx| {
            if let WorkspaceEvent::ItemAdded { item } = event
                && let Some(editor) = item.downcast::<Editor>()
                && let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton()
            {
                support_language_of(workspace, buffer, cx);
            }
        })
        .detach();
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            cx.subscribe(&trusted_worktrees, |workspace, _, event, cx| {
                if let TrustedWorktreesEvent::Trusted(..) = event {
                    for buffer in active_buffers(workspace, cx) {
                        support_language_of(workspace, buffer, cx);
                    }
                }
            })
            .detach();
        }
    })
    .detach();
}

fn active_buffers(workspace: &Workspace, cx: &App) -> Vec<Entity<Buffer>> {
    workspace
        .panes()
        .iter()
        .filter_map(|pane| {
            let editor = pane.read(cx).active_item()?.downcast::<Editor>()?;
            editor.read(cx).buffer().read(cx).as_singleton()
        })
        .collect()
}

fn support_language_of(
    workspace: &mut Workspace,
    buffer: Entity<Buffer>,
    cx: &mut Context<Workspace>,
) {
    if !active_buffers(workspace, cx).contains(&buffer) {
        return;
    }
    let project = workspace.project().clone();
    let buffer = buffer.read(cx);
    let Some(file) = buffer.file().cloned() else {
        return;
    };
    let language_name = buffer
        .language()
        .filter(|language| **language != *PLAIN_TEXT)
        .map(|language| language.name());
    if let Some(language_name) = language_name {
        check_toolchain(project, language_name, file, cx);
        return;
    }

    let is_language_loading = project
        .read(cx)
        .languages()
        .language_for_file(&file, Some(buffer.as_rope()), cx)
        .is_some();
    if is_language_loading {
        return;
    }
    let first_line = buffer
        .chars_at(0_usize)
        .take(MAXIMUM_FIRST_LINE_LENGTH)
        .take_while(|character| *character != '\n')
        .collect::<String>();
    let file = UnknownFile {
        name: file.file_name(cx).to_string(),
        first_line: Some(first_line),
        is_in_trusted_project: is_in_trusted_project(&project, &file, cx),
    };
    let support =
        ExtensionStore::global(cx).update(cx, |store, cx| store.install_language_support(file, cx));
    cx.spawn(async move |workspace, cx| {
        if let LanguageSupport::Failed {
            name,
            is_first_in_a_row: true,
        } = support.await
        {
            workspace
                .update(cx, |workspace, cx| show_failed_install(workspace, name, cx))
                .ok();
        }
    })
    .detach();
}

/// Without a record of trust nothing is trusted, because an install follows from this alone.
/// The files that a restricted project makes the user open are not trusted either, although a
/// folder that is not part of the project counts as trusted elsewhere.
fn is_in_trusted_project(project: &Entity<Project>, file: &Arc<dyn File>, cx: &mut App) -> bool {
    let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) else {
        return false;
    };
    let worktree_store = project.read(cx).worktree_store();
    let worktree_id = file.worktree_id(cx);
    trusted_worktrees.update(cx, |trusted_worktrees, cx| {
        trusted_worktrees.can_trust(&worktree_store, worktree_id, cx)
    }) && !TrustedWorktrees::has_restricted_worktrees(&worktree_store, cx)
}

fn show_failed_install(workspace: &mut Workspace, name: String, cx: &mut Context<Workspace>) {
    let id = NotificationId::composite::<FailedInstallNotice>(SharedString::from(name.clone()));
    workspace.show_toast(
        Toast::new(
            id,
            format!("Could not install the support for {name} files. Feather tries again later."),
        )
        .autohide(),
        cx,
    );
}

/// Tells once in each project when the extension of a language needs a program that only the
/// user can install.
fn check_toolchain(
    project: Entity<Project>,
    language_name: LanguageName,
    file: Arc<dyn File>,
    cx: &mut Context<Workspace>,
) {
    // Finding a program loads the environment of the project, which can run its scripts.
    if !project.read(cx).is_local() || !is_in_trusted_project(&project, &file, cx) {
        return;
    }
    let Some(worktree) = project.read(cx).worktree_for_id(file.worktree_id(cx), cx) else {
        return;
    };
    let root = worktree.read(cx).abs_path();
    let toolchain = ExtensionStore::global(cx)
        .update(cx, |store, cx| store.required_toolchain(&language_name, cx));

    cx.spawn(async move |workspace, cx| {
        let Some(toolchain) = toolchain.await else {
            return;
        };
        if cx.update(|cx| was_told(&toolchain.extension_id, &root, cx)) {
            return;
        }
        let environment = cx.update(|cx| {
            let environment = project.read(cx).environment().clone();
            environment.update(cx, |environment, cx| {
                environment.worktree_environment(worktree, cx)
            })
        });
        // Without the environment the app cannot tell, and stays quiet.
        let Some(environment) = environment.await else {
            return;
        };
        let is_found = cx
            .background_spawn({
                let program = toolchain.program.clone();
                let root = root.clone();
                async move { is_program_found(&program, &environment, &root) }
            })
            .await;
        if is_found {
            return;
        }
        workspace
            .update(cx, |workspace, cx| {
                show_missing_toolchain(workspace, toolchain, &root, cx)
            })
            .ok();
    })
    .detach();
}

/// Also looks at a variable such as `JAVA_HOME`, where language servers find their runtime.
fn is_program_found(program: &str, environment: &HashMap<String, String>, root: &Path) -> bool {
    let variable = |name: &str| {
        environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    };
    which::which_in(program, variable("PATH"), root).is_ok()
        || variable(&format!("{program}_HOME")).is_some_and(|home| {
            which::which_in(program, Some(Path::new(home).join("bin")), root).is_ok()
        })
}

fn told_everywhere_key(extension_id: &str) -> String {
    format!("feather_missing_toolchain:{extension_id}")
}

fn told_in_project_key(extension_id: &str, root: &Path) -> String {
    format!(
        "{}:{}",
        told_everywhere_key(extension_id),
        root.to_string_lossy()
    )
}

fn was_told(extension_id: &str, root: &Path, cx: &App) -> bool {
    let store = KeyValueStore::global(cx);
    [
        told_everywhere_key(extension_id),
        told_in_project_key(extension_id, root),
    ]
    .iter()
    .any(|key| store.read_kvp(key).log_err().flatten().is_some())
}

fn remember_told(key: String, cx: &App) {
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        store.write_kvp(key, "told".to_string()).await
    });
}

fn show_missing_toolchain(
    workspace: &mut Workspace,
    toolchain: RequiredToolchain,
    root: &Path,
    cx: &mut Context<Workspace>,
) {
    let RequiredToolchain {
        extension_id,
        message,
        ..
    } = toolchain;
    let id = NotificationId::composite::<MissingToolchainNotice>(SharedString::from(
        extension_id.to_string(),
    ));
    if workspace.has_notification(&id) {
        return;
    }
    remember_told(told_in_project_key(&extension_id, root), cx);
    workspace.show_notification(id, cx, |cx| {
        cx.new(|cx| {
            MessageNotification::new(message, cx)
                .secondary_message("Don't show again")
                .secondary_on_click(move |_window, cx| {
                    remember_told(told_everywhere_key(&extension_id), cx)
                })
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use collections::HashSet;
    use extension::ExtensionHostProxy;
    use extension_host::RELOAD_DEBOUNCE_DURATION;
    use feather_extensions::{
        index_url,
        test_support::{archive_url, entry_json, extension_archive, index_json},
    };
    use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
    use http_client::{HttpClient as _, Response};
    use project::trusted_worktrees::{self, PathTrust};
    use serde_json::json;
    use settings::SettingsStore;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use util::{path, rel_path::rel_path};
    use workspace::AppState;

    #[derive(Default)]
    struct Requests {
        index: AtomicUsize,
        archive: AtomicUsize,
    }

    #[gpui::test]
    async fn opening_a_file_installs_its_language(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let requests = serve(&app_state, gleam_entry().await, Some(gleam_archive().await));
        let (workspace, cx) = open_trusted_project(&app_state, cx).await;

        open_file(&workspace, "one.gleam", cx).await;
        open_file(&workspace, "two.gleam", cx).await;

        assert!(is_installed("gleam", cx));
        assert_eq!(notification_ids(&workspace, cx), []);
        assert_eq!(requests.index.load(SeqCst), 1);
        assert_eq!(requests.archive.load(SeqCst), 1);
    }

    #[gpui::test]
    async fn an_unknown_file_without_an_extension_changes_nothing(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let requests = serve(&app_state, gleam_entry().await, None);
        let (workspace, cx) = open_trusted_project(&app_state, cx).await;

        open_file(&workspace, "notes.unknown", cx).await;

        assert_eq!(notification_ids(&workspace, cx), []);
        assert_eq!(requests.archive.load(SeqCst), 0);
    }

    #[gpui::test]
    async fn an_untrusted_project_installs_only_after_trust(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let requests = serve(&app_state, gleam_entry().await, Some(gleam_archive().await));
        let (workspace, cx) = open_project(&app_state, cx).await;

        open_file(&workspace, "one.gleam", cx).await;
        assert!(!is_installed("gleam", cx));
        assert_eq!(requests.index.load(SeqCst), 0);
        assert_eq!(requests.archive.load(SeqCst), 0);

        trust(&workspace, cx);
        settle(cx);
        assert!(is_installed("gleam", cx));
    }

    #[gpui::test]
    async fn a_failure_is_told_once(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        serve(&app_state, gleam_entry().await, Some(b"damaged".to_vec()));
        let (workspace, cx) = open_trusted_project(&app_state, cx).await;

        open_file(&workspace, "one.gleam", cx).await;
        assert!(!is_installed("gleam", cx));
        assert_eq!(
            notification_ids(&workspace, cx),
            [NotificationId::composite::<FailedInstallNotice>(
                SharedString::from("gleam")
            )]
        );

        workspace.update(cx, |workspace, cx| workspace.clear_all_notifications(cx));
        open_file(&workspace, "two.gleam", cx).await;
        assert_eq!(notification_ids(&workspace, cx), []);
    }

    #[gpui::test]
    async fn being_offline_is_not_told(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .client
            .http_client()
            .as_fake()
            .replace_handler(|_, _| async { Err(anyhow::anyhow!("no network")) });
        let (workspace, cx) = open_trusted_project(&app_state, cx).await;

        open_file(&workspace, "one.gleam", cx).await;
        assert_eq!(notification_ids(&workspace, cx), []);
    }

    #[gpui::test]
    async fn a_missing_toolchain_is_told_once_per_project(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let mut entry = gleam_entry().await;
        entry["toolchain"] = json!({
            "program": "feather-test-program-that-does-not-exist",
            "message": "Gleam needs a runtime."
        });
        serve(&app_state, entry, Some(gleam_archive().await));
        let told = [NotificationId::composite::<MissingToolchainNotice>(
            SharedString::from("gleam"),
        )];
        let (workspace, cx) = open_trusted_project(&app_state, cx).await;

        open_file(&workspace, "one.gleam", cx).await;
        workspace.update(cx, |workspace, cx| {
            let buffer = active_buffers(workspace, cx).pop().unwrap();
            let gleam = workspace.project().read(cx).languages().clone();
            gleam.add(Arc::new(language::Language::new(
                language::LanguageConfig {
                    name: "gleam".into(),
                    ..Default::default()
                },
                None,
            )));
            let project = workspace.project().clone();
            cx.spawn(async move |_, cx| {
                let gleam = gleam.language_for_name("gleam").await?;
                project.update(cx, |project, cx| {
                    project.set_language_for_buffer(&buffer, gleam, cx)
                });
                anyhow::Ok(())
            })
            .detach();
        });
        settle(cx);
        assert_eq!(notification_ids(&workspace, cx), told);

        workspace.update(cx, |workspace, cx| {
            workspace.clear_all_notifications(cx);
            for buffer in active_buffers(workspace, cx) {
                support_language_of(workspace, buffer, cx);
            }
        });
        settle(cx);
        assert_eq!(notification_ids(&workspace, cx), []);

        cx.update(|_, cx| {
            let elsewhere = Path::new(path!("/elsewhere"));
            assert!(!was_told("gleam", elsewhere, cx));
            remember_told(told_everywhere_key("gleam"), cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(was_told("gleam", Path::new(path!("/elsewhere")), cx)));
    }

    #[test]
    fn finds_programs_on_the_search_path_and_in_the_home_variable() {
        let folder = util::test::TempTree::new(json!({ "bin": {} }));
        let bin = folder.path().join("bin");
        let program = bin.join(if cfg!(windows) { "tool.exe" } else { "tool" });
        std::fs::write(&program, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let is_found = |name: &str, value: &Path| {
            let environment =
                HashMap::from_iter([(name.to_string(), value.to_string_lossy().into_owned())]);
            is_program_found("tool", &environment, folder.path())
        };
        assert!(is_found("PATH", &bin));
        assert!(is_found("Path", &bin));
        assert!(is_found("TOOL_HOME", folder.path()));
        assert!(!is_found("PATH", folder.path()));
        assert!(!is_found("OTHER", &bin));
    }

    async fn gleam_archive() -> Vec<u8> {
        extension_archive("gleam", "1.0.0").await
    }

    async fn gleam_entry() -> serde_json::Value {
        entry_json("gleam", "1.0.0", &gleam_archive().await)
    }

    fn serve(
        app_state: &Arc<AppState>,
        entry: serde_json::Value,
        archive: Option<Vec<u8>>,
    ) -> Arc<Requests> {
        let index = index_json([entry]);
        let requests = Arc::new(Requests::default());
        app_state.client.http_client().as_fake().replace_handler({
            let requests = requests.clone();
            move |_, request| {
                let url = request.uri().to_string();
                let body = if url == index_url() {
                    requests.index.fetch_add(1, SeqCst);
                    Some(index.clone().into_bytes())
                } else if url == archive_url("gleam", "1.0.0") {
                    requests.archive.fetch_add(1, SeqCst);
                    archive.clone()
                } else {
                    None
                };
                async move {
                    Ok(match body {
                        Some(body) => Response::new(body.into()),
                        None => Response::builder().status(404).body(Default::default())?,
                    })
                }
            }
        });
        requests
    }

    fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
        cx.update(|cx| {
            let app_state = AppState::test(cx);
            // The extension store watches this directory, and watching a missing
            // path falls back to polling on a timer that these tests never reach.
            let installed_dir = paths::extensions_dir().join("installed");
            cx.foreground_executor()
                .block_on(app_state.fs.create_dir(&installed_dir))
                .unwrap();
            AppState::set_global(app_state.clone(), cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.extension.auto_install_extensions.clear();
                });
            });
            cx.set_global(db::AppDatabase::test_new());
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            trusted_worktrees::init(HashMap::default(), cx);
            extension::init(cx);
            extension_host::init(
                Arc::new(ExtensionHostProxy::new()),
                app_state.fs.clone(),
                app_state.client.clone(),
                app_state.managed_resources.clone(),
                cx,
            );
            editor::init(cx);
            crate::init(cx);
            app_state
        })
    }

    async fn open_trusted_project<'a>(
        app_state: &Arc<AppState>,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        let (workspace, cx) = open_project(app_state, cx).await;
        trust(&workspace, cx);
        (workspace, cx)
    }

    async fn open_project<'a>(
        app_state: &Arc<AppState>,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        let fs = app_state.fs.as_fake();
        fs.insert_tree(
            path!("/root"),
            json!({
                "one.gleam": "pub fn one() {}",
                "two.gleam": "pub fn two() {}",
                "notes.unknown": "",
            }),
        )
        .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        cx.add_window_view(|window, cx| {
            Workspace::new(None, project, app_state.clone(), window, cx)
        })
    }

    fn trust(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        let worktree_id = worktree_id(workspace, cx);
        workspace.update(cx, |workspace, cx| {
            let worktree_store = workspace.project().read(cx).worktree_store();
            TrustedWorktrees::try_get_global(cx)
                .unwrap()
                .update(cx, |trusted_worktrees, cx| {
                    trusted_worktrees.trust(
                        &worktree_store,
                        HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
                        cx,
                    );
                });
        });
        cx.run_until_parked();
    }

    fn worktree_id(workspace: &Entity<Workspace>, cx: &VisualTestContext) -> project::WorktreeId {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .project()
                .read(cx)
                .worktrees(cx)
                .next()
                .unwrap()
                .read(cx)
                .id()
        })
    }

    async fn open_file(workspace: &Entity<Workspace>, file_name: &str, cx: &mut VisualTestContext) {
        let worktree_id = worktree_id(workspace, cx);
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path((worktree_id, rel_path(file_name)), None, true, window, cx)
            })
            .await
            .unwrap();
        settle(cx);
    }

    /// The store reloads its extensions after a delay, first at the start and then after each
    /// install.
    fn settle(cx: &mut VisualTestContext) {
        for _ in 0..4 {
            cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
            cx.run_until_parked();
        }
    }

    fn is_installed(extension_id: &str, cx: &mut VisualTestContext) -> bool {
        cx.update(|_, cx| {
            ExtensionStore::global(cx)
                .read(cx)
                .installed_extensions()
                .contains_key(extension_id)
        })
    }

    fn notification_ids(
        workspace: &Entity<Workspace>,
        cx: &VisualTestContext,
    ) -> Vec<NotificationId> {
        workspace.read_with(cx, |workspace, _| workspace.notification_ids())
    }
}
