//! Feather: where a shortcut works, in plain words. A key context such as
//! `DatabaseGrid && not_editing` reads "Database table, while no cell is edited".

use gpui::KeyBindingContextPredicate as Predicate;

/// The parts of a context that name a place of the window.
const PLACES: &[(&str, &str)] = &[
    ("AcpThread", "Agent session"),
    ("AcpThreadSearchBar", "Find bar of an agent session"),
    ("AgentDiff", "Review of an agent's changes"),
    ("AgentFeedbackMessageEditor", "Feedback field for an agent"),
    ("AgentPanel", "Agent tool window"),
    ("AgentSessionsPanel", "Agent Sessions tool window"),
    ("ApplicationMenu", "Main menu"),
    ("AskPass", "Password question"),
    ("BookmarksPanel", "Bookmarks tool window"),
    ("BreakpointList", "Breakpoint list"),
    ("BufferSearchBar", "Find bar"),
    ("CallHierarchyPicker", "Call hierarchy"),
    ("ChangesList", "List of changes"),
    ("ChannelModal", "Channel dialog"),
    ("CollabPanel", "Collaboration tool window"),
    ("CommandPalette", "Find Action"),
    ("CommitDiff", "View of a commit"),
    ("CommitEditor", "Commit message"),
    ("CommitList", "List of commits"),
    ("CommitMessage", "Commit message"),
    ("CommitPanel", "Commit window"),
    ("ConfigureContextServerModal", "MCP server dialog"),
    ("ConflictsDialog", "Conflicts dialog"),
    ("ConflictsList", "List of conflicts"),
    ("DatabaseConsole", "Database console"),
    ("DatabaseCopyDialog", "Copy dialog of the database"),
    ("DatabaseDiagram", "Database diagram"),
    ("DatabaseExportDialog", "Export dialog of the database"),
    ("DatabaseFilter", "Filter of a database table"),
    ("DatabaseFind", "Find bar of a database table"),
    ("DatabaseGrid", "Database table"),
    ("DatabaseHistoryDialog", "Query history"),
    ("DatabaseImportDialog", "Import dialog of the database"),
    ("DatabasePanel", "Database tool window"),
    ("DatabaseParameterDialog", "Query parameters dialog"),
    ("DatabasePasswordPrompt", "Database password question"),
    ("DatabaseResult", "Database result"),
    ("DatabaseResultsPanel", "Database Results tool window"),
    ("DatabaseSchemaDialog", "Schema dialog of the database"),
    ("DatabaseSourceDialog", "Data source dialog"),
    ("DatabaseValueDialog", "Value dialog of the database"),
    ("DebugConsole", "Debug console"),
    ("DebugPanel", "Debug tool window"),
    ("DebuggerHover", "Value box of the debugger"),
    ("DebuggerHoverMenu", "Menu of the debugger's value box"),
    ("Diagnostics", "Problems view"),
    ("Dock", "Tool window"),
    ("EditPredictionContext", "Edit prediction context view"),
    ("Editor", "Editor"),
    ("Elicitation", "Question of an agent"),
    ("FeatherBackgroundImage", "Background Image dialog"),
    (
        "FeatherBackgroundImageValue",
        "Opacity and place in the Background Image dialog",
    ),
    ("FeatherBranchesPopup", "Branches popup"),
    ("FeatherBreakpointList", "Breakpoints dialog"),
    ("FeatherDebugExpression", "Expression field of the debugger"),
    ("FeatherEvaluate", "Evaluate dialog"),
    ("FeatherKeymap", "Keymap page"),
    ("FeatherMerge", "Merge window"),
    ("FeatherOpenProjectDialog", "Open Project dialog"),
    ("FeatherProjectDialog", "Dialog of the Project tool window"),
    ("FeatherPushDialog", "Push dialog"),
    ("FeatherQuickDefinition", "Quick Definition"),
    ("FeatherRecentFiles", "Recent Files"),
    (
        "FeatherRunConfigurationsDialog",
        "Run Configurations dialog",
    ),
    ("FeatherRunConfigurationsList", "List of run configurations"),
    ("FeatherScratchFiles", "Scratch files list"),
    ("FeatherSearchEverywhere", "Search Everywhere"),
    ("FeatherSession", "Agent session dialog"),
    ("FeatherStructure", "File Structure popup"),
    ("FeatherSwitcher", "Switcher"),
    ("FeatherTodoFilters", "TODO filters"),
    ("FeatherUpdateProject", "Update Project dialog"),
    ("FeatherValueTree", "Value tree of the debugger"),
    ("FeatherWelcome", "Start page"),
    ("FileFinder", "Go to File"),
    ("FileHistoryView", "File history"),
    ("FindPanel", "Find tool window"),
    ("GitBranchSelector", "Branch list"),
    ("GitBranchTree", "Branch tree"),
    ("GitCommit", "Commit dialog"),
    ("GitDiff", "Diff view"),
    ("GitFieldsModal", "Git form"),
    ("GitFileList", "List of files"),
    ("GitGraph", "Git Log"),
    ("GitGraphSearchBar", "Search field of the Git Log"),
    ("GitMessageDialog", "Commit message dialog"),
    ("GitPanel", "Git tool window"),
    ("GitPicker", "Git list"),
    ("GitRebaseDialog", "Rebase dialog"),
    ("GitRebaseList", "List of commits to rebase"),
    ("GitRemotesDialog", "Remotes dialog"),
    ("GitRemotesList", "List of remotes"),
    ("GitRepositorySelector", "Repository list"),
    ("GitStashDialog", "Stash dialog"),
    ("GitStashList", "Stash list"),
    ("GitWindow", "Git window"),
    ("HistoryList", "History list"),
    ("HttpClientPanel", "HTTP Client tool window"),
    ("HttpCurlDialog", "cURL dialog"),
    ("HttpMessage", "HTTP response"),
    (
        "HttpPassphrasePrompt",
        "Passphrase question of the HTTP Client",
    ),
    ("HttpRequestFile", "HTTP request file"),
    ("ImageViewer", "Image viewer"),
    ("InlineAssistant", "Inline assistant"),
    ("KeybindEditorModal", "Shortcut dialog"),
    ("KeymapEditor", "Keymap editor"),
    ("KeystrokeInput", "Shortcut field"),
    ("LocalHistoryList", "Local History"),
    ("LspCommandSelector", "List of language server commands"),
    ("Markdown", "Formatted text"),
    ("MarkdownPreview", "Markdown preview"),
    ("MessageEditor", "Message field"),
    ("ModeSelector", "List of agent modes"),
    ("NavigationMenu", "Category tree"),
    ("NotebookEditor", "Notebook"),
    ("Onboarding", "First-run page"),
    ("OnboardingAiConfigurationModal", "AI setup dialog"),
    ("OutlinePanel", "Structure tool window"),
    ("Pane", "Editor tabs"),
    ("Picker", "List with a search field"),
    ("ProblemsPanel", "Problems tool window"),
    ("ProjectPanel", "Project tool window"),
    ("ProjectSearchBar", "Find in Files bar"),
    ("ProjectSearchView", "Find in Files tab"),
    ("Prompt", "Question dialog"),
    ("RecentProjects", "Recent Projects"),
    ("RunModal", "Run popup"),
    ("RunTestTree", "Test results"),
    ("RunWindow", "Run tool window"),
    ("SettingsWindow", "Settings"),
    ("SkillCreator", "Skill creator"),
    ("StashDiff", "View of a stash"),
    ("StashList", "Stash list"),
    ("TabSwitcher", "Tab switcher"),
    ("TableView", "Table view"),
    ("Terminal", "Terminal"),
    ("TextFinder", "Find in Files"),
    ("ThreadHistory", "Session history"),
    ("ThreadSwitcher", "Session switcher"),
    ("ThreadsArchiveView", "Archived sessions"),
    ("ThreadsSidebar", "Sessions sidebar"),
    ("TodoPanel", "TODO tool window"),
    ("ToolchainSelector", "Toolchain list"),
    ("VariableList", "Variables list"),
    ("VimControl", "Vim mode"),
    ("Welcome", "Welcome page"),
    ("Workspace", "Main window"),
    ("WorktreePicker", "Worktree list"),
    ("ZedPredictModal", "Edit prediction setup"),
    ("menu", "List or menu"),
];

