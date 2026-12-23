//! The right-click menu of a file, in the order of JetBrains. An entry without a function here is
//! left out.

use editor::{
    Editor,
    actions::{
        Copy, CopyAndTrim, CopyFileLocation, CopyPermalinkToLine, Cut, DiffClipboardWithSelection,
        EvaluateSelectedText, FindAllReferences, Fold, FoldAll, FoldRecursive, GoToDeclaration,
        GoToDefinition, GoToImplementation, GoToTypeDefinition, Paste, Rename, RevealInFileManager,
        RunToCursor, SpawnNearestTask, ToggleCodeActions, UnfoldAll, UnfoldLines, UnfoldRecursive,
    },
    feather_git_menu::{GitMenuTarget, add_git_entries},
};
use gpui::{Action, App, Context, Entity, FocusHandle, Global, Subscription, Window};
use language::{Point, PointUtf16, ToOffset as _};
use project::{DisableAiSettings, feather_local_history};
use ui::{ContextMenu, prelude::*};
use workspace::{Item, OpenInTerminal};
use zed_actions::{
    ShowIncomingCalls, ShowOutgoingCalls,
    agent::AddSelectionToThread,
    local_history,
    preview::{markdown::OpenPreview as OpenMarkdownPreview, svg::OpenPreview as OpenSvgPreview},
};

use crate::{GoToSuperMethod, PasteFromHistory, ToggleColumnMode, refactor};

/// Where an entry that another crate adds appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorMenuSection {
    /// With Run and Debug, under the refactorings.
    Run,
    /// At the end of the Git submenu.
    Git,
}

pub struct EditorMenuEntry {
    pub section: EditorMenuSection,
    pub label: SharedString,
    pub action: Box<dyn Action>,
}

/// Called while the menu is built, with the caret where the click was.
pub type EditorMenuProvider =
    fn(&mut Editor, &mut Window, &mut Context<Editor>) -> Vec<EditorMenuEntry>;

#[derive(Default)]
struct EditorMenuProviders(Vec<EditorMenuProvider>);

impl Global for EditorMenuProviders {}

/// Adds entries to the right-click menu of every file.
pub fn add_editor_menu_entries(provider: EditorMenuProvider, cx: &mut App) {
    cx.default_global::<EditorMenuProviders>().0.push(provider);
}

/// The entries of Run and Debug that this crate knows of.
pub(crate) fn run_entries(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> Vec<EditorMenuEntry> {
    let mut entries = Vec::new();
    let mut add = |label: &'static str, action: Box<dyn Action>| {
        entries.push(EditorMenuEntry {
            section: EditorMenuSection::Run,
            label: label.into(),
            action,
        });
    };

    let display_snapshot = editor.display_snapshot(cx);
    let head = editor.selections.newest::<Point>(&display_snapshot).head();
    let has_runnable = editor
        .buffer()
        .read(cx)
        .text_anchor_for_position(head, cx)
        .is_some_and(|(buffer, position)| {
            let snapshot = buffer.read(cx).snapshot();
            let end = position.to_offset(&snapshot);
            snapshot.runnable_ranges(0..end).next().is_some()
        });
    if has_runnable {
        add("Run", Box::new(SpawnNearestTask::default()));
    }
    if window.is_action_available(&RunToCursor, cx) {
        add("Run to Cursor", Box::new(RunToCursor));
    }
    if has_selected_text(editor, cx) && window.is_action_available(&EvaluateSelectedText, cx) {
        add("Evaluate Expression", Box::new(EvaluateSelectedText));
    }
    entries
}

fn has_selected_text(editor: &mut Editor, cx: &mut Context<Editor>) -> bool {
    let display_snapshot = editor.display_snapshot(cx);
    editor
        .selections
        .all::<PointUtf16>(&display_snapshot)
        .iter()
        .any(|selection| !selection.is_empty())
}

