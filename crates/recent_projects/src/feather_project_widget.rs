//! The project widget of a JetBrains IDE: "New Project…", "Open…" and "Clone Repository…" over
//! the open and the recent projects, and the icon of each project, its initials on a color that
//! follows from its name.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use gpui::{Action as _, App, FontWeight, Rems, SharedString, WeakEntity, Window, rgb};
use project::DirectoryLister;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{
    MultiWorkspace, OpenMode, OpenOptions, Workspace, WorkspaceMatching,
    notifications::DetachAndPromptErr as _,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectWidgetAction {
    NewProject,
    Open,
    CloneRepository,
}

impl ProjectWidgetAction {
    pub const ALL: [Self; 3] = [Self::NewProject, Self::Open, Self::CloneRepository];

    pub fn label(self) -> &'static str {
        match self {
            Self::NewProject => "New Project…",
            Self::Open => "Open…",
            Self::CloneRepository => "Clone Repository…",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::NewProject => IconName::Plus,
            Self::Open => IconName::FolderOpen,
            Self::CloneRepository => IconName::GitBranch,
        }
    }

    pub fn run(
        self,
        workspace: WeakEntity<Workspace>,
        create_new_window: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        match self {
            Self::NewProject => new_project(workspace, create_new_window, window, cx),
            Self::Open => window.dispatch_action(
                workspace::Open {
                    create_new_window: Some(create_new_window),
                }
                .boxed_clone(),
                cx,
            ),
            Self::CloneRepository => window.dispatch_action(git::Clone.boxed_clone(), cx),
        }
    }
}

/// The white of the initials, over every color of an icon.
const INITIALS_COLOR: u32 = 0xffffff;

/// Nine colors that the white initials can be read on.
const ICON_COLORS: [u32; 9] = [
    0x1e64c8, 0x7b3fbf, 0xb0306f, 0xb23b2e, 0x9a5200, 0x7a6200, 0x2e7d32, 0x00756b, 0x4a58b8,
];

/// The color of a project, the same for one name on each computer and in each version.
fn icon_color(name: &str) -> u32 {
    // FNV-1a, because the hasher of the standard library may change between versions.
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    ICON_COLORS
        .get(hash as usize % ICON_COLORS.len())
        .copied()
        .unwrap_or(0x1e64c8)
}

/// Two letters, as a JetBrains IDE takes them: the capitals of a name written as "MyProject", or
/// the first letters of its first and last word.
fn initials(name: &str) -> String {
    let capitals: String = name
        .chars()
        .skip_while(|character| !character.is_alphabetic())
        .take_while(|character| character.is_alphanumeric())
        .enumerate()
        .filter(|(index, character)| *index == 0 || character.is_uppercase())
        .map(|(_, character)| character)
        .take(2)
        .collect();
    if capitals.chars().count() == 2 {
        return capitals.to_uppercase();
    }
    for separator in [' ', ',', '-', '_', '.'] {
        let mut words = name
            .split(separator)
            .filter_map(|word| word.chars().find(|character| character.is_alphanumeric()));
        if let Some(first) = words.next()
            && let Some(last) = words.next_back()
        {
            return [first, last].into_iter().collect::<String>().to_uppercase();
        }
    }
    capitals.to_uppercase()
}

/// The name under which a project shows: that of its first folder.
pub fn project_name<'a>(mut paths: impl Iterator<Item = &'a PathBuf>) -> SharedString {
    paths
        .next()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .into()
}

/// The icon of a project.
pub fn project_icon(name: &str) -> impl IntoElement + use<> {
    project_square(name, rems_from_px(18_f32), LabelSize::XSmall)
}

/// The icon of a project in another size, with the same color and letters.
pub fn project_square(name: &str, size: Rems, label_size: LabelSize) -> impl IntoElement + use<> {
    let initials = initials(name);
    div()
        .debug_selector({
            let initials = initials.clone();
            move || format!("project_icon_{initials}")
        })
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(size)
        .rounded_sm()
        .bg(rgb(icon_color(name)))
        .child(
            Label::new(initials)
                .size(label_size)
                .weight(FontWeight::BOLD)
                .color(Color::Custom(rgb(INITIALS_COLOR).into())),
        )
}