/// The parts of a context that say when: what is true, and what is said of its opposite.
const CONDITIONS: &[(&str, &str, &str)] = &[
    (
        "VimCount",
        "a count is typed for Vim",
        "no count is typed for Vim",
    ),
    (
        "agent_diff",
        "an agent's changes are reviewed",
        "no changes of an agent are reviewed",
    ),
    (
        "completions",
        "completions are shown",
        "no completions are shown",
    ),
    (
        "debugger_running",
        "a debugged program runs",
        "no debugged program runs",
    ),
    (
        "debugger_session",
        "a debug session is open",
        "no debug session is open",
    ),
    (
        "debugger_stopped",
        "a debugged program is paused",
        "no debugged program is paused",
    ),
    (
        "edit_prediction",
        "an edit prediction is shown",
        "no edit prediction is shown",
    ),
    ("editing", "text is being edited", "nothing is being edited"),
    (
        "editor_agent_diff",
        "an agent's changes are shown",
        "no changes of an agent are shown",
    ),
    (
        "end_of_input",
        "the cursor is at the end",
        "the cursor is not at the end",
    ),
    (
        "feather_renaming",
        "a name is being changed",
        "no name is being changed",
    ),
    (
        "has_next_tabstop",
        "the snippet has a next field",
        "the snippet has no next field",
    ),
    (
        "has_previous_tabstop",
        "the snippet has a previous field",
        "the snippet has no previous field",
    ),
    ("helix_mode", "Helix mode is on", "Helix mode is off"),
    (
        "in_replace",
        "the replace field has the focus",
        "the replace field does not have the focus",
    ),
    (
        "in_snippet",
        "a snippet is filled in",
        "no snippet is filled in",
    ),
    (
        "inline_input",
        "a character is awaited",
        "no character is awaited",
    ),
    (
        "jupyter",
        "the file can run cells",
        "the file cannot run cells",
    ),
    (
        "not_editing",
        "nothing is being edited",
        "text is being edited",
    ),
    ("not_searching", "no search is typed", "a search is typed"),
    (
        "renaming",
        "a name is being changed",
        "no name is being changed",
    ),
    (
        "replacing",
        "the replace field is shown",
        "the replace field is hidden",
    ),
    (
        "search",
        "the search field has the focus",
        "the search field does not have the focus",
    ),
    ("selection", "text is selected", "no text is selected"),
    (
        "selection_mode",
        "selection mode is on",
        "selection mode is off",
    ),
    (
        "showing_code_actions",
        "code actions are listed",
        "no code actions are listed",
    ),
    (
        "showing_completions",
        "completions are listed",
        "no completions are listed",
    ),
    (
        "showing_signature_help",
        "parameter info is shown",
        "no parameter info is shown",
    ),
    ("speed_search", "you search by typing", "you do not search"),
    (
        "start_of_input",
        "the cursor is at the start",
        "the cursor is not at the start",
    ),
    (
        "use_modifier_to_send",
        "Ctrl+Enter sends the message",
        "Enter sends the message",
    ),
    (
        "vim_operator",
        "Vim waits for the rest of a command",
        "Vim waits for no command",
    ),
    (
        "with_preview",
        "the preview is shown",
        "the preview is hidden",
    ),
];

