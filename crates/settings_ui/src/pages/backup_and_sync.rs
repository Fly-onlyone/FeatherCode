use feather_sync::{ARCHIVE_FILE_NAME, BackupAndSync, SETTINGS_PAGE, SyncStatus, Winner};
use fs::Fs;
use gpui::{Div, PathPromptOptions, ReadGlobal as _, Stateful};
use settings::{BackupAndSyncPath, SettingsContent, SettingsStore};
use std::time::SystemTime;
use time::{OffsetDateTime, UtcOffset};
use ui::{Banner, Severity, prelude::*};

use crate::{
    SettingField, SettingItem, SettingsFieldMetadata, SettingsPage, SettingsPageItem,
    SettingsUiFile, SettingsWindow, USER, render_text_field,
};

const SHOWN_KEPT_BACK_ITEMS: usize = 8;

static NO_PATH: BackupAndSyncPath = BackupAndSyncPath(String::new());

/// Stands for no setting. Its row shows the state of the sync.
#[derive(Clone, PartialEq)]
pub(crate) struct BackupAndSyncStatus;

macro_rules! category_item {
    ($title:literal, $description:literal, $json_path:literal, $category:ident) => {
        SettingsPageItem::SettingItem(SettingItem {
            title: $title,
            description: $description,
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some($json_path),
                pick: |content| {
                    content
                        .backup_and_sync
                        .as_ref()?
                        .categories
                        .as_ref()?
                        .$category
                        .as_ref()
                },
                write: |content, value, _| {
                    content
                        .backup_and_sync
                        .get_or_insert_default()
                        .categories
                        .get_or_insert_default()
                        .$category = value;
                },
            }),
            metadata: None,
            files: USER,
        })
    };
}

