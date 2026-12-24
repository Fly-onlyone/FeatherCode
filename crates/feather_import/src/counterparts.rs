//! Which Feather action stands for which IntelliJ action, and in which key context.
//!
//! Derived from Feather's JetBrains keymaps (`assets/keymaps/linux/jetbrains.json` and
//! `assets/keymaps/feather/jetbrains.json`) and IntelliJ's `$default` keymap, then reviewed by
//! hand. Action ids and default shortcuts are those of intellij-community (Apache-2.0).

pub(crate) struct Counterpart {
    pub id: &'static str,
    /// The shortcuts IntelliJ gives the action on Windows, written as keymap files write them.
    pub defaults: &'static [&'static str],
    pub targets: &'static [Target],
    /// The action for those shortcuts that hold Shift, for the one action that goes both ways.
    pub shifted: Option<&'static str>,
    /// Actions that do the same job in a bundled keymap, so that removing a shortcut removes them
    /// too and they do not show up in its place.
    pub also: &'static [&'static str],
}

pub(crate) struct Target {
    pub contexts: &'static [&'static str],
    /// An action name, or a JSON array of the name and its arguments.
    pub action: &'static str,
}

impl Counterpart {
    const fn also(mut self, also: &'static [&'static str]) -> Self {
        self.also = also;
        self
    }

    const fn shifted(mut self, action: &'static str) -> Self {
        self.shifted = Some(action);
        self
    }
}

const fn entry(
    id: &'static str,
    defaults: &'static [&'static str],
    targets: &'static [Target],
) -> Counterpart {
    Counterpart {
        id,
        defaults,
        targets,
        shifted: None,
        also: &[],
    }
}

const fn target(contexts: &'static [&'static str], action: &'static str) -> Target {
    Target { contexts, action }
}

const NO_CONTEXT: &str = "";
const WORKSPACE: &str = "Workspace";
const PANE: &str = "Pane";
const PROJECT_PANEL: &str = "ProjectPanel";
const GIT_PANEL: &str = "GitPanel";
const GIT_WINDOW: &str = "GitWindow";
const DEBUG_PANEL: &str = "DebugPanel";
const OUTLINE_PANEL: &str = "OutlinePanel";
const TERMINAL: &str = "Terminal";
const AGENT: &str = "AgentPanel || ThreadsSidebar";
const PROJECT_SEARCH_BAR: &str = "ProjectSearchBar";
const BUFFER_SEARCH_BAR: &str = "BufferSearchBar";
const FULL_EDITOR: &str = "Editor && mode == full";
// The chords of these actions send, commit, run or save in the excluded places.
const CODE_EDITOR: &str = "Editor && mode == full && !AcpThread && !CommitEditor && !GitCommit && !GitDiff && !NotebookEditor && !SkillCreator";
const EDITOR: &str = "Editor";

/// The order in which contexts are written. Later sections win at the same depth, so that in an
/// editor an editor action wins over a global one on the same keys.
pub(crate) const CONTEXT_ORDER: &[&str] = &[
    NO_CONTEXT,
    WORKSPACE,
    PANE,
    PROJECT_PANEL,
    GIT_PANEL,
    GIT_WINDOW,
    DEBUG_PANEL,
    OUTLINE_PANEL,
    TERMINAL,
    AGENT,
    PROJECT_SEARCH_BAR,
    BUFFER_SEARCH_BAR,
    FULL_EDITOR,
    CODE_EDITOR,
    EDITOR,
];

const IN_EDITOR: &[&str] = &[EDITOR];
const IN_FULL_EDITOR: &[&str] = &[FULL_EDITOR];
const IN_CODE: &[&str] = &[CODE_EDITOR];
const IN_WORKSPACE: &[&str] = &[WORKSPACE];
const IN_PANE: &[&str] = &[PANE];
const IN_PROJECT_PANEL: &[&str] = &[PROJECT_PANEL];
const ANYWHERE: &[&str] = &[NO_CONTEXT];
const GLOBAL: &[&str] = &[WORKSPACE, PANE, FULL_EDITOR];
const TOOL_WINDOW: &[&str] = &[WORKSPACE, PANE];
const PANE_AND_EDITOR: &[&str] = &[PANE, EDITOR];
const WORKSPACE_AND_EDITOR: &[&str] = &[WORKSPACE, EDITOR];
const SEARCH_RESULTS: &[&str] = &[PANE, BUFFER_SEARCH_BAR];

