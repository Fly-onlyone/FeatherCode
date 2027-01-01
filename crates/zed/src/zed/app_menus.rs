use gpui::{App, Menu, MenuItem, OsAction};
use project::DisableAiSettings;
use release_channel::ReleaseChannel;
use settings::{ProjectFolder, Settings};
use terminal_view::terminal_panel;
use zed_actions::{Quit, assistant, debug_panel, dev, git_panel, project_panel};

use super::feather_view_menu;

pub fn app_menus(cx: &mut App) -> Vec<Menu> {
    // Feather: the menus of JetBrains IDEs, in their order, with what Feather has a function for.
    let mut tool_windows = vec![
        MenuItem::action("Project", project_panel::ToggleFocus),
        MenuItem::action("Commit", git_panel::ToggleFocus),
        MenuItem::action("Structure", outline_panel::ToggleFocus),
        MenuItem::action("Bookmarks", feather_bookmarks::ToggleFocus),
        MenuItem::separator(),
        MenuItem::action("Run", feather_run_window::ToggleFocus),
        MenuItem::action("Debug", debug_panel::ToggleFocus),
        MenuItem::action("Terminal", terminal_panel::Toggle),
        MenuItem::action("Git", git_ui::feather_git_window::ToggleFocus),
        MenuItem::action("TODO", feather_todo::ToggleFocus),
        // Feather: the Find and Problems tool windows.
        MenuItem::action("Find", feather_find::ToggleFocus),
        MenuItem::action("Problems", feather_problems::ToggleFocus),
        MenuItem::action("Database", feather_database_ui::ToggleFocus),
        MenuItem::action("HTTP Client", feather_http_ui::ToggleFocus),
        // Feather: the list of balloons and toasts.
        MenuItem::action("Notifications", feather_notifications::ToggleFocus),
    ];
    // Feather: no Collab Panel entry, collaboration is not initialised.
    if !DisableAiSettings::get_global(cx).disable_ai {
        // Feather: sessions are tabs, and their list is a tool window.
        tool_windows.push(if workspace::session_tabs_enabled(cx) {
            MenuItem::action(
                "Agent Sessions",
                zed_actions::feather_agent_sessions::ToggleFocus,
            )
        } else {
            MenuItem::action("Agent Panel", assistant::ToggleFocus)
        });
    }

    let mut view_items = vec![
        MenuItem::submenu(Menu {
            name: "Tool Windows".into(),
            disabled: false,
            items: tool_windows,
        }),
        MenuItem::submenu(Menu {
            name: "Appearance".into(),
            disabled: false,
            items: feather_view_menu::appearance_items(cx)
                .into_iter()
                .chain([
                    MenuItem::separator(),
                    // Feather: the zoom of the whole window, then that of the code alone.
                    MenuItem::action("Zoom In", zed_actions::ZoomIdeIn),
                    MenuItem::action("Zoom Out", zed_actions::ZoomIdeOut),
                    MenuItem::action("Reset Zoom", zed_actions::ResetIdeZoom),
                    MenuItem::separator(),
                    MenuItem::action(
                        "Increase Code Font Size",
                        zed_actions::IncreaseBufferFontSize { persist: false },
                    ),
                    MenuItem::action(
                        "Decrease Code Font Size",
                        zed_actions::DecreaseBufferFontSize { persist: false },
                    ),
                    MenuItem::action(
                        "Reset Code Font Size",
                        zed_actions::ResetBufferFontSize { persist: false },
                    ),
                    MenuItem::action(
                        "Reset All Zoom",
                        zed_actions::ResetAllZoom { persist: false },
                    ),
                    MenuItem::separator(),
                    MenuItem::action("Toggle Left Tool Windows", workspace::ToggleLeftDock),
                    MenuItem::action("Toggle Right Tool Windows", workspace::ToggleRightDock),
                    MenuItem::action("Toggle Bottom Tool Windows", workspace::ToggleBottomDock),
                    MenuItem::action("Toggle All Tool Windows", workspace::ToggleAllDocks),
                ])
                .collect(),
        }),
        MenuItem::submenu(Menu {
            name: "Active Editor".into(),
            disabled: false,
            items: feather_view_menu::active_editor_items(),
        }),
        MenuItem::separator(),
        MenuItem::action("Quick Documentation", editor::actions::Hover),
        MenuItem::action("Parameter Info", editor::actions::ShowSignatureHelp),
        MenuItem::separator(),
        MenuItem::action("Recent Files", feather_search::ToggleRecentFiles),
        MenuItem::action("Recent Locations", feather_editor::ToggleRecentLocations),
    ];

    if ReleaseChannel::try_global(cx) == Some(ReleaseChannel::Dev) {
        view_items.push(MenuItem::separator());
        view_items.push(MenuItem::action(
            "Toggle GPUI Inspector",
            dev::ToggleInspector,
        ));
    }

    // Feather: `.idea/feather.xml` holds both, so no item can name a file of its own.
    let (edit_tasks, edit_debug) = match ProjectFolder::get(cx) {
        ProjectFolder::Zed => ("Edit tasks.json…", "Edit debug.json…"),
        ProjectFolder::Idea => ("Edit Tasks…", "Edit Debug Configurations…"),
    };

    let mut menus = vec![
        Menu {
            name: "File".into(),
            disabled: false,
            items: vec![
                MenuItem::action("New", workspace::NewFile),
                // Feather: the templates of `feather_welcome`.
                MenuItem::action("New Project…", zed_actions::feather_project::NewProject),
                // Feather: the scratch files and file templates of `feather_templates`.
                MenuItem::action("New Scratch File", feather_templates::NewScratchFile),
                MenuItem::action("New HTTP Request", feather_http_ui::NewRequest),
                MenuItem::action("Scratch Files", feather_templates::ShowScratchFiles),
                MenuItem::action("New Window", workspace::NewWindow),
                MenuItem::separator(),
                #[cfg(not(target_os = "macos"))]
                MenuItem::action("Open File...", workspace::OpenFiles),
                MenuItem::action(
                    if cfg!(not(target_os = "macos")) {
                        "Open Folder..."
                    } else {
                        "Open…"
                    },
                    workspace::Open::default(),
                ),
                MenuItem::action("Open Recent…", zed_actions::OpenRecent::default()),
                MenuItem::action("Open Remote…", zed_actions::OpenRemote::default()),
                MenuItem::action("Add Folder to Project…", workspace::AddFolderToProject),
                MenuItem::action("Close Project", workspace::CloseProject),
                MenuItem::separator(),
                MenuItem::submenu(Menu::new("Settings").items([
                    MenuItem::action("Open Settings", zed_actions::OpenSettings),
                    MenuItem::action("Open Settings File", super::OpenSettingsFile),
                    MenuItem::action("Open Project Settings", zed_actions::OpenProjectSettings),
                    MenuItem::action("Open Project Settings File", super::OpenProjectSettingsFile),
                    MenuItem::action("Open Default Settings", super::OpenDefaultSettings),
                    MenuItem::separator(),
                    MenuItem::action("Open Keymap", zed_actions::OpenKeymap),
                    MenuItem::action("Open Keymap File", zed_actions::OpenKeymapFile),
                    MenuItem::action("Open Default Key Bindings", zed_actions::OpenDefaultKeymap),
                    MenuItem::separator(),
                    MenuItem::action(
                        "Select Theme...",
                        zed_actions::theme_selector::Toggle::default(),
                    ),
                    MenuItem::action(
                        "Select Icon Theme...",
                        zed_actions::icon_theme_selector::Toggle::default(),
                    ),
                ])),
                MenuItem::separator(),
                MenuItem::action("Save", workspace::Save { save_intent: None }),
                MenuItem::action("Save As…", workspace::SaveAs),
                MenuItem::action("Save All", workspace::SaveAll { save_intent: None }),
                MenuItem::separator(),
                MenuItem::action(
                    "Close Editor",
                    workspace::CloseActiveItem {
                        save_intent: None,
                        close_pinned: true,
                    },
                ),
                MenuItem::action("Close Window", workspace::CloseWindow),
                MenuItem::separator(),
                #[cfg(target_os = "macos")]
                MenuItem::os_submenu("Services", gpui::SystemMenuType::Services),
                #[cfg(target_os = "macos")]
                MenuItem::action("Hide Feather", super::Hide),
                #[cfg(target_os = "macos")]
                MenuItem::action("Hide Others", super::HideOthers),
                #[cfg(target_os = "macos")]
                MenuItem::action("Show All", super::ShowAll),
                MenuItem::action("Exit", Quit),
            ],
        },
        Menu {
            name: "Edit".into(),
            disabled: false,
            items: vec![
                MenuItem::os_action("Undo", editor::actions::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", editor::actions::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", editor::actions::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", editor::actions::Copy, OsAction::Copy),
                MenuItem::action("Copy and Trim", editor::actions::CopyAndTrim),
                MenuItem::os_action("Paste", editor::actions::Paste, OsAction::Paste),
                MenuItem::action("Paste from History…", feather_editor::PasteFromHistory),
                MenuItem::separator(),
                MenuItem::submenu(Menu::new("Find").items([
                    MenuItem::action("Find…", search::buffer_search::Deploy::find()),
                    MenuItem::action("Replace…", search::buffer_search::Deploy::replace()),
                    MenuItem::separator(),
                    MenuItem::action("Find in Files…", workspace::DeploySearch::default()),
                    // Feather: Replace in Files, in the popup of Find in Files.
                    MenuItem::action("Replace in Files…", search::text_finder::ReplaceInFiles),
                ])),
                MenuItem::separator(),
                MenuItem::os_action(
                    "Select All",
                    editor::actions::SelectAll,
                    OsAction::SelectAll,
                ),
                MenuItem::action("Extend Selection", editor::actions::SelectLargerSyntaxNode),
                MenuItem::action("Shrink Selection", editor::actions::SelectSmallerSyntaxNode),
                MenuItem::action("Select Next Sibling", editor::actions::SelectNextSyntaxNode),
                MenuItem::action(
                    "Select Previous Sibling",
                    editor::actions::SelectPreviousSyntaxNode,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    "Add Cursor Above",
                    editor::actions::AddSelectionAbove {
                        skip_soft_wrap: true,
                    },
                ),
                MenuItem::action(
                    "Add Cursor Below",
                    editor::actions::AddSelectionBelow {
                        skip_soft_wrap: true,
                    },
                ),
                MenuItem::action(
                    "Add Selection for Next Occurrence",
                    editor::actions::SelectNext {
                        replace_newest: false,
                    },
                ),
                MenuItem::action(
                    "Add Selection for Previous Occurrence",
                    editor::actions::SelectPrevious {
                        replace_newest: false,
                    },
                ),
                MenuItem::action("Select All Occurrences", editor::actions::SelectAllMatches),
                MenuItem::separator(),
                MenuItem::action(
                    "Duplicate Line or Selection",
                    editor::actions::DuplicateSelection,
                ),
                MenuItem::action("Join Lines", editor::actions::JoinLines),
                MenuItem::action("Toggle Case", editor::actions::ToggleCase),
                MenuItem::action("Split Line", feather_editor::SplitLine),
                MenuItem::action("Start New Line", editor::actions::NewlineBelow),
            ],
        },
        Menu {
            name: "View".into(),
            disabled: false,
            items: view_items,
        },
        Menu {
            name: "Navigate".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Back", workspace::GoBack),
                MenuItem::action("Forward", workspace::GoForward),
                MenuItem::separator(),
                MenuItem::action("Search Everywhere", feather_search::ToggleSearchEverywhere),
                MenuItem::action("File…", workspace::ToggleFileFinder::default()),
                // MenuItem::action("Go to Symbol in Project", project_symbols::Toggle),
                MenuItem::action("File Structure", zed_actions::outline::ToggleOutline),
                MenuItem::action("Line:Column…", editor::actions::ToggleGoToLine),
                MenuItem::separator(),
                MenuItem::action(
                    "Declaration or Usages",
                    editor::actions::GoToDefinition::default(),
                ),
                MenuItem::action("Declaration", editor::actions::GoToDeclaration::default()),
                MenuItem::action(
                    "Implementation(s)",
                    editor::actions::GoToImplementation::default(),
                ),
                MenuItem::action(
                    "Type Declaration",
                    editor::actions::GoToTypeDefinition::default(),
                ),
                MenuItem::action("Super Method", feather_editor::GoToSuperMethod),
                MenuItem::action("Find Usages", editor::actions::FindAllReferences::default()),
                MenuItem::action("Show Incoming Calls", call_hierarchy::ShowIncomingCalls),
                MenuItem::action("Show Outgoing Calls", call_hierarchy::ShowOutgoingCalls),
                MenuItem::separator(),
                MenuItem::action(
                    "Next Highlighted Error",
                    editor::actions::GoToDiagnostic::default(),
                ),
                MenuItem::action(
                    "Previous Highlighted Error",
                    editor::actions::GoToPreviousDiagnostic::default(),
                ),
                MenuItem::action("Next Change", editor::actions::GoToHunk),
                MenuItem::action("Previous Change", editor::actions::GoToPreviousHunk),
            ],
        },
        Menu {
            name: "Code".into(),
            disabled: false,
            items: vec![
                MenuItem::action(
                    "Show Context Actions",
                    editor::actions::ToggleCodeActions::default(),
                ),
                MenuItem::action("Surround With…", feather_editor::SurroundWith),
                MenuItem::action("Insert Live Template…", feather_editor::InsertLiveTemplate),
                MenuItem::action("Code Completion", editor::actions::ShowCompletions),
                MenuItem::action(
                    "Complete Current Statement",
                    feather_editor::CompleteStatement,
                ),
                MenuItem::separator(),
                MenuItem::submenu(Menu::new("Folding").items([
                    MenuItem::action("Expand", editor::actions::UnfoldLines),
                    MenuItem::action("Collapse", editor::actions::Fold),
                    MenuItem::action("Expand All", editor::actions::UnfoldAll),
                    MenuItem::action("Collapse All", editor::actions::FoldAll),
                ])),
                MenuItem::separator(),
                MenuItem::action(
                    "Comment with Line Comment",
                    editor::actions::ToggleComments::default(),
                ),
                MenuItem::action(
                    "Comment with Block Comment",
                    editor::actions::ToggleBlockComments,
                ),
                MenuItem::separator(),
                MenuItem::action("Reformat Code", editor::actions::Format),
                MenuItem::action("Optimize Imports", editor::actions::OrganizeImports),
                MenuItem::separator(),
                MenuItem::action("Move Statement Down", feather_editor::MoveStatementDown),
                MenuItem::action("Move Statement Up", feather_editor::MoveStatementUp),
                MenuItem::action("Move Line Down", editor::actions::MoveLineDown),
                MenuItem::action("Move Line Up", editor::actions::MoveLineUp),
            ],
        },
        Menu {
            name: "Refactor".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Refactor This…", feather_editor::RefactorThis),
                MenuItem::action("Rename…", editor::actions::Rename),
                MenuItem::separator(),
                MenuItem::submenu(Menu::new("Extract").items([
                    MenuItem::action("Variable…", feather_editor::ExtractVariable),
                    MenuItem::action("Constant…", feather_editor::ExtractConstant),
                    MenuItem::action("Parameter…", feather_editor::ExtractParameter),
                    MenuItem::action("Method…", feather_editor::ExtractMethod),
                ])),
                MenuItem::action("Inline…", feather_editor::Inline),
            ],
        },
        Menu {
            name: "Run".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Run", feather_run::RunSelected),
                MenuItem::action("Debug", feather_run::DebugSelected),
                MenuItem::action("Run…", feather_run::ToggleConfigurationList),
                MenuItem::action("Edit Configurations…", feather_run::EditConfigurations),
                MenuItem::separator(),
                MenuItem::action(
                    "Run Task…",
                    zed_actions::Spawn::ViaModal {
                        reveal_target: None,
                    },
                ),
                MenuItem::action("Start Debugger", debugger_ui::Start),
                MenuItem::action(edit_tasks, zed_actions::OpenProjectTasks),
                MenuItem::action(edit_debug, zed_actions::OpenProjectDebugTasks),
                MenuItem::separator(),
                MenuItem::action("Stop", feather_shell::Stop),
                MenuItem::action("Resume Program", debugger_ui::Continue),
                MenuItem::action("Step Over", debugger_ui::StepOver),
                MenuItem::action("Step Into", debugger_ui::StepInto),
                MenuItem::action("Step Out", debugger_ui::StepOut),
                MenuItem::separator(),
                MenuItem::action("Toggle Line Breakpoint", editor::actions::ToggleBreakpoint),
                MenuItem::action("Edit Breakpoint", editor::actions::EditLogBreakpoint),
                MenuItem::action("Clear All Breakpoints", debugger_ui::ClearAllBreakpoints),
            ],
        },
        Menu {
            name: "Tools".into(),
            disabled: false,
            items: vec![
                MenuItem::action(
                    "Save File as Template…",
                    feather_templates::SaveFileAsTemplate,
                ),
                feather_http_ui::tools_menu(),
                #[cfg(not(target_os = "windows"))]
                MenuItem::action("Install CLI", install_cli::InstallCliBinary),
            ],
        },
        Menu {
            name: "Git".into(),
            disabled: false,
            items: git_menu(),
        },
        Menu {
            name: "Window".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Minimize", super::Minimize),
                MenuItem::action("Zoom", super::Zoom),
                MenuItem::separator(),
                MenuItem::submenu(Menu::new("Editor Tabs").items([
                    MenuItem::action("Split Up", workspace::SplitUp::default()),
                    MenuItem::action("Split Down", workspace::SplitDown::default()),
                    MenuItem::action("Split Left", workspace::SplitLeft::default()),
                    MenuItem::action("Split Right", workspace::SplitRight::default()),
                ])),
                MenuItem::separator(),
            ],
        },
        Menu {
            name: "Help".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Find Action…", zed_actions::command_palette::Toggle),
                MenuItem::separator(),
                MenuItem::action(
                    "Documentation",
                    super::OpenBrowser {
                        url: util::feather_guide::GUIDE_URL.into(),
                    },
                ),
                MenuItem::action(
                    "View Release Notes Locally",
                    auto_update_ui::ViewReleaseNotesLocally,
                ),
                MenuItem::action("Show Welcome", onboarding::ShowWelcome),
                MenuItem::separator(),
                MenuItem::action("File Bug Report...", zed_actions::feedback::FileBugReport),
                MenuItem::action("Request Feature...", zed_actions::feedback::RequestFeature),
                MenuItem::action("Feather Repository", feedback::OpenZedRepo),
                MenuItem::separator(),
                MenuItem::action("View Telemetry", zed_actions::OpenTelemetryLog),
                MenuItem::action("View Dependency Licenses", zed_actions::OpenLicenses),
                MenuItem::separator(),
                MenuItem::action("Check for Updates", auto_update::Check),
                MenuItem::action("Show Tray Icon", feather_shell::ShowTrayIcon),
                MenuItem::action("About Feather", zed_actions::About),
            ],
        },
    ];

    // Feather: remote projects are off.
    if !util::REMOTE_PROJECTS_ENABLED {
        let open_remote = zed_actions::OpenRemote::default();
        for menu in &mut menus {
            menu.items.retain(|item| {
                !matches!(item, MenuItem::Action { action, .. } if action.partial_eq(&open_remote))
            });
        }
    }
    menus
}