/// Where a condition means something of its own.
const CONDITIONS_OF_PLACES: &[(&str, &str, &str)] = &[
    ("DatabaseGrid", "editing", "a cell is edited"),
    ("DatabaseGrid", "not_editing", "no cell is edited"),
];

/// Editors that are places of their own, so that "Editor" need not be said.
const KINDS_OF_EDITOR: &[&str] = &["DatabaseConsole", "DebuggerHover", "HttpRequestFile"];

#[derive(Debug, Default)]
struct Described {
    /// The places, each inside the one before it.
    places: Vec<String>,
    excluded: Vec<String>,
    conditions: Vec<String>,
}

impl Described {
    fn text(&self) -> String {
        let mut text = if self.places.is_empty() {
            "Anywhere".to_string()
        } else {
            self.places.join(", ")
        };
        if !self.excluded.is_empty() {
            text.push_str(", not in ");
            text.push_str(&self.excluded.join(" or "));
        }
        if !self.conditions.is_empty() {
            text.push_str(", while ");
            text.push_str(&self.conditions.join(" and "));
        }
        text
    }

    fn merge(&mut self, other: Self) {
        self.places.extend(other.places);
        self.excluded.extend(other.excluded);
        self.conditions.extend(other.conditions);
    }
}

/// Plain words for a key context. The names of its parts that have none are added to `unknown`,
/// and read as they are written, with spaces between their words.
pub(crate) fn describe_context(context: &str, unknown: &mut Vec<String>) -> String {
    let Ok(predicate) = Predicate::parse(context) else {
        unknown.push(context.to_string());
        return readable(context);
    };
    describe(&predicate, unknown).text()
}