pub(crate) fn backup_and_sync_page() -> SettingsPage {
    let items = [
        SettingsPageItem::SectionHeader("Archive"),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Enable Backup and Sync",
            description: "Keep the settings of your computers the same through one archive file. The newest change wins. Passwords, API keys, connections and paths of this computer are never stored in it.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("backup_and_sync.enabled"),
                pick: |content| content.backup_and_sync.as_ref()?.enabled.as_ref(),
                write: |content, value, _| {
                    content.backup_and_sync.get_or_insert_default().enabled = value;
                },
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Archive Path",
            description: "The full path of the archive, for example in a folder that a cloud service keeps on all your computers. Use the same archive on each of them.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some("backup_and_sync.path"),
                pick: |content| {
                    content
                        .backup_and_sync
                        .as_ref()
                        .and_then(|content| content.path.as_ref())
                        .or(Some(&NO_PATH))
                },
                write: |content, value, _| set_path(content, value),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some("D:\\Cloud\\feather-settings.zip"),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Status",
            description: "When the settings were last synced, and what keeps them from being synced.",
            field: Box::new(SettingField {
                organization_override: None,
                json_path: None,
                pick: |_| Some(&BackupAndSyncStatus),
                write: |_, _, _| {},
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SectionHeader("What to Sync"),
        category_item!(
            "User Interface",
            "Themes, fonts, window layout, tabs and tool windows.",
            "backup_and_sync.categories.ui",
            ui
        ),
        category_item!(
            "Keymap",
            "The keymap and its copies, the base keymap, and Vim and Helix mode.",
            "backup_and_sync.categories.keymap",
            keymap
        ),
        category_item!(
            "Code Editing",
            "Indentation, formatting, completion, language settings and snippets.",
            "backup_and_sync.categories.code_editing",
            code_editing
        ),
        category_item!(
            "Tools",
            "Terminal, version control, debugger, AI and task settings. Tasks and debug configurations that set environment variables stay on this computer.",
            "backup_and_sync.categories.tools",
            tools
        ),
        category_item!(
            "Extensions",
            "Which extensions are installed and updated automatically.",
            "backup_and_sync.categories.extensions",
            extensions
        ),
        category_item!(
            "System",
            "Start, saving, updates, windows, and which files are scanned.",
            "backup_and_sync.categories.system",
            system
        ),
    ];
    SettingsPage {
        title: SETTINGS_PAGE,
        items: Box::new(items),
    }
}

fn set_path(content: &mut SettingsContent, path: Option<BackupAndSyncPath>) {
    content.backup_and_sync.get_or_insert_default().path =
        path.filter(|path| !path.0.trim().is_empty());
}

pub(crate) fn render_backup_and_sync_path(
    field: SettingField<BackupAndSyncPath>,
    file: SettingsUiFile,
    metadata: Option<&SettingsFieldMetadata>,
    title: &'static str,
    description: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    h_flex()
        .gap_2()
        .child(render_text_field(
            field,
            file,
            metadata,
            title,
            description,
            window,
            cx,
        ))
        .child(
            Button::new("choose-archive-folder", "Choose Folder\u{2026}")
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Medium)
                .tab_index(0_isize)
                .aria_description(
                    "Chooses the folder of the archive. An archive that is already in it is used.",
                )
                .on_click(|_, _, cx| choose_folder(cx)),
        )
        .into_any_element()
}

fn choose_folder(cx: &mut App) {
    let folders = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Use This Folder".into()),
    });
    let fs = <dyn Fs>::global(cx);
    cx.spawn(async move |cx| {
        let folder = folders
            .await??
            .and_then(|folders| folders.into_iter().next());
        if let Some(folder) = folder {
            let path = folder
                .join(ARCHIVE_FILE_NAME)
                .to_string_lossy()
                .into_owned();
            cx.update(|cx| {
                SettingsStore::global(cx).update_settings_file(fs, move |content, _| {
                    set_path(content, Some(BackupAndSyncPath(path)));
                });
            });
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

pub(crate) fn render_backup_and_sync_status(cx: &mut Context<SettingsWindow>) -> Stateful<Div> {
    let sync = BackupAndSync::global(cx);
    let (status, can_sync) = sync
        .as_ref()
        .map(|sync| {
            let sync = sync.read(cx);
            (sync.status().clone(), sync.can_sync())
        })
        .unwrap_or_default();

    v_flex()
        .id("backup-and-sync-status")
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .child(
                    v_flex().child(Label::new("Status")).child(
                        Label::new(summary(&status, can_sync))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
                .child(
                    Button::new("sync-now", "Sync Now")
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Medium)
                        .tab_index(0_isize)
                        .disabled(!can_sync || status.is_syncing)
                        .on_click(|_, _, cx| {
                            if let Some(sync) = BackupAndSync::global(cx) {
                                sync.update(cx, |sync, cx| {
                                    sync.sync_now(cx);
                                });
                            }
                        }),
                ),
        )
        .map(|this| match (&status.question, &status.problem) {
            (Some(archive), _) => {
                let devices = match archive.devices.as_slice() {
                    [] => "another computer".to_string(),
                    devices => devices.join(", "),
                };
                let question = format!(
                    "There is already an archive at this path, last changed {} by {devices}. Which settings do you want on all computers? The other ones are replaced.",
                    format_time(archive.changed_at),
                );
                this.child(
                    Banner::new()
                        .severity(Severity::Info)
                        .child(Label::new(question).size(LabelSize::Small)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(winner_button(
                            "use-archive",
                            "Use the Settings in the Archive",
                            Winner::Archive,
                            status.is_syncing,
                        ))
                        .child(winner_button(
                            "use-this-computer",
                            "Use the Settings of This Computer",
                            Winner::ThisComputer,
                            status.is_syncing,
                        )),
                )
            }
            (None, Some(problem)) => this.child(
                Banner::new()
                    .severity(Severity::Warning)
                    .child(Label::new(problem.clone()).size(LabelSize::Small)),
            ),
            (None, None) => this,
        })
        .children(
            status
                .kept_back
                .iter()
                .take(SHOWN_KEPT_BACK_ITEMS)
                .map(|item| {
                    Label::new(format!(
                        "{} stays on this computer, because {}.",
                        item.name,
                        item.reason.description()
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                }),
        )
        .when(status.kept_back.len() > SHOWN_KEPT_BACK_ITEMS, |this| {
            this.child(
                Label::new(format!(
                    "{} more stay on this computer for similar reasons.",
                    status.kept_back.len() - SHOWN_KEPT_BACK_ITEMS
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
        })
}

fn winner_button(
    id: &'static str,
    label: &'static str,
    winner: Winner,
    is_syncing: bool,
) -> Button {
    Button::new(id, label)
        .style(ButtonStyle::Outlined)
        .size(ButtonSize::Medium)
        .tab_index(0_isize)
        .disabled(is_syncing)
        .on_click(move |_, _, cx| {
            if let Some(sync) = BackupAndSync::global(cx) {
                sync.update(cx, |sync, cx| sync.choose(winner, cx));
            }
        })
}

fn summary(status: &SyncStatus, can_sync: bool) -> String {
    if status.is_syncing {
        "Syncing\u{2026}".to_string()
    } else if let Some(time) = status.last_synced_at.filter(|_| can_sync) {
        format!("Last synced: {}", format_time(time))
    } else if can_sync {
        "Not synced yet".to_string()
    } else {
        "Not in use".to_string()
    }
}

fn format_time(time: SystemTime) -> String {
    time_format::format_localized_timestamp(
        OffsetDateTime::from(time),
        OffsetDateTime::now_utc(),
        UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
        time_format::TimestampFormat::EnhancedAbsolute,
    )
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::TestAppContext;
    use std::path::PathBuf;

    use super::*;

    #[gpui::test]
    async fn test_choosing_a_folder_sets_the_path_of_the_archive(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(paths::config_dir())
            .await
            .expect("config directory");
        fs.insert_file(paths::settings_file(), b"{ \"tab_size\": 3 }".to_vec())
            .await;
        cx.update(|cx| {
            <dyn Fs>::set_global(fs, cx);
            settings::init(cx);
        });

        cx.update(choose_folder);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files);
            Some(vec![PathBuf::from("cloud")])
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let content = SettingsStore::global(cx)
                .raw_user_settings()
                .and_then(|settings| settings.content.backup_and_sync.clone())
                .expect("settings of Backup and Sync");
            let expected = PathBuf::from("cloud").join(ARCHIVE_FILE_NAME);
            assert_eq!(
                content.path.map(|path| PathBuf::from(path.0)),
                Some(expected)
            );
            // Choosing a folder does not switch anything on.
            assert_eq!(content.enabled, None);
        });
    }

    #[test]
    fn test_an_empty_path_is_no_path() {
        let mut content = SettingsContent::default();
        set_path(&mut content, Some(BackupAndSyncPath("  ".into())));
        assert_eq!(
            content.backup_and_sync.expect("settings").path,
            None::<BackupAndSyncPath>
        );
    }
}