struct MenuFacts {
    has_selections: bool,
    git_target: Option<GitMenuTarget>,
    has_file: bool,
    has_local_history: bool,
    has_ai: bool,
    is_markdown: bool,
    is_svg: bool,
}

fn facts(editor: &mut Editor, cx: &mut Context<Editor>) -> MenuFacts {
    let has_selections = has_selected_text(editor, cx);
    let has_file = editor.target_file_abs_path(cx).is_some();
    let project = editor.project().cloned();
    let git_target = Item::active_project_path(editor, cx)
        .zip(project.as_ref())
        .and_then(|(path, project)| GitMenuTarget::for_path(project.read(cx), &path, cx))
        .map(|target| GitMenuTarget {
            has_selection: has_selections,
            ..target
        });
    let has_local_history = has_file
        && project
            .as_ref()
            .is_some_and(|project| feather_local_history::is_available(project.read(cx), cx));
    let singleton = editor.buffer().read(cx).as_singleton();
    let has_ai = !DisableAiSettings::is_ai_disabled_for_buffer(singleton.as_ref(), cx);
    let is_markdown = singleton
        .as_ref()
        .and_then(|buffer| buffer.read(cx).language())
        .is_some_and(|language| language.name().as_ref() == "Markdown");
    let is_svg = singleton
        .as_ref()
        .and_then(|buffer| buffer.read(cx).file())
        .is_some_and(|file| {
            std::path::Path::new(file.file_name(cx))
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
        });
    MenuFacts {
        has_selections,
        git_target,
        has_file,
        has_local_history,
        has_ai,
        is_markdown,
        is_svg,
    }
}

/// A submenu dispatches its actions where the menu does.
fn in_context(menu: ContextMenu, focus: &Option<FocusHandle>) -> ContextMenu {
    match focus {
        Some(focus) => menu.context(focus.clone()),
        None => menu,
    }
}