fn describe(predicate: &Predicate, unknown: &mut Vec<String>) -> Described {
    let mut described = Described::default();
    match predicate {
        Predicate::Identifier(name) => {
            if let Some((_, positive, _)) = condition(name) {
                described.conditions.push(positive.to_string());
            } else {
                described.places.push(place(name, unknown));
            }
        }
        Predicate::Equal(key, value) => {
            described
                .conditions
                .push(equality(key, value, true, unknown));
        }
        Predicate::NotEqual(key, value) => {
            described
                .conditions
                .push(equality(key, value, false, unknown));
        }
        Predicate::Not(inner) => {
            let opposite = match inner.as_ref() {
                Predicate::Identifier(name) => condition(name),
                _ => None,
            };
            match opposite {
                Some((_, _, negative)) => described.conditions.push(negative.to_string()),
                None => described.excluded.push(describe(inner, unknown).text()),
            }
        }
        Predicate::Descendant(parent, child) => {
            described = describe(parent, unknown);
            let mut inner = describe(child, unknown);
            // The editor inside another place is where text is typed there.
            for place in &mut inner.places {
                if place == "Editor" {
                    *place = "Text field".to_string();
                }
            }
            let list = place("Picker", unknown);
            if inner
                .places
                .first()
                .is_some_and(|place| place == "Text field")
                && described.places.last() == Some(&list)
            {
                described.places.pop();
                if described.places.is_empty() {
                    inner.places = vec!["Search field of a list".to_string()];
                }
            }
            if !described.places.is_empty() {
                for place in &mut inner.places {
                    *place = lowercase_first(place);
                }
            }
            // A list on the way says nothing that the place in it does not.
            if inner.places.iter().any(|inner_place| {
                inner_place.eq_ignore_ascii_case(&list)
                    || inner_place.eq_ignore_ascii_case("List or menu")
            }) && !described.places.is_empty()
            {
                inner.places.clear();
            }
            described.merge(inner);
        }
        Predicate::And(..) => {
            let mut terms = Vec::new();
            conjunction(predicate, &mut terms);
            if let Some(place) = place_bound_at_the_workspace(&terms) {
                return describe(place, unknown);
            }
            describe_all(&terms, &mut described, unknown);
        }
        Predicate::Or(..) => {
            let mut terms = Vec::new();
            disjunction(predicate, &mut terms);
            // `X || !X` only says how deep the binding is.
            if let [first, Predicate::Not(second)] = terms.as_slice()
                && **first == **second
            {
                return described;
            }
            describe_either(&terms, &mut described, unknown);
        }
    }
    described
}

/// The place X of `Workspace && !(!X)`. It is so written that a binding of the user for the workspace
/// wins, and to the user it is X.
fn place_bound_at_the_workspace<'a>(terms: &[&'a Predicate]) -> Option<&'a Predicate> {
    let [Predicate::Identifier(workspace), Predicate::Not(outer)] = terms else {
        return None;
    };
    match outer.as_ref() {
        Predicate::Not(place) if workspace == "Workspace" => Some(place.as_ref()),
        _ => None,
    }
}

fn describe_all(terms: &[&Predicate], described: &mut Described, unknown: &mut Vec<String>) {
    let has = |name: &str| {
        terms
            .iter()
            .any(|term| matches!(term, Predicate::Identifier(identifier) if identifier == name))
    };
    let mode = terms.iter().find_map(|term| match term {
        Predicate::Equal(key, value) if key == "mode" => Some(value.as_ref()),
        _ => None,
    });
    let editor_kind = match mode {
        Some("full") if has("Editor") => Some("Code editor"),
        Some("auto_height") if has("Editor") => Some("Text box"),
        _ => None,
    };
    let is_special_editor = KINDS_OF_EDITOR.iter().any(|kind| has(kind));
    let mut places = Vec::new();
    'terms: for term in terms {
        match term {
            Predicate::Identifier(name) if name == "Editor" => {
                if !is_special_editor {
                    places.push(editor_kind.unwrap_or("Editor").to_string());
                }
            }
            Predicate::Equal(key, _) if key == "mode" && editor_kind.is_some() => {}
            Predicate::Identifier(name) => {
                for (place, condition, text) in CONDITIONS_OF_PLACES {
                    if name == condition && has(place) {
                        described.conditions.push(text.to_string());
                        continue 'terms;
                    }
                }
                let term = describe(term, unknown);
                places.extend(term.places);
                described.conditions.extend(term.conditions);
            }
            _ => {
                let mut term = describe(term, unknown);
                places.append(&mut term.places);
                described.merge(term);
            }
        }
    }
    if !places.is_empty() {
        described.places.push(places.join(" with "));
    }
}