/// Feather: the Git menu of JetBrains IDEs.
fn git_menu() -> Vec<MenuItem> {
    use git_ui::{
        feather_branches_dialogs as dialogs,
        feather_remotes::ManageRemotes,
        feather_update::{UpdateProject, UpdateProjectOptions},
    };

    vec![
        MenuItem::action("Commit…", git_ui::git_panel::FocusEditor),
        MenuItem::action("Push…", git::Push),
        MenuItem::action("Update Project…", UpdateProject),
        MenuItem::action("Update Project Options…", UpdateProjectOptions),
        MenuItem::action("Pull…", git::Pull),
        MenuItem::action("Fetch", git::Fetch),
        MenuItem::separator(),
        MenuItem::action("Merge…", dialogs::MergeBranch),
        MenuItem::action("Rebase…", dialogs::RebaseBranch),
        MenuItem::action("Interactively Rebase…", dialogs::InteractiveRebase),
        MenuItem::action(
            "Resolve Conflicts…",
            zed_actions::feather_merge::ShowConflicts,
        ),
        MenuItem::separator(),
        MenuItem::action("Branches…", zed_actions::git::Branch),
        MenuItem::action("New Branch…", dialogs::NewBranch),
        MenuItem::action("New Tag…", git::CreateTagAtHead),
        MenuItem::action("Reset HEAD…", dialogs::ResetHead),
        MenuItem::separator(),
        MenuItem::action("New Worktree…", dialogs::NewWorktree),
        MenuItem::separator(),
        MenuItem::action("Show Git Log", git_ui::git_graph::Open),
        MenuItem::submenu(Menu::new("Patch").items([
            MenuItem::action("Create Patch from Local Changes…", feather_vcs::CreatePatch),
            MenuItem::action("Apply Patch…", feather_vcs::ApplyPatch),
            MenuItem::action(
                "Apply Patch from Clipboard…",
                feather_vcs::ApplyPatchFromClipboard,
            ),
        ])),
        MenuItem::submenu(Menu::new("Uncommitted Changes").items([
            MenuItem::action("Stash Changes…", git::StashAll),
            MenuItem::action("Unstash Changes…", zed_actions::git::ViewStash),
        ])),
        MenuItem::submenu(Menu::new("Current File").items([
            MenuItem::action("Annotate with Git Blame", git::Blame),
            MenuItem::action("Show Diff", git::OpenFileDiff),
            MenuItem::action("Show History", git::FileHistory),
        ])),
        MenuItem::separator(),
        MenuItem::action("Create Pull Request…", zed_actions::git::CreatePullRequest),
        MenuItem::action("Manage Remotes…", ManageRemotes),
        MenuItem::action("Clone…", git::Clone),
    ]
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    #[gpui::test]
    fn test_no_menu_leads_to_another_computer(cx: &mut TestAppContext) {
        let _app_state = crate::zed::tests::init_test(cx);

        cx.update(|cx| {
            let names = app_menus(cx)
                .into_iter()
                .flat_map(|menu| menu.items)
                .filter_map(|item| match item {
                    MenuItem::Action { name, .. } => Some(name),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(names.iter().any(|name| name.as_ref() == "Open Recent…"));
            assert!(!names.iter().any(|name| name.as_ref() == "Open Remote…"));
        });
    }
}