pub(crate) fn build(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> Entity<ContextMenu> {
    let facts = facts(editor, cx);
    let providers = cx
        .try_global::<EditorMenuProviders>()
        .map(|providers| providers.0.clone())
        .unwrap_or_default();
    let mut run = Vec::new();
    let mut git = Vec::new();
    for provider in providers {
        for entry in provider(editor, window, cx) {
            match entry.section {
                EditorMenuSection::Run => run.push((entry.label, entry.action)),
                EditorMenuSection::Git => git.push((entry.label, entry.action)),
            }
        }
    }
    let git_entries = std::rc::Rc::new(git);
    let refactorings = refactor::Refactorings::at_caret(editor, cx);
    let focus = window.focused(cx);

    ContextMenu::build(window, cx, |menu, _, _| {
        let submenu_focus = focus.clone();
        let menu = menu
            .on_blur_subscription(Subscription::new(|| {}))
            .action(
                "Show Context Actions",
                Box::new(ToggleCodeActions {
                    deployed_from: None,
                    quick_launch: false,
                }),
            )
            .separator()
            .action("Cut", Box::new(Cut))
            .action("Copy", Box::new(Copy))
            .action("Paste", Box::new(Paste))
            .submenu("Copy / Paste Special", {
                let focus = submenu_focus.clone();
                move |menu, _, _| {
                    in_context(menu, &focus)
                        .action("Copy Reference", Box::new(CopyFileLocation))
                        .action("Copy and Trim", Box::new(CopyAndTrim))
                        .action("Copy Permalink to Line", Box::new(CopyPermalinkToLine))
                        .action("Paste from History\u{2026}", Box::new(PasteFromHistory))
                }
            })
            .action("Column Selection Mode", Box::new(ToggleColumnMode))
            .separator()
            .action("Find Usages", Box::new(FindAllReferences::default()))
            .submenu("Go To", {
                let focus = submenu_focus.clone();
                move |menu, _, _| {
                    in_context(menu, &focus)
                        .action("Declaration or Usages", Box::new(GoToDefinition::default()))
                        .action("Declaration", Box::new(GoToDeclaration::default()))
                        .action("Implementations", Box::new(GoToImplementation::default()))
                        .action("Type Declaration", Box::new(GoToTypeDefinition::default()))
                        .action("Super Method", Box::new(GoToSuperMethod))
                        .separator()
                        .action("Incoming Calls", Box::new(ShowIncomingCalls))
                        .action("Outgoing Calls", Box::new(ShowOutgoingCalls))
                }
            })
            .submenu("Folding", {
                let focus = submenu_focus.clone();
                move |menu, _, _| {
                    in_context(menu, &focus)
                        .action("Expand", Box::new(UnfoldLines))
                        .action("Collapse", Box::new(Fold))
                        .action("Expand Recursively", Box::new(UnfoldRecursive))
                        .action("Collapse Recursively", Box::new(FoldRecursive))
                        .separator()
                        .action("Expand All", Box::new(UnfoldAll))
                        .action("Collapse All", Box::new(FoldAll))
                }
            })
            .separator()
            .action("Rename\u{2026}", Box::new(Rename))
            .submenu("Refactor", {
                let focus = submenu_focus.clone();
                let refactorings = refactorings.clone();
                move |menu, _, _| refactorings.fill(in_context(menu, &focus))
            })
            .action("Generate\u{2026}", Box::new(crate::Generate));

        let mut menu = menu.separator();
        for (label, action) in &run {
            menu = menu.action(label.clone(), action.boxed_clone());
        }
        if !run.is_empty() {
            menu = menu.separator();
        }
        if let Some(target) = facts.git_target {
            let focus = submenu_focus.clone();
            let git_entries = git_entries.clone();
            menu = menu.submenu("Git", move |menu, _, _| {
                // The same entries as the Project window, from the Commit window's package.
                let mut menu = add_git_entries(in_context(menu, &focus), target);
                for (label, action) in git_entries.iter() {
                    menu = menu.action(label.clone(), action.boxed_clone());
                }
                menu
            });
        }
        if facts.has_local_history {
            let focus = submenu_focus.clone();
            let has_selections = facts.has_selections;
            menu = menu.submenu("Local History", move |menu, _, _| {
                in_context(menu, &focus)
                    .action(
                        "Show History",
                        Box::new(local_history::ShowHistory::default()),
                    )
                    .action_disabled_when(
                        !has_selections,
                        "Show History for Selection",
                        Box::new(local_history::ShowHistoryForSelection),
                    )
                    .action(
                        "Show Project History",
                        Box::new(local_history::ShowProjectHistory),
                    )
                    .separator()
                    .action(
                        "Recently Deleted\u{2026}",
                        Box::new(local_history::RecentlyDeleted),
                    )
                    .action("Put Label\u{2026}", Box::new(local_history::PutLabel))
            });
        }
        if facts.has_file {
            let focus = submenu_focus.clone();
            let (is_markdown, is_svg) = (facts.is_markdown, facts.is_svg);
            menu = menu.submenu("Open In", move |menu, _, _| {
                in_context(menu, &focus)
                    .action(
                        ui::utils::reveal_in_file_manager_label(false),
                        Box::new(RevealInFileManager),
                    )
                    .action("Terminal", Box::new(OpenInTerminal))
                    .when(is_markdown, |menu| {
                        menu.action("Markdown Preview", Box::new(OpenMarkdownPreview))
                    })
                    .when(is_svg, |menu| {
                        menu.action("SVG Preview", Box::new(OpenSvgPreview))
                    })
            });
        }
        let menu = menu
            .separator()
            .when(facts.has_ai && facts.has_selections, |menu| {
                menu.action("Add to Agent Thread", Box::new(AddSelectionToThread))
            })
            .action(
                "Compare with Clipboard",
                Box::new(DiffClipboardWithSelection),
            );
        in_context(menu, &focus)
    })
}