fn describe_either(terms: &[&Predicate], described: &mut Described, unknown: &mut Vec<String>) {
    // `extension == csv || extension == tsv` is one thing to say.
    let extensions: Vec<String> = terms
        .iter()
        .filter_map(|term| match term {
            Predicate::Equal(key, value) if key == "extension" => Some(format!(".{value}")),
            _ => None,
        })
        .collect();
    if extensions.len() == terms.len() {
        described
            .conditions
            .push(format!("the file is a {} file", extensions.join(" or ")));
        return;
    }
    let mut texts: Vec<String> = Vec::new();
    for term in terms {
        let text = describe(term, unknown).text();
        if !texts.contains(&text) {
            texts.push(text);
        }
    }
    // `X || (X > Editor)` is `X` to the user.
    let all = texts.clone();
    texts.retain(|text| {
        !all.iter()
            .any(|other| text.starts_with(&format!("{other}, ")))
    });
    described.places.push(texts.join(" or "));
}

fn conjunction<'a>(predicate: &'a Predicate, terms: &mut Vec<&'a Predicate>) {
    match predicate {
        Predicate::And(left, right) => {
            conjunction(left, terms);
            conjunction(right, terms);
        }
        _ => terms.push(predicate),
    }
}

fn disjunction<'a>(predicate: &'a Predicate, terms: &mut Vec<&'a Predicate>) {
    match predicate {
        Predicate::Or(left, right) => {
            disjunction(left, terms);
            disjunction(right, terms);
        }
        _ => terms.push(predicate),
    }
}

fn condition(name: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    CONDITIONS.iter().find(|(known, _, _)| *known == name)
}

fn place(name: &str, unknown: &mut Vec<String>) -> String {
    match PLACES.iter().find(|(known, _)| *known == name) {
        Some((_, text)) => text.to_string(),
        None => {
            unknown.push(name.to_string());
            readable(name)
        }
    }
}

fn equality(key: &str, value: &str, is_equal: bool, unknown: &mut Vec<String>) -> String {
    let not = if is_equal { "" } else { "not " };
    match key {
        "mode" => match value {
            "full" => format!("it is {not}a code editor"),
            "auto_height" => format!("it is {not}a text box"),
            "single_line" => format!("it is {not}a one-line field"),
            _ => unknown_equality(key, value, is_equal, unknown),
        },
        "extension" => format!("the file is {not}a .{value} file"),
        "os" => format!("the system is {not}{value}"),
        "vim_mode" => format!("Vim is {not}in {} mode", value.replace('_', " ")),
        "vim_operator" => format!(
            "the Vim command so far is {not}“{}”",
            value.replace('_', " ")
        ),
        "edit_prediction_mode" if value == "eager" => {
            format!("edit predictions are {not}shown in the line")
        }
        "notebook_mode" => format!("the notebook is {not}in {value} mode"),
        _ => unknown_equality(key, value, is_equal, unknown),
    }
}

fn unknown_equality(key: &str, value: &str, is_equal: bool, unknown: &mut Vec<String>) -> String {
    unknown.push(format!("{key} == {value}"));
    let not = if is_equal { "" } else { "not " };
    format!(
        "{} is {not}{}",
        lowercase_first(&readable(key)),
        value.replace('_', " ")
    )
}