pub(crate) const COUNTERPARTS: &[Counterpart] = &[
    // Editing
    entry(
        "$Undo",
        &["control Z", "alt BACK_SPACE"],
        &[target(IN_EDITOR, "editor::Undo")],
    ),
    entry(
        "$Redo",
        &["control shift Z", "alt shift BACK_SPACE"],
        &[target(IN_EDITOR, "editor::Redo")],
    ),
    entry(
        "$Cut",
        &["control X", "shift DELETE"],
        &[target(IN_EDITOR, "editor::Cut")],
    ),
    entry(
        "$Copy",
        &["control C", "control INSERT"],
        &[target(IN_EDITOR, "editor::Copy")],
    ),
    entry(
        "$Paste",
        &["control V", "shift INSERT"],
        &[target(IN_EDITOR, "editor::Paste")],
    ),
    entry(
        "$SelectAll",
        &["control A"],
        &[target(IN_EDITOR, "editor::SelectAll")],
    ),
    entry(
        "$Delete",
        &["DELETE"],
        &[target(IN_EDITOR, "editor::Delete")],
    ),
    entry(
        "EditorBackSpace",
        &["BACK_SPACE", "shift BACK_SPACE"],
        &[target(IN_EDITOR, "editor::Backspace")],
    ),
    entry(
        "EditorEnter",
        &["ENTER"],
        &[target(IN_FULL_EDITOR, "editor::Newline")],
    ),
    entry(
        "EditorEscape",
        &["ESCAPE"],
        &[target(IN_EDITOR, "editor::Cancel")],
    ),
    entry("EditorTab", &["TAB"], &[target(IN_EDITOR, "editor::Tab")]),
    entry(
        "EditorIndentSelection",
        &["TAB"],
        &[target(IN_EDITOR, "editor::Indent")],
    ),
    entry(
        "EditorUnindentSelection",
        &["shift TAB"],
        &[target(IN_EDITOR, "editor::Outdent")],
    )
    .also(&["editor::Backtab"]),
    entry(
        "EditorDuplicate",
        &["control D"],
        &[target(IN_EDITOR, "editor::DuplicateSelection")],
    )
    .also(&["editor::SelectNext"]),
    entry(
        "EditorDeleteLine",
        &["control Y"],
        &[target(IN_EDITOR, "editor::DeleteLine")],
    )
    .also(&["editor::Redo"]),
    entry(
        "EditorJoinLines",
        &["control shift J"],
        &[target(IN_EDITOR, "editor::JoinLines")],
    ),
    entry(
        "EditorStartNewLine",
        &["shift ENTER"],
        &[target(IN_EDITOR, "editor::NewlineBelow")],
    ),
    entry(
        "EditorStartNewLineBefore",
        &["control alt ENTER"],
        &[target(IN_EDITOR, "editor::NewlineAbove")],
    ),
    entry(
        "EditorSplitLine",
        &["control ENTER"],
        &[target(IN_CODE, "feather_editor::SplitLine")],
    )
    .also(&["editor::NewlineBelow"]),
    entry(
        "EditorCompleteStatement",
        &["control shift ENTER"],
        &[target(IN_CODE, "feather_editor::CompleteStatement")],
    )
    .also(&["editor::NewlineAbove"]),
    entry(
        "EditorToggleCase",
        &["control shift U"],
        &[target(IN_EDITOR, "editor::ToggleCase")],
    )
    .also(&["editor::RedoSelection"]),
    entry(
        "CommentByLineComment",
        &["control SLASH", "control DIVIDE"],
        &[target(
            IN_EDITOR,
            r#"["editor::ToggleComments", {"advance_downwards": true, "comment_empty_lines": true}]"#,
        )],
    ),
    entry(
        "CommentByBlockComment",
        &["control shift SLASH", "control shift DIVIDE"],
        &[target(IN_EDITOR, "editor::ToggleBlockComments")],
    ),
    entry(
        "EditorSelectWord",
        &["control W"],
        &[target(IN_EDITOR, "editor::SelectLargerSyntaxNode")],
    ),
    entry(
        "EditorUnSelectWord",
        &["control shift W"],
        &[target(IN_EDITOR, "editor::SelectSmallerSyntaxNode")],
    ),
    entry(
        "EditorSelectLine",
        &[],
        &[target(IN_EDITOR, "editor::SelectLine")],
    ),
    entry(
        "MoveLineUp",
        &["alt shift UP"],
        &[target(IN_EDITOR, "editor::MoveLineUp")],
    ),
    entry(
        "MoveLineDown",
        &["alt shift DOWN"],
        &[target(IN_EDITOR, "editor::MoveLineDown")],
    ),
    entry(
        "MethodUp",
        &["alt UP"],
        &[target(IN_FULL_EDITOR, "editor::GoToPreviousSymbol")],
    ),
    entry(
        "MethodDown",
        &["alt DOWN"],
        &[target(IN_FULL_EDITOR, "editor::GoToNextSymbol")],
    ),
    entry(
        "MoveStatementUp",
        &["control shift UP"],
        &[target(IN_EDITOR, "feather_editor::MoveStatementUp")],
    ),
    entry(
        "MoveStatementDown",
        &["control shift DOWN"],
        &[target(IN_EDITOR, "feather_editor::MoveStatementDown")],
    ),
    // Refactorings, Generate, Quick Definition and column selection.
    entry(
        "Refactorings.QuickListPopupAction",
        &["control alt shift T"],
        &[target(IN_FULL_EDITOR, "feather_editor::RefactorThis")],
    ),
    entry(
        "IntroduceVariable",
        &["control alt V"],
        &[target(IN_FULL_EDITOR, "feather_editor::ExtractVariable")],
    ),
    entry(
        "ExtractMethod",
        &["control alt M"],
        &[target(IN_FULL_EDITOR, "feather_editor::ExtractMethod")],
    ),
    entry(
        "IntroduceConstant",
        &["control alt C"],
        &[target(IN_FULL_EDITOR, "feather_editor::ExtractConstant")],
    ),
    entry(
        "IntroduceParameter",
        &["control alt P"],
        &[target(IN_FULL_EDITOR, "feather_editor::ExtractParameter")],
    ),
    entry(
        "Inline",
        &["control alt N"],
        &[target(IN_FULL_EDITOR, "feather_editor::Inline")],
    ),
    entry(
        "Generate",
        &["alt INSERT"],
        &[target(IN_FULL_EDITOR, "feather_editor::Generate")],
    ),
    entry(
        "QuickImplementations",
        &["control shift I"],
        &[target(IN_FULL_EDITOR, "feather_editor::QuickDefinition")],
    ),
    entry(
        "EditorToggleColumnMode",
        &["alt shift INSERT"],
        &[target(IN_FULL_EDITOR, "feather_editor::ToggleColumnMode")],
    ),
    entry(
        "SelectNextOccurrence",
        &["alt J"],
        &[target(
            IN_EDITOR,
            r#"["editor::SelectNext", {"replace_newest": false}]"#,
        )],
    ),
    entry(
        "UnselectPreviousOccurrence",
        &["alt shift J"],
        &[target(IN_EDITOR, "editor::UndoSelection")],
    )
    .also(&["editor::SelectPrevious"]),
    entry(
        "SelectAllOccurrences",
        &["control alt shift J"],
        &[target(IN_EDITOR, "editor::SelectAllMatches")],
    ),
    entry(
        "EditorAddCaretPerSelectedLine",
        &["shift alt G"],
        &[target(IN_EDITOR, "editor::SplitSelectionIntoLines")],
    ),
    entry(
        "EditorCloneCaretAbove",
        &[],
        &[target(IN_EDITOR, "editor::AddSelectionAbove")],
    ),
    entry(
        "EditorCloneCaretBelow",
        &[],
        &[target(IN_EDITOR, "editor::AddSelectionBelow")],
    ),
    entry(
        "ReformatCode",
        &["control alt L"],
        &[target(IN_EDITOR, "editor::Format")],
    ),
    entry(
        "OptimizeImports",
        &["control alt O"],
        &[target(IN_EDITOR, "editor::OrganizeImports")],
    ),
    entry(
        "AutoIndentLines",
        &["control alt I"],
        &[target(IN_EDITOR, "editor::AutoIndent")],
    ),
    entry(
        "CodeCompletion",
        &["control SPACE"],
        &[target(IN_EDITOR, "editor::ShowCompletions")],
    ),
    entry(
        "HippieCompletion",
        &["alt SLASH"],
        &[target(IN_EDITOR, "editor::ShowWordCompletions")],
    ),
    entry(
        "ParameterInfo",
        &["control P"],
        &[target(IN_EDITOR, "editor::ShowSignatureHelp")],
    ),
    entry(
        "QuickJavaDoc",
        &["control Q"],
        &[target(IN_EDITOR, "editor::Hover")],
    ),
    entry(
        "ShowIntentionActions",
        &["alt ENTER"],
        &[target(IN_EDITOR, "editor::ToggleCodeActions")],
    ),
    entry(
        "SurroundWith",
        &["control alt T"],
        &[target(IN_FULL_EDITOR, "feather_editor::SurroundWith")],
    ),
    entry(
        "InsertLiveTemplate",
        &["control J"],
        &[target(IN_FULL_EDITOR, "feather_editor::InsertLiveTemplate")],
    ),
    entry(
        "PasteMultiple",
        &["control shift V", "control shift INSERT"],
        &[target(IN_CODE, "feather_editor::PasteFromHistory")],
    ),
    entry(
        "RecentLocations",
        &["control shift E"],
        &[target(
            &[WORKSPACE, FULL_EDITOR],
            "feather_editor::ToggleRecentLocations",
        )],
    ),
    // Caret
    entry("EditorUp", &["UP"], &[target(IN_EDITOR, "editor::MoveUp")]),
    entry(
        "EditorDown",
        &["DOWN"],
        &[target(IN_EDITOR, "editor::MoveDown")],
    ),
    entry(
        "EditorLeft",
        &["LEFT"],
        &[target(IN_EDITOR, "editor::MoveLeft")],
    ),
    entry(
        "EditorRight",
        &["RIGHT"],
        &[target(IN_EDITOR, "editor::MoveRight")],
    ),
    entry(
        "EditorUpWithSelection",
        &["shift UP"],
        &[target(IN_EDITOR, "editor::SelectUp")],
    ),
    entry(
        "EditorDownWithSelection",
        &["shift DOWN"],
        &[target(IN_EDITOR, "editor::SelectDown")],
    ),
    entry(
        "EditorLeftWithSelection",
        &["shift LEFT"],
        &[target(IN_EDITOR, "editor::SelectLeft")],
    ),
    entry(
        "EditorRightWithSelection",
        &["shift RIGHT"],
        &[target(IN_EDITOR, "editor::SelectRight")],
    ),
    entry(
        "EditorLineStart",
        &["HOME"],
        &[target(IN_EDITOR, "editor::MoveToBeginningOfLine")],
    ),
    entry(
        "EditorLineEnd",
        &["END"],
        &[target(IN_EDITOR, "editor::MoveToEndOfLine")],
    ),
    entry(
        "EditorLineStartWithSelection",
        &["shift HOME"],
        &[target(IN_EDITOR, "editor::SelectToBeginningOfLine")],
    ),
    entry(
        "EditorLineEndWithSelection",
        &["shift END"],
        &[target(IN_EDITOR, "editor::SelectToEndOfLine")],
    ),
    entry(
        "EditorTextStart",
        &["control HOME"],
        &[target(IN_EDITOR, "editor::MoveToBeginning")],
    ),
    entry(
        "EditorTextEnd",
        &["control END"],
        &[target(IN_EDITOR, "editor::MoveToEnd")],
    ),
    entry(
        "EditorTextStartWithSelection",
        &["control shift HOME"],
        &[target(IN_EDITOR, "editor::SelectToBeginning")],
    ),
    entry(
        "EditorTextEndWithSelection",
        &["control shift END"],
        &[target(IN_EDITOR, "editor::SelectToEnd")],
    ),
    entry(
        "EditorPreviousWord",
        &["control LEFT"],
        &[target(IN_EDITOR, "editor::MoveToPreviousWordStart")],
    ),
    entry(
        "EditorNextWord",
        &["control RIGHT"],
        &[target(IN_EDITOR, "editor::MoveToNextWordEnd")],
    ),
    entry(
        "EditorPreviousWordWithSelection",
        &["control shift LEFT"],
        &[target(IN_EDITOR, "editor::SelectToPreviousWordStart")],
    ),
    entry(
        "EditorNextWordWithSelection",
        &["control shift RIGHT"],
        &[target(IN_EDITOR, "editor::SelectToNextWordEnd")],
    ),
    entry(
        "EditorDeleteToWordStart",
        &["control BACK_SPACE"],
        &[target(IN_EDITOR, "editor::DeleteToPreviousWordStart")],
    ),
    entry(
        "EditorDeleteToWordEnd",
        &["control DELETE"],
        &[target(IN_EDITOR, "editor::DeleteToNextWordEnd")],
    ),
    entry(
        "EditorPageUp",
        &["PAGE_UP"],
        &[target(IN_EDITOR, "editor::MovePageUp")],
    ),
    entry(
        "EditorPageDown",
        &["PAGE_DOWN"],
        &[target(IN_EDITOR, "editor::MovePageDown")],
    ),
    entry(
        "EditorPageUpWithSelection",
        &["shift PAGE_UP"],
        &[target(IN_EDITOR, "editor::SelectPageUp")],
    ),
    entry(
        "EditorPageDownWithSelection",
        &["shift PAGE_DOWN"],
        &[target(IN_EDITOR, "editor::SelectPageDown")],
    ),
    entry(
        "EditorScrollUp",
        &["control UP"],
        &[target(IN_EDITOR, "editor::LineUp")],
    ),
    entry(
        "EditorScrollDown",
        &["control DOWN"],
        &[target(IN_EDITOR, "editor::LineDown")],
    ),
    entry(
        "EditorScrollToCenter",
        &["control M"],
        &[target(IN_EDITOR, "editor::ScrollCursorCenter")],
    ),
    entry(
        "EditorMatchBrace",
        &["control shift M"],
        &[target(IN_EDITOR, "editor::MoveToEnclosingBracket")],
    ),
    entry(
        "JumpToLastChange",
        &["control shift BACK_SPACE"],
        &[target(IN_FULL_EDITOR, "editor::GoToPreviousChange")],
    ),
    // Errors and changes
    entry(
        "GotoNextError",
        &["F2"],
        &[target(IN_EDITOR, "editor::GoToDiagnostic")],
    ),
    entry(
        "GotoPreviousError",
        &["shift F2"],
        &[target(IN_EDITOR, "editor::GoToPreviousDiagnostic")],
    ),
    entry(
        "VcsShowNextChangeMarker",
        &["shift control alt DOWN"],
        &[target(IN_EDITOR, "editor::GoToHunk")],
    ),
    entry(
        "VcsShowPrevChangeMarker",
        &["shift control alt UP"],
        &[target(IN_EDITOR, "editor::GoToPreviousHunk")],
    ),
    entry(
        "Vcs.RollbackChangedLines",
        &["control alt Z"],
        &[target(IN_EDITOR, "git::Restore")],
    ),
    // Folding and view
    entry(
        "ExpandRegion",
        &["control ADD", "control EQUALS"],
        &[target(IN_EDITOR, "editor::UnfoldLines")],
    ),
    entry(
        "CollapseRegion",
        &["control SUBTRACT", "control MINUS"],
        &[target(IN_EDITOR, "editor::Fold")],
    ),
    entry(
        "ExpandAllRegions",
        &["control shift ADD", "control shift EQUALS"],
        &[target(IN_EDITOR, "editor::UnfoldAll")],
    ),
    entry(
        "CollapseAllRegions",
        &["control shift SUBTRACT", "control shift MINUS"],
        &[target(IN_EDITOR, "editor::FoldAll")],
    ),
    entry(
        "ExpandRegionRecursively",
        &["control alt ADD", "control alt EQUALS"],
        &[target(IN_EDITOR, "editor::UnfoldRecursive")],
    ),
    entry(
        "CollapseRegionRecursively",
        &["control alt SUBTRACT", "control alt MINUS"],
        &[target(IN_EDITOR, "editor::FoldRecursive")],
    ),
    entry(
        "EditorToggleUseSoftWraps",
        &[],
        &[target(IN_EDITOR, "editor::ToggleSoftWrap")],
    ),
    entry(
        "EditorIncreaseFontSize",
        &[],
        &[target(
            IN_EDITOR,
            r#"["zed::IncreaseBufferFontSize", {"persist": true}]"#,
        )],
    ),
    entry(
        "EditorDecreaseFontSize",
        &[],
        &[target(
            IN_EDITOR,
            r#"["zed::DecreaseBufferFontSize", {"persist": true}]"#,
        )],
    ),
    entry(
        "EditorResetFontSize",
        &[],
        &[target(
            IN_EDITOR,
            r#"["zed::ResetBufferFontSize", {"persist": true}]"#,
        )],
    ),
    entry(
        "EditorIncreaseFontSizeGlobal",
        &["alt shift PERIOD"],
        &[target(
            IN_EDITOR,
            r#"["zed::IncreaseBufferFontSize", {"persist": true}]"#,
        )],
    ),
    entry(
        "EditorDecreaseFontSizeGlobal",
        &["alt shift COMMA"],
        &[target(
            IN_EDITOR,
            r#"["zed::DecreaseBufferFontSize", {"persist": true}]"#,
        )],
    ),
    // Code navigation
    entry(
        "GotoDeclaration",
        &["control B"],
        &[target(IN_EDITOR, "editor::GoToDefinition")],
    ),
    entry(
        "GotoImplementation",
        &["control alt B"],
        &[target(IN_EDITOR, "editor::GoToImplementation")],
    ),
    entry(
        "GotoTypeDeclaration",
        &["control shift B"],
        &[target(IN_EDITOR, "editor::GoToTypeDefinition")],
    ),
    entry(
        "GotoSuperMethod",
        &["control U"],
        &[target(IN_FULL_EDITOR, "feather_editor::GoToSuperMethod")],
    ),
    entry(
        "FindUsages",
        &["alt F7"],
        &[target(IN_EDITOR, "editor::FindAllReferences")],
    ),
    entry(
        "ShowUsages",
        &["control alt F7"],
        &[target(
            IN_EDITOR,
            r#"["editor::FindAllReferences", {"always_open_multibuffer": false}]"#,
        )],
    ),
    entry(
        "RenameElement",
        &["shift F6"],
        &[
            target(IN_EDITOR, "editor::Rename"),
            target(IN_PROJECT_PANEL, "project_panel::Rename"),
        ],
    ),
    entry(
        "CallHierarchy",
        &["control alt H"],
        &[target(IN_FULL_EDITOR, "call_hierarchy::ShowIncomingCalls")],
    ),
    entry(
        "Back",
        &["control alt LEFT"],
        &[target(PANE_AND_EDITOR, "pane::GoBack")],
    ),
    entry(
        "Forward",
        &["control alt RIGHT"],
        &[target(PANE_AND_EDITOR, "pane::GoForward")],
    ),
    entry(
        "FileStructurePopup",
        &["control F12"],
        &[target(IN_FULL_EDITOR, "outline::Toggle")],
    ),
    entry(
        "GotoLine",
        &["control G"],
        &[target(IN_FULL_EDITOR, "go_to_line::Toggle")],
    ),
    entry(
        "GotoClass",
        &["control N"],
        &[target(GLOBAL, "project_symbols::Toggle")],
    ),
    entry(
        "GotoSymbol",
        &["control shift alt N"],
        &[target(GLOBAL, "project_symbols::Toggle")],
    ),
    entry(
        "GotoFile",
        &["control shift N"],
        &[target(GLOBAL, "file_finder::Toggle")],
    ),
    entry(
        "GotoAction",
        &["control shift A"],
        &[target(GLOBAL, "command_palette::Toggle")],
    ),
    entry(
        "SearchEverywhere",
        &[],
        &[target(GLOBAL, "feather_search::ToggleSearchEverywhere")],
    ),
    entry(
        "RecentFiles",
        &["control E"],
        &[target(GLOBAL, "feather_search::ToggleRecentFiles")],
    )
    .also(&["file_finder::Toggle"]),
    entry(
        "Switcher",
        &["control TAB", "control shift TAB"],
        &[target(
            &[WORKSPACE, AGENT],
            "feather_search::ToggleSwitcher",
        )],
    )
    .shifted("feather_search::ToggleSwitcherReverse")
    .also(&["tab_switcher::Toggle"]),
    // Find and replace
    entry(
        "Find",
        &["control F", "alt F3"],
        &[target(IN_FULL_EDITOR, "buffer_search::Deploy")],
    ),
    entry(
        "Replace",
        &["control R"],
        &[target(
            IN_FULL_EDITOR,
            r#"["buffer_search::Deploy", {"replace_enabled": true}]"#,
        )],
    )
    .also(&["buffer_search::DeployReplace"]),
    entry(
        "FindNext",
        &["F3", "control L"],
        &[target(SEARCH_RESULTS, "search::SelectNextMatch")],
    ),
    entry(
        "FindPrevious",
        &["shift F3", "control shift L"],
        &[target(SEARCH_RESULTS, "search::SelectPreviousMatch")],
    ),
    entry(
        "FindInPath",
        &["control shift F"],
        &[target(
            &[WORKSPACE, PANE, PROJECT_SEARCH_BAR],
            "text_finder::Toggle",
        )],
    )
    .also(&["pane::DeploySearch"]),
    entry(
        "ReplaceInPath",
        &["control shift R"],
        &[target(TOOL_WINDOW, "text_finder::ReplaceInFiles")],
    ),
    // Tool windows
    entry(
        "ActivateProjectToolWindow",
        &["alt 1"],
        &[
            target(TOOL_WINDOW, "project_panel::ToggleFocus"),
            target(IN_PROJECT_PANEL, "workspace::CloseActiveDock"),
        ],
    ),
    entry(
        "ActivateBookmarksToolWindow",
        &["alt 2"],
        &[target(TOOL_WINDOW, "feather_bookmarks::ToggleFocus")],
    ),
    entry(
        "ActivateFindToolWindow",
        &["alt 3"],
        &[target(TOOL_WINDOW, "feather_find::ToggleFocus")],
    ),
    entry(
        "ActivateRunToolWindow",
        &["alt 4"],
        &[target(TOOL_WINDOW, "task::Spawn")],
    ),
    entry(
        "ActivateDebugToolWindow",
        &["alt 5"],
        &[
            target(TOOL_WINDOW, "debug_panel::ToggleFocus"),
            target(&[DEBUG_PANEL], "workspace::CloseActiveDock"),
        ],
    ),
    entry(
        "ActivateProblemsViewToolWindow",
        &["alt 6"],
        &[target(TOOL_WINDOW, "feather_problems::ToggleFocus")],
    ),
    entry(
        "ActivateStructureToolWindow",
        &["alt 7"],
        &[
            target(TOOL_WINDOW, "outline_panel::ToggleFocus"),
            target(&[OUTLINE_PANEL], "workspace::CloseActiveDock"),
        ],
    ),
    entry(
        "ActivateVersionControlToolWindow",
        &["alt 9"],
        &[
            target(TOOL_WINDOW, "git_graph::ToggleFocus"),
            target(&[GIT_WINDOW], "workspace::CloseActiveDock"),
        ],
    ),
    entry(
        "ActivateCommitToolWindow",
        &["alt 0"],
        &[
            target(TOOL_WINDOW, "git_panel::ToggleFocus"),
            target(&[GIT_PANEL], "workspace::CloseActiveDock"),
        ],
    ),
    entry(
        "ActivateTerminalToolWindow",
        &["alt F12"],
        &[
            target(WORKSPACE_AND_EDITOR, "terminal_panel::Toggle"),
            target(&[TERMINAL], "workspace::CloseActiveDock"),
        ],
    ),
    entry(
        "HideActiveWindow",
        &["shift ESCAPE"],
        &[target(ANYWHERE, "workspace::CloseActiveDock")],
    ),
    entry(
        "HideAllWindows",
        &["control shift F12"],
        &[target(IN_WORKSPACE, "workspace::ToggleAllDocks")],
    ),
    entry(
        "MaximizeToolWindow",
        &["control shift QUOTE"],
        &[target(IN_WORKSPACE, "workspace::ToggleZoom")],
    ),
    // Tabs and files
    entry(
        "NextTab",
        &["alt RIGHT"],
        &[target(PANE_AND_EDITOR, "pane::ActivateNextItem")],
    ),
    entry(
        "PreviousTab",
        &["alt LEFT"],
        &[target(PANE_AND_EDITOR, "pane::ActivatePreviousItem")],
    ),
    entry(
        "CloseContent",
        &["control F4"],
        &[target(&[PANE, WORKSPACE], "pane::CloseActiveItem")],
    ),
    entry(
        "CloseAllEditors",
        &[],
        &[target(IN_PANE, "pane::CloseAllItems")],
    ),
    entry(
        "CloseAllEditorsButActive",
        &[],
        &[target(IN_PANE, "pane::CloseOtherItems")],
    ),
    entry(
        "ReopenClosedTab",
        &[],
        &[target(IN_WORKSPACE, "pane::ReopenClosedItem")],
    ),
    entry(
        "PinActiveEditorTab",
        &[],
        &[target(IN_PANE, "pane::TogglePinTab")],
    ),
    entry(
        "PinActiveTabToggle",
        &[],
        &[target(IN_PANE, "pane::TogglePinTab")],
    ),
    entry(
        "SplitVertically",
        &[],
        &[target(IN_PANE, "pane::SplitRight")],
    ),
    entry(
        "SplitHorizontally",
        &[],
        &[target(IN_PANE, "pane::SplitDown")],
    ),
    entry(
        "NextSplitter",
        &[],
        &[target(IN_WORKSPACE, "workspace::ActivateNextPane")],
    ),
    entry(
        "SelectIn",
        &["alt F1"],
        &[target(IN_FULL_EDITOR, "pane::RevealInProjectPanel")],
    ),
    entry(
        "SelectInProjectView",
        &[],
        &[target(IN_FULL_EDITOR, "pane::RevealInProjectPanel")],
    ),
    entry(
        "NewScratchFile",
        &["control alt shift INSERT"],
        &[target(IN_WORKSPACE, "workspace::NewFile")],
    ),
    entry(
        "SaveAll",
        &["control S"],
        &[target(IN_WORKSPACE, "workspace::SaveAll")],
    )
    .also(&["workspace::Save"]),
    entry(
        "SaveAs",
        &["control shift S"],
        &[target(IN_WORKSPACE, "workspace::SaveAs")],
    ),
    entry(
        "NewElement",
        &["alt INSERT"],
        &[target(IN_PROJECT_PANEL, "project_panel::NewFile")],
    ),
    entry(
        "ExpandAll",
        &["control ADD", "control EQUALS"],
        &[target(IN_PROJECT_PANEL, "project_panel::ExpandAllEntries")],
    ),
    entry(
        "CollapseAll",
        &["control SUBTRACT", "control MINUS"],
        &[target(
            IN_PROJECT_PANEL,
            "project_panel::CollapseAllEntries",
        )],
    ),
    entry(
        "CopyPaths",
        &["control shift C"],
        &[
            target(IN_EDITOR, "editor::CopyPath"),
            target(IN_PROJECT_PANEL, "project_panel::CopyPath"),
        ],
    ),
    entry(
        "CopyReference",
        &["control alt shift C"],
        &[target(IN_EDITOR, "editor::CopyFileLocation")],
    ),
    entry(
        "RevealIn",
        &[],
        &[
            target(IN_EDITOR, "editor::RevealInFileManager"),
            target(IN_PROJECT_PANEL, "project_panel::RevealInFileManager"),
        ],
    ),
    // Run and debug
    entry(
        "Run",
        &["shift F10"],
        &[target(WORKSPACE_AND_EDITOR, "feather_run::RunSelected")],
    )
    .also(&["task::Spawn", "task::Rerun"]),
    entry(
        "ChooseRunConfiguration",
        &["alt shift F10"],
        &[target(IN_WORKSPACE, "feather_run::ToggleConfigurationList")],
    )
    .also(&["task::Spawn"]),
    entry(
        "editRunConfigurations",
        &[],
        &[target(IN_WORKSPACE, "feather_run::EditConfigurations")],
    ),
    entry(
        "Rerun",
        &["control F5"],
        &[target(IN_WORKSPACE, "task::Rerun")],
    ),
    entry(
        "RunClass",
        &["control shift F10"],
        &[target(IN_FULL_EDITOR, "editor::SpawnNearestTask")],
    ),
    entry(
        "Debug",
        &["shift F9"],
        &[target(WORKSPACE_AND_EDITOR, "feather_run::DebugSelected")],
    ),
    entry(
        "ChooseDebugConfiguration",
        &["alt shift F9"],
        &[target(ANYWHERE, "debugger::Start")],
    ),
    entry(
        "Stop",
        &["control F2"],
        &[target(ANYWHERE, "feather_shell::Stop")],
    ),
    entry("Resume", &["F9"], &[target(ANYWHERE, "debugger::Continue")]),
    entry("Pause", &[], &[target(ANYWHERE, "debugger::Pause")]),
    entry(
        "StepOver",
        &["F8"],
        &[target(ANYWHERE, "debugger::StepOver")],
    ),
    entry(
        "StepInto",
        &["F7"],
        &[target(ANYWHERE, "debugger::StepInto")],
    ),
    entry(
        "StepOut",
        &["shift F8"],
        &[target(ANYWHERE, "debugger::StepOut")],
    ),
    entry(
        "RunToCursor",
        &["alt F9"],
        &[target(IN_FULL_EDITOR, "debugger::RunToCursor")],
    ),
    entry(
        "ToggleLineBreakpoint",
        &["control F8"],
        &[target(IN_EDITOR, "editor::ToggleBreakpoint")],
    ),
    entry(
        "ViewBreakpoints",
        &["control shift F8"],
        &[target(
            WORKSPACE_AND_EDITOR,
            "feather_debug::ViewBreakpoints",
        )],
    ),
    entry(
        "ToggleTemporaryLineBreakpoint",
        &["control shift alt F8"],
        &[target(IN_EDITOR, "editor::ToggleTemporaryBreakpoint")],
    ),
    entry(
        "EvaluateExpression",
        &["alt F8"],
        &[target(
            WORKSPACE_AND_EDITOR,
            "feather_debug::EvaluateExpression",
        )],
    ),
    entry(
        "QuickEvaluateExpression",
        &["control alt F8"],
        &[target(WORKSPACE_AND_EDITOR, "feather_debug::QuickEvaluate")],
    ),
    entry(
        "ShowExecutionPoint",
        &["alt F10"],
        &[target(
            WORKSPACE_AND_EDITOR,
            "feather_debug::ShowExecutionPoint",
        )],
    ),
    entry(
        "SmartStepInto",
        &["shift F7"],
        &[target(WORKSPACE_AND_EDITOR, "feather_debug::SmartStepInto")],
    ),
    entry(
        "ForceRunToCursor",
        &["control alt F9"],
        &[target(
            WORKSPACE_AND_EDITOR,
            "feather_debug::ForceRunToCursor",
        )],
    ),
    entry(
        "ToggleBookmark",
        &["F11"],
        &[target(IN_FULL_EDITOR, "editor::ToggleBookmark")],
    ),
    entry(
        "ToggleBookmarkWithMnemonic",
        &["control F11"],
        &[target(IN_FULL_EDITOR, "feather_bookmarks::ChooseMnemonic")],
    ),
    entry(
        "ShowBookmarks",
        &["shift F11"],
        &[target(IN_WORKSPACE, "editor::ViewBookmarks")],
    ),
    entry(
        "GotoNextBookmark",
        &[],
        &[target(IN_EDITOR, "editor::GoToNextBookmark")],
    ),
    entry(
        "GotoPreviousBookmark",
        &[],
        &[target(IN_EDITOR, "editor::GoToPreviousBookmark")],
    ),
    // Version control
    entry(
        "CheckinProject",
        &["control K"],
        &[target(IN_WORKSPACE, "git_panel::FocusEditor")],
    ),
    entry(
        "Vcs.Push",
        &["control shift K"],
        &[target(WORKSPACE_AND_EDITOR, "git::Push")],
    ),
    entry(
        "Vcs.UpdateProject",
        &["control T"],
        &[target(IN_WORKSPACE, "git::UpdateProject")],
    ),
    entry(
        "Git.Branches",
        &["control shift BACK_QUOTE"],
        &[target(ANYWHERE, "git::Branch")],
    ),
    entry(
        "Vcs.QuickListPopupAction",
        &["alt BACK_QUOTE"],
        &[target(IN_WORKSPACE, "git::Branch")],
    ),
    entry("Git.Pull", &[], &[target(IN_WORKSPACE, "git::Pull")]),
    entry("Git.Fetch", &[], &[target(IN_WORKSPACE, "git::Fetch")]),
    entry("Git.Init", &[], &[target(IN_WORKSPACE, "git::Init")]),
    entry("Git.Stash", &[], &[target(IN_WORKSPACE, "git::StashAll")]),
    entry("Git.Unstash", &[], &[target(IN_WORKSPACE, "git::StashPop")]),
    entry("Annotate", &[], &[target(IN_EDITOR, "git::Blame")]),
    entry(
        "Vcs.ShowTabbedFileHistory",
        &[],
        &[target(IN_WORKSPACE, "git::FileHistory")],
    ),
    entry(
        "Vcs.Show.Log",
        &[],
        &[target(IN_WORKSPACE, "git_graph::Open")],
    ),
    // Settings and window
    entry(
        "ShowSettings",
        &["control alt S"],
        &[target(ANYWHERE, "zed::OpenSettings")],
    ),
    entry(
        "ShowProjectStructureSettings",
        &["control alt shift S"],
        &[target(ANYWHERE, "zed::OpenProjectSettings")],
    ),
    entry(
        "QuickChangeScheme",
        &["control BACK_QUOTE"],
        &[target(IN_WORKSPACE, "theme_selector::Toggle")],
    ),
    entry(
        "ToggleFullScreen",
        &[],
        &[target(IN_WORKSPACE, "zed::ToggleFullScreen")],
    ),
];