/// Asks for the folder of the new project, makes it and opens it.
fn new_project(
    workspace: WeakEntity<Workspace>,
    create_new_window: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let handle = window.window_handle().downcast::<MultiWorkspace>();
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    // Deferred, so that the list that the entry was chosen from has closed.
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| {
            let app_state = workspace.app_state().clone();
            let lister = DirectoryLister::Local(workspace.project().clone(), app_state.fs.clone());
            let chosen =
                workspace.prompt_for_new_path(lister, Some("untitled".to_string()), window, cx);
            cx.spawn_in(window, async move |_, cx| {
                let Some(path) = chosen
                    .await
                    .log_err()
                    .flatten()
                    .and_then(|paths| paths.into_iter().next())
                else {
                    return Result::<()>::Ok(());
                };
                // A folder that is there already is opened as it is.
                app_state
                    .fs
                    .create_dir(&path)
                    .await
                    .with_context(|| format!("Cannot make the folder {}", path.display()))?;
                let paths = vec![path];
                match handle {
                    Some(handle) if !create_new_window => {
                        handle
                            .update(cx, |multi_workspace, window, cx| {
                                multi_workspace.open_project_from_ui(paths, window, cx)
                            })?
                            .await?;
                    }
                    _ => {
                        cx.update(|_, cx| {
                            workspace::open_paths(
                                &paths,
                                app_state,
                                OpenOptions {
                                    open_mode: OpenMode::NewWindow,
                                    workspace_matching: WorkspaceMatching::None,
                                    ..OpenOptions::default()
                                },
                                cx,
                            )
                        })?
                        .await?;
                    }
                }
                Ok(())
            })
            .detach_and_prompt_err(
                "Failed to make the project",
                window,
                cx,
                |_, _, _| None,
            );
        });
    });
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use serde_json::json;
    use util::path;
    use workspace::{AppState, open_paths};

    use super::*;

    #[gpui::test]
    async fn new_project_makes_the_folder_and_opens_it(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            crate::init(cx);
            editor::init(cx);
            app_state
        });
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/initial"), json!({ "a.txt": "" }))
            .await;
        cx.update(|cx| {
            open_paths(
                &[PathBuf::from(path!("/initial"))],
                app_state.clone(),
                OpenOptions::default(),
                cx,
            )
        })
        .await
        .expect("the first project opens");
        let multi_workspace = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<MultiWorkspace>())
                .expect("there is a window")
        });
        cx.run_until_parked();

        multi_workspace
            .update(cx, |multi_workspace, window, cx| {
                let workspace = multi_workspace.workspace().downgrade();
                ProjectWidgetAction::NewProject.run(workspace, false, window, cx);
            })
            .expect("the window is open");
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(PathBuf::from(path!("/made"))));
        cx.run_until_parked();

        assert!(
            app_state
                .fs
                .is_dir(std::path::Path::new(path!("/made")))
                .await
        );
        let is_open = multi_workspace
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace.workspaces().any(|workspace| {
                    workspace
                        .read(cx)
                        .project()
                        .read(cx)
                        .visible_worktrees(cx)
                        .any(|worktree| {
                            worktree.read(cx).abs_path().as_ref()
                                == std::path::Path::new(path!("/made"))
                        })
                })
            })
            .expect("the window is open");
        assert!(is_open);
    }

    #[test]
    fn takes_the_initials_of_a_name() {
        for (name, expected) in [
            ("MyProject", "MP"),
            ("my-project", "MP"),
            ("web_shop_admin", "WA"),
            ("notes", "N"),
            ("", ""),
        ] {
            assert_eq!(initials(name), expected, "{name}");
        }
    }

    #[test]
    fn keeps_the_color_of_a_name_and_the_initials_readable() {
        assert_eq!(icon_color("notes"), icon_color("notes"));
        let luminance = |color: u32| {
            let channel = |shift: u32| {
                let value = ((color >> shift) & 0xff) as f32 / 255.;
                if value <= 0.040_45 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        for color in ICON_COLORS {
            let contrast = (luminance(INITIALS_COLOR) + 0.05) / (luminance(color) + 0.05);
            assert!(contrast >= 4.5, "{color:06x} has a contrast of {contrast}");
        }
    }
}