/// `SomeNewPanel` as `Some new panel`.
fn readable(name: &str) -> String {
    let mut text = String::new();
    let mut previous_was_lowercase = false;
    for character in name.chars() {
        if character == '_' {
            text.push(' ');
            previous_was_lowercase = false;
            continue;
        }
        if character.is_uppercase() && previous_was_lowercase {
            text.push(' ');
        }
        previous_was_lowercase = character.is_lowercase();
        if text.is_empty() {
            text.extend(character.to_uppercase());
        } else {
            text.extend(character.to_lowercase());
        }
    }
    text
}

/// For a name that follows another one. Abbreviations such as `HTTP` keep their letters.
fn lowercase_first(text: &str) -> String {
    let mut characters = text.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    let is_word = characters.clone().next().is_some_and(char::is_lowercase);
    // Names of features are written as their menus write them.
    let is_name = text
        .split_whitespace()
        .nth(1)
        .and_then(|word| word.chars().next())
        .is_some_and(char::is_uppercase);
    if is_word && !is_name {
        first.to_lowercase().chain(characters).collect()
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use settings::{KeymapFile, SettingsAssets};

    use super::*;

    /// The keymaps that Feather reads on Windows.
    const KEYMAPS: &[&str] = &[
        "keymaps/default-windows.json",
        "keymaps/initial.json",
        "keymaps/vim.json",
        "keymaps/specific-overrides.json",
        "keymaps/linux/atom.json",
        "keymaps/linux/cursor.json",
        "keymaps/linux/emacs.json",
        "keymaps/linux/jetbrains.json",
        "keymaps/linux/sublime_text.json",
        "keymaps/linux/vscode.json",
        "keymaps/feather/commit_window.json",
        "keymaps/feather/database.json",
        "keymaps/feather/default.json",
        "keymaps/feather/editor.json",
        "keymaps/feather/git_history.json",
        "keymaps/feather/http_client.json",
        "keymaps/feather/jetbrains.json",
        "keymaps/feather/merge.json",
        "keymaps/feather/templates.json",
        "keymaps/feather/tool_windows.json",
    ];

    fn words(context: &str) -> String {
        describe_context(context, &mut Vec::new())
    }

    #[test]
    fn contexts_read_as_plain_words() {
        for (context, text) in [
            (
                "DatabaseGrid && not_editing",
                "Database table, while no cell is edited",
            ),
            (
                "DatabaseGrid && editing > Editor",
                "Database table, text field, while a cell is edited",
            ),
            ("Editor && mode == full", "Code editor"),
            ("Terminal && selection", "Terminal, while text is selected"),
            ("!Terminal", "Anywhere, not in Terminal"),
            ("Workspace || !Workspace", "Anywhere"),
            ("Workspace && !(!(Editor && mode == full))", "Code editor"),
            (
                "Workspace && !(!(CommitPanel > CommitList))",
                "Commit window, list of commits",
            ),
            ("Picker > Editor", "Search field of a list"),
            (
                "FeatherSearchEverywhere > Picker > Editor",
                "Search Everywhere, text field",
            ),
            (
                "FileFinder || (FileFinder > Picker > Editor) || (FileFinder > Picker > menu)",
                "Go to File",
            ),
            (
                "Editor && (extension == csv || extension == tsv)",
                "Editor, while the file is a .csv or .tsv file",
            ),
            (
                "(TodoPanel || BookmarksPanel) && not_editing",
                "TODO tool window or Bookmarks tool window, while nothing is being edited",
            ),
        ] {
            assert_eq!(words(context), text, "{context}");
        }
    }

    #[test]
    fn an_unknown_context_reads_as_its_words() {
        let mut unknown = Vec::new();
        assert_eq!(
            describe_context("SomeNewPanel && very_busy", &mut unknown),
            "Some new panel with Very busy"
        );
        assert_eq!(unknown, ["SomeNewPanel", "very_busy"]);
        assert_eq!(words("Editor &&"), "Editor &&");
    }

    #[test]
    fn every_context_of_the_shipped_keymaps_has_words() {
        let mut without_words = Vec::new();
        for path in KEYMAPS {
            let keymap = KeymapFile::parse(&util::asset_str::<SettingsAssets>(path))
                .unwrap_or_else(|error| panic!("{path}: {error:#}"));
            for section in keymap.sections() {
                if !section.context.is_empty() {
                    describe_context(&section.context, &mut without_words);
                }
            }
        }
        without_words.sort();
        without_words.dedup();
        assert!(without_words.is_empty(), "{without_words:?}");
    }
}
