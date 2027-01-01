//! Which category each setting belongs to, and which settings never leave this computer.
//!
//! A setting that is in neither list is not synced. A test walks the settings schema and
//! fails until a new setting is put into one of them.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::LazyLock,
};

use serde_json::Value;
use settings::{PlatformOverrides, ReleaseChannelOverrides};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Ui,
    Keymap,
    CodeEditing,
    Tools,
    Extensions,
    System,
}

impl Category {
    pub const ALL: [Self; 6] = [
        Self::Ui,
        Self::Keymap,
        Self::CodeEditing,
        Self::Tools,
        Self::Extensions,
        Self::System,
    ];

    /// The name in the settings, in the archive and in the state file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Keymap => "keymap",
            Self::CodeEditing => "code_editing",
            Self::Tools => "tools",
            Self::Extensions => "extensions",
            Self::System => "system",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|category| category.name() == name)
    }
}

/// The files that are synced as a whole. `*` stands for any JSON file of the folder.
const FILES: [(&str, Category); 6] = [
    ("keymap.json", Category::Keymap),
    // The user's copies of keymaps, with the list of them.
    ("keymaps/*", Category::Keymap),
    ("tasks.json", Category::Tools),
    ("debug.json", Category::Tools),
    ("snippets/*", Category::CodeEditing),
    ("themes/*", Category::Ui),
];

const LONGEST_FILE_NAME: usize = 200;

const UI: &[&str] = &[
    "ui_font_size",
    "ui_font_family",
    "ui_font_fallbacks",
    "ui_font_features",
    "ui_font_weight",
    "buffer_font_family",
    "buffer_font_fallbacks",
    "buffer_font_size",
    "buffer_font_weight",
    "buffer_line_height",
    "buffer_font_features",
    "agent_ui_font_family",
    "agent_ui_font_size",
    "agent_buffer_font_family",
    "agent_buffer_font_size",
    "git_commit_buffer_font_size",
    "mermaid_font_family",
    "theme",
    "accent_color",
    "icon_theme",
    "unstable.ui_density",
    "unnecessary_code_fade",
    "ide_zoom",
    "experimental.theme_overrides",
    "theme_overrides",
    "active_pane_modifiers",
    "text_rendering_mode",
    "use_display_p3",
    "bottom_dock_layout",
    "pane_split_direction_horizontal",
    "pane_split_direction_vertical",
    "centered_layout",
    "show_call_status_icon",
    "drop_target_size",
    "accessible_mode",
    "max_tabs",
    "resize_all_panels_in_dock",
    "tool_window_stripes",
    "use_system_window_tabs",
    "fullscreen_mode",
    "zoomed_padding",
    "close_panel_on_toggle",
    "window_title_format",
    "window_title_separator",
    "window_decorations",
    "focus_follows_mouse",
    "command_palette",
    "file_finder",
    "call_hierarchy",
    "tabs",
    "tab_bar",
    "tab_switcher",
    "status_bar",
    "preview_tabs",
    "collaboration_panel",
    "image_viewer",
    "markdown_preview",
    "hide_mouse",
    "line_indicator_format",
    "outline_panel",
    "todo",
    "bookmarks_panel",
    "hierarchy_panel",
    "database",
    "http_client",
    "run_window",
    "project_panel",
    "reduce_motion",
    "title_bar",
];

const KEYMAP: &[&str] = &[
    "base_keymap",
    "command_aliases",
    "helix_mode",
    "vim",
    "vim_mode",
    "which_key",
];

const CODE_EDITING: &[&str] = &[
    "file_types",
    "lsp/*/enable_lsp_tasks",
    "lsp/*/fetch",
    "diagnostics",
    "live_templates",
    "global_lsp_settings",
    "modeline_lines",
    "cursor_blink",
    "cursor_shape",
    "cursor_animation",
    "snippet_sort_order",
    "current_line_highlight",
    "selection_highlight",
    "rounded_selection",
    "lsp_highlight_debounce",
    "hover_popover_enabled",
    "hover_popover_delay",
    "hover_popover_sticky",
    "hover_popover_hiding_delay",
    "toolbar",
    "scrollbar",
    "minimap",
    "gutter",
    "scroll_beyond_last_line",
    "vertical_scroll_margin",
    "autoscroll_on_clicks",
    "horizontal_scroll_margin",
    "scroll_sensitivity",
    "mouse_wheel_zoom",
    "fast_scroll_sensitivity",
    "sticky_scroll",
    "relative_line_numbers",
    "seed_search_query_from_cursor",
    "use_smartcase_search",
    "multi_cursor_modifier",
    "redact_private_values",
    "expand_excerpt_lines",
    "excerpt_context_lines",
    "middle_click_paste",
    "double_click_in_multibuffer",
    "search_wrap",
    "search",
    "auto_signature_help",
    "language_detection",
    "show_signature_help_after_edits",
    "minimum_contrast_for_highlights",
    "go_to_definition_fallback",
    "lsp_results_location",
    "go_to_definition_scroll_strategy",
    "diagnostics_max_severity",
    "inline_code_actions",
    "drag_and_drop_selection",
    "code_lens",
    "lsp_document_colors",
    "lsp_document_links",
    "completion_menu_scrollbar",
    "completion_detail_alignment",
    "completion_menu_item_kind",
    // The line above declarations.
    "code_vision",
    "diff_view_style",
    "minimum_split_diff_width",
];

/// Set for all languages, and again for each language under `languages`.
const LANGUAGE: &[&str] = &[
    "tab_size",
    "hard_tabs",
    "soft_wrap",
    "soft_wrap_indent",
    "preferred_line_length",
    "show_wrap_guides",
    "wrap_guides",
    "indent_guides",
    "format_on_save",
    "remove_trailing_whitespace_on_save",
    "ensure_final_newline_on_save",
    "line_ending",
    "formatter",
    "prettier",
    "jsx_tag_auto_close",
    "enable_language_server",
    "language_servers",
    "semantic_tokens",
    "document_folding_ranges",
    "document_symbols",
    "allow_rewrap",
    "show_edit_predictions",
    "edit_predictions_disabled_in",
    "show_whitespaces",
    "whitespace_map",
    "extend_comment_on_newline",
    "extend_list_on_newline",
    "indent_list_on_tab",
    "inlay_hints",
    "use_autoclose",
    "bracket_scope_highlight",
    "use_auto_surround",
    "always_treat_brackets_as_autoclosed",
    "use_on_type_format",
    "code_actions_on_format",
    "linked_edits",
    "auto_indent",
    "auto_indent_on_paste",
    "tasks/enabled",
    "tasks/prefer_lsp",
    "show_completions_on_input",
    "show_completion_documentation",
    "completions",
    "debuggers",
    "word_diff_enabled",
    "colorize_brackets",
];

const TOOLS: &[&str] = &[
    "edit_predictions/button",
    "edit_predictions/provider",
    "edit_predictions/disabled_globs",
    "edit_predictions/mode",
    "edit_predictions/copilot/enable_next_edit_suggestions",
    "edit_predictions/copilot/prediction_debounce",
    "edit_predictions/codestral/model",
    "edit_predictions/codestral/max_tokens",
    "edit_predictions/codestral/prediction_debounce",
    "edit_predictions/ollama/model",
    "edit_predictions/ollama/max_output_tokens",
    "edit_predictions/ollama/prompt_format",
    "edit_predictions/ollama/prediction_debounce",
    "edit_predictions/open_ai_compatible_api/model",
    "edit_predictions/open_ai_compatible_api/prompt_format",
    "edit_predictions/open_ai_compatible_api/max_output_tokens",
    "edit_predictions/open_ai_compatible_api/prediction_debounce",
    "edit_predictions/zed",
    "edit_predictions/mercury",
    "agent/enabled",
    "agent/button",
    "agent/dock",
    "agent/flexible",
    "agent/sidebar_side",
    "agent/threads_sidebar_default_width",
    "agent/threads_sidebar_auto_open",
    "agent/max_idle_retained_threads",
    "agent/idle_process_minutes",
    "agent/background_answer_minutes",
    "agent/unknown_jobs_on_close",
    "agent/terminal_code_tools",
    "agent/session_copy_files",
    "agent/show_outside_sessions",
    "agent/show_claude_print_sessions",
    "agent/threads_sidebar",
    "agent/default_width",
    "agent/default_height",
    "agent/limit_content_width",
    "agent/max_content_width",
    "agent/default_model",
    "agent/subagent_model",
    "agent/favorite_models",
    "agent/inline_assistant_model",
    "agent/inline_assistant_use_streaming_tools",
    "agent/commit_message_model",
    "agent/commit_message_include_project_rules",
    "agent/thread_summary_model",
    "agent/compaction_model",
    "agent/inline_alternatives",
    "agent/default_profile",
    "agent/profiles",
    "agent/notify_when_agent_waiting",
    "agent/play_sound_when_agent_done",
    "agent/prevent_idle_sleep",
    "agent/single_file_review",
    "agent/model_parameters",
    "agent/auto_compact",
    "agent/enable_feedback",
    "agent/expand_edit_card",
    "agent/expand_terminal_card",
    "agent/terminal_output_limit_bytes",
    "agent/thinking_display",
    "agent/cancel_generation_on_terminal_stop",
    "agent/use_modifier_to_send",
    "agent/message_editor_min_lines",
    "agent/show_turn_stats",
    "agent/show_merge_conflict_indicator",
    "agent/auto_generate_thread_titles",
    "language_models/anthropic/available_models",
    "language_models/bedrock/available_models",
    "language_models/bedrock/mantle_available_models",
    "language_models/bedrock/region",
    "language_models/bedrock/allow_global",
    "language_models/deepseek/available_models",
    "language_models/google/available_models",
    "language_models/llama.cpp/auto_discover",
    "language_models/llama.cpp/available_models",
    "language_models/llama.cpp/context_window",
    "language_models/lmstudio/available_models",
    "language_models/mistral/available_models",
    "language_models/ollama/auto_discover",
    "language_models/ollama/available_models",
    "language_models/ollama/context_window",
    "language_models/opencode/show_zen_models",
    "language_models/opencode/show_go_models",
    "language_models/open_router/available_models",
    "language_models/openai/available_models",
    "language_models/vercel_ai_gateway/available_models",
    "language_models/x_ai/available_models",
    "language_models/zed.dev/available_models",
    "terminal/detect_venv",
    "terminal/path_hyperlink_regexes",
    "terminal/path_hyperlink_timeout_ms",
    "terminal/font_size",
    "terminal/font_family",
    "terminal/font_fallbacks",
    "terminal/line_height",
    "terminal/font_features",
    "terminal/font_weight",
    "terminal/cursor_shape",
    "terminal/blinking",
    "terminal/alternate_scroll",
    "terminal/option_as_meta",
    "terminal/copy_on_select",
    "terminal/keep_selection_on_copy",
    "terminal/open_links_in_mouse_mode",
    "terminal/button",
    "terminal/dock",
    "terminal/starts_open",
    "terminal/flexible",
    "terminal/default_width",
    "terminal/default_height",
    "terminal/max_scroll_history_lines",
    "terminal/scroll_multiplier",
    "terminal/toolbar",
    "terminal/scrollbar",
    "terminal/minimum_contrast",
    "terminal/show_count_badge",
    "terminal/bell",
    "terminal/completion",
    "git/auto_fetch",
    "git/blame",
    "git/branch_picker",
    "git/commit_view",
    "git/date_format",
    "git/diff_base",
    "git/disable_git",
    "git/enable_diff",
    "git/enable_status",
    "git/file_diff",
    "git/git_gutter",
    "git/gutter_debounce",
    "git/hunk_style",
    "git/inline_blame",
    "git/path_style",
    "git/protected_branches",
    "git/show_stage_restore_buttons",
    "git/stash_picker",
    "git/when_files_are_created",
    "git/when_files_are_deleted",
    "git_panel",
    "git_graph",
    "debugger",
    "repl",
    "jupyter/enabled",
    "journal/hour_format",
    "context_server_timeout",
    "load_direnv",
    "disable_ai",
];

const EXTENSIONS: &[&str] = &[
    "auto_install_extensions",
    "auto_update_extensions",
    "suggest_extensions",
];

const SYSTEM: &[&str] = &[
    "confirm_quit",
    "autosave",
    "restore_on_startup",
    "cli_default_open_behavior",
    "default_open_behavior",
    "open_project_in",
    "restore_on_file_reopen",
    "reveal_if_open",
    "when_closing_with_no_tabs",
    "use_system_path_prompts",
    "use_system_prompts",
    "on_new_window",
    "on_last_window_closed",
    "close_on_file_delete",
    "prevent_sharing_in_public_channels",
    "file_scan_exclusions",
    "file_scan_inclusions",
    "scan_symlinks",
    "file_scan_depth",
    "private_files",
    "hidden_files",
    "read_only_files",
    "auto_update",
    "calls",
    "efficiency_mode",
    "local_history",
    "session/restore_unsaved_buffers",
    "profiles/*/base",
];

/// Settings that never leave this computer, with the reason.
pub const STAYING_SETTINGS: &[(&str, &[&str])] = &[
    (
        "the settings of Backup and Sync itself",
        &["backup_and_sync"],
    ),
    (
        "the address of a server, which can hold a password or lead to this computer",
        &[
            "proxy",
            "server_url",
            "credentials_url",
            "git_hosting_providers",
            "copilot/enterprise_uri",
            "edit_predictions/copilot/proxy",
            "edit_predictions/copilot/proxy_no_verify",
            "edit_predictions/codestral/api_url",
            "edit_predictions/ollama/api_url",
            "edit_predictions/open_ai_compatible_api/api_url",
            "language_models/anthropic_compatible",
            "language_models/openai_compatible",
            "language_models/anthropic/api_url",
            "language_models/bedrock/endpoint_url",
            "language_models/deepseek/api_url",
            "language_models/google/api_url",
            "language_models/llama.cpp/api_url",
            "language_models/lmstudio/api_url",
            "language_models/mistral/api_url",
            "language_models/ollama/api_url",
            "language_models/opencode/api_url",
            "language_models/opencode/available_models",
            "language_models/open_router/api_url",
            "language_models/openai/api_url",
            "language_models/vercel_ai_gateway/api_url",
            "language_models/x_ai/api_url",
        ],
    ),
    (
        "an API key or request headers, which sign in to a service",
        &[
            "language_models/anthropic/custom_headers",
            "language_models/bedrock/custom_headers",
            "language_models/deepseek/custom_headers",
            "language_models/google/custom_headers",
            "language_models/llama.cpp/custom_headers",
            "language_models/lmstudio/api_key",
            "language_models/lmstudio/custom_headers",
            "language_models/mistral/custom_headers",
            "language_models/ollama/custom_headers",
            "language_models/opencode/custom_headers",
            "language_models/open_router/custom_headers",
            "language_models/openai/custom_headers",
            "language_models/vercel_ai_gateway/custom_headers",
            "language_models/x_ai/custom_headers",
        ],
    ),
    (
        "the account that this computer signs in with",
        &[
            "language_models/bedrock/profile",
            "language_models/bedrock/authentication_method",
            "language_models/bedrock/guardrail_identifier",
            "language_models/bedrock/guardrail_version",
        ],
    ),
    (
        "paths, arguments and environment variables of programs, which can hold passwords",
        &[
            "context_servers",
            "agent_servers",
            "dap",
            "lsp/*/binary",
            "terminal/env",
            "tasks/variables",
        ],
    ),
    (
        "a program or folder of this computer",
        &[
            "terminal/shell",
            "terminal/working_directory",
            "git/worktree_directory",
            "journal/path",
            "node",
        ],
    ),
    ("a picture on this computer", &["background_image"]),
    (
        "free-form options of a language server, which can hold passwords",
        &["lsp/*/initialization_options", "lsp/*/settings"],
    ),
    (
        "a command line, which can hold passwords",
        &["agent/terminal_init_command"],
    ),
    (
        "free text of the user",
        &["agent/commit_message_instructions"],
    ),
    (
        "a connection of this computer",
        &[
            "ssh_connections",
            "wsl_connections",
            "dev_container_connections",
            "read_ssh_config",
            "use_podman",
            "dev_container_use_buildkit",
        ],
    ),
    (
        "a permission or consent, which is given on each computer",
        &[
            "agent/tool_permissions",
            "agent/sandbox_permissions",
            // A preset holds the mode of the agent, and with it what the agent may do.
            "agent/session_presets",
            "granted_extension_capabilities",
            "experimental/permissions",
            "session/trust_all_worktrees",
            "telemetry",
            "edit_predictions/allow_data_collection",
        ],
    ),
    (
        "devices and programs of this computer",
        &["audio", "jupyter/kernel_selections"],
    ),
    (
        "a switch for finding problems on this computer",
        &["log", "feature_flags", "instrumentation"],
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Sync(Category),
    Stay,
}

#[derive(Default)]
struct RuleNode {
    rule: Option<Rule>,
    children: HashMap<&'static str, RuleNode>,
}

impl RuleNode {
    fn insert(&mut self, path: impl Iterator<Item = &'static str>, rule: Rule) {
        let mut node = self;
        for key in path {
            node = node.children.entry(key).or_default();
        }
        node.rule = Some(rule);
    }

    fn child(&self, key: &str) -> Option<(&'static str, &RuleNode)> {
        self.children
            .get_key_value(key)
            .or_else(|| self.children.get_key_value("*"))
            .map(|(pattern, node)| (*pattern, node))
    }
}

static RULES: LazyLock<RuleNode> = LazyLock::new(|| {
    let mut root = RuleNode::default();
    for (category, patterns) in [
        (Category::Ui, UI),
        (Category::Keymap, KEYMAP),
        (Category::CodeEditing, CODE_EDITING),
        (Category::Tools, TOOLS),
        (Category::Extensions, EXTENSIONS),
        (Category::System, SYSTEM),
    ] {
        for pattern in patterns {
            root.insert(pattern.split('/'), Rule::Sync(category));
        }
    }
    for pattern in LANGUAGE {
        let rule = Rule::Sync(Category::CodeEditing);
        root.insert(pattern.split('/'), rule);
        root.insert(
            ["languages", "*"].into_iter().chain(pattern.split('/')),
            rule,
        );
    }
    for (_, patterns) in STAYING_SETTINGS {
        for pattern in *patterns {
            root.insert(pattern.split('/'), Rule::Stay);
        }
    }
    root.insert(
        ["languages", "*", "tasks", "variables"].into_iter(),
        Rule::Stay,
    );
    root
});

static KNOWN_PATTERNS: LazyLock<BTreeMap<Category, BTreeSet<String>>> = LazyLock::new(|| {
    fn collect(
        node: &RuleNode,
        path: &mut Vec<&'static str>,
        patterns: &mut BTreeMap<Category, BTreeSet<String>>,
    ) {
        if let Some(Rule::Sync(category)) = node.rule {
            patterns
                .entry(category)
                .or_default()
                .insert(format!("/{}", path.join("/")));
        }
        for (key, child) in &node.children {
            path.push(*key);
            collect(child, path, patterns);
            path.pop();
        }
    }

    let mut patterns = BTreeMap::new();
    collect(&RULES, &mut Vec::new(), &mut patterns);
    for (file, category) in FILES {
        patterns
            .entry(category)
            .or_default()
            .insert(file.to_string());
    }
    patterns
});

/// The patterns of everything this version can sync in a category.
pub(crate) fn known_patterns(category: Category) -> &'static BTreeSet<String> {
    static EMPTY: BTreeSet<String> = BTreeSet::new();
    KNOWN_PATTERNS.get(&category).unwrap_or(&EMPTY)
}

/// The pattern and the category of a synced item: a setting, whose key is a JSON pointer,
/// or a file. `None` for everything this version does not sync.
pub(crate) fn classify(key: &str) -> Option<(String, Category)> {
    if key.starts_with('/') {
        let path = decode_pointer(key)?;
        let path = path.iter().map(String::as_str).collect::<Vec<_>>();
        let mut node = &*RULES;
        let mut pattern = String::new();
        for key in path.get(layer_depth(&path)..)? {
            let (matched, child) = node.child(key)?;
            pattern.push('/');
            pattern.push_str(matched);
            node = child;
        }
        match node.rule? {
            Rule::Sync(category) => Some((pattern, category)),
            Rule::Stay => None,
        }
    } else {
        let pattern = match key.split_once('/') {
            Some((folder, name)) if is_usable_file_name(name) => format!("{folder}/*"),
            Some(_) => return None,
            None => key.to_string(),
        };
        FILES
            .into_iter()
            .find(|(file, _)| *file == pattern)
            .map(|(_, category)| (pattern, category))
    }
}

/// Whether the setting, or the pattern of settings, is one that must not leave this computer.
/// An archive can still hold it when an older version of Feather synced it.
pub(crate) fn never_leaves(key: &str) -> bool {
    let Some(path) = decode_pointer(key) else {
        return false;
    };
    let path = path.iter().map(String::as_str).collect::<Vec<_>>();
    let mut node = &*RULES;
    for key in path.get(layer_depth(&path)..).unwrap_or_default() {
        let Some((_, child)) = node.child(key) else {
            return false;
        };
        if child.rule == Some(Rule::Stay) {
            return true;
        }
        node = child;
    }
    false
}

/// Whether a file of this name can be stored in the archive and created on every computer.
pub(crate) fn is_usable_file_name(name: &str) -> bool {
    const RESERVED_ON_WINDOWS: [&str; 4] = ["con", "prn", "aux", "nul"];
    let lowercase = name.to_lowercase();
    let stem = lowercase.split('.').next().unwrap_or_default().trim_end();
    let is_numbered_device = ["com", "lpt"].iter().any(|device| {
        stem.strip_prefix(device)
            .is_some_and(|number| number.chars().count() == 1)
    });
    lowercase.ends_with(".json")
        && name.len() <= LONGEST_FILE_NAME
        && !name.starts_with('.')
        && !name.contains(|character: char| {
            character.is_control() || r#"/\:*?"<>|"#.contains(character)
        })
        && !RESERVED_ON_WINDOWS.contains(&stem)
        && !is_numbered_device
}

/// Settings can be repeated for a release channel, an operating system and a profile. Returns
/// how many leading keys name such a layer.
fn layer_depth(path: &[&str]) -> usize {
    match path {
        ["profiles", _, "settings", _, ..] => 3,
        [first, _, ..] if is_override_key(first) => 1,
        _ => 0,
    }
}

fn is_override_key(key: &str) -> bool {
    ReleaseChannelOverrides::OVERRIDE_KEYS.contains(&key)
        || PlatformOverrides::OVERRIDE_KEYS.contains(&key)
}

/// The synced settings of a settings file, in all layers, by their JSON pointer.
pub(crate) fn synced_settings(settings: &Value) -> Vec<(String, Category, Value)> {
    fn collect(
        node: &RuleNode,
        value: &Value,
        path: &mut Vec<String>,
        found: &mut Vec<(String, Category, Value)>,
    ) {
        let Some(object) = value.as_object() else {
            return;
        };
        for (key, value) in object {
            let Some((_, child)) = node.child(key) else {
                continue;
            };
            path.push(key.clone());
            match child.rule {
                Some(Rule::Sync(category)) => {
                    found.push((encode_pointer(path), category, value.clone()));
                }
                Some(Rule::Stay) => {}
                None => collect(child, value, path, found),
            }
            path.pop();
        }
    }

    let mut found = Vec::new();
    collect(&RULES, settings, &mut Vec::new(), &mut found);
    for key in ReleaseChannelOverrides::OVERRIDE_KEYS
        .iter()
        .chain(PlatformOverrides::OVERRIDE_KEYS)
    {
        if let Some(layer) = settings.get(key) {
            collect(&RULES, layer, &mut vec![key.to_string()], &mut found);
        }
    }
    let profiles = settings.get("profiles").and_then(Value::as_object);
    for (name, profile) in profiles.into_iter().flatten() {
        if let Some(layer) = profile.get("settings") {
            let mut path = vec!["profiles".into(), name.clone(), "settings".into()];
            collect(&RULES, layer, &mut path, &mut found);
        }
    }
    found
}

fn encode_pointer(path: &[String]) -> String {
    path.iter()
        .map(|key| format!("/{}", key.replace('~', "~0").replace('/', "~1")))
        .collect()
}

pub(crate) fn decode_pointer(pointer: &str) -> Option<Vec<String>> {
    Some(
        pointer
            .strip_prefix('/')?
            .split('/')
            .map(|key| key.replace("~1", "/").replace("~0", "~"))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Names that can mean a secret, a path or an address. A synced setting that contains one
    /// has to be looked at by a person, who then adds it to `REVIEWED`.
    const SUSPICIOUS: &[&str] = &[
        "key",
        "keys",
        "token",
        "secret",
        "secrets",
        "password",
        "credential",
        "credentials",
        "auth",
        "authentication",
        "env",
        "environment",
        "header",
        "headers",
        "proxy",
        "url",
        "urls",
        "uri",
        "path",
        "paths",
        "directory",
        "directories",
        "dir",
        "command",
        "args",
        "arguments",
        "host",
        "hosts",
        "user",
        "username",
        "binary",
        "script",
    ];

    /// Parts of synced settings that look suspicious, or whose content the schema does not
    /// restrict, and that hold neither a secret nor something of one computer. Values with a
    /// path of this computer or a password in an address are still kept back one by one.
    const REVIEWED: &[&str] = &[
        "agent/profiles/*/tools/ask_user",
        "agent/profiles/*/tools/copy_path",
        "agent/profiles/*/tools/create_directory",
        "agent/profiles/*/tools/delete_path",
        "agent/profiles/*/tools/find_path",
        "agent/profiles/*/tools/list_directory",
        "agent/profiles/*/tools/move_path",
        "command_aliases/*",
        "command_palette/use_command_history",
        "formatter/external/arguments",
        "formatter/external/command",
        "global_lsp_settings/semantic_token_rules",
        "global_lsp_settings/semantic_token_rules/rules/token_modifiers",
        "global_lsp_settings/semantic_token_rules/rules/token_type",
        "global_lsp_settings/semantic_token_rules/token_modifiers",
        "global_lsp_settings/semantic_token_rules/token_type",
        "language_models/anthropic/available_models/cache_configuration/min_total_token",
        "language_models/anthropic/available_models/extra_beta_headers",
        "language_models/bedrock/available_models/cache_configuration/min_total_token",
        "language_models/vercel_ai_gateway/available_models/capabilities/prompt_cache_key",
        "language_models/zed.dev/available_models/cache_configuration/min_total_token",
        "language_models/zed.dev/available_models/extra_beta_headers",
        "prettier/*",
        "terminal/detect_venv/on/activate_script",
        "terminal/detect_venv/on/directories",
        "title_bar/show_user_menu",
        "title_bar/show_user_picture",
    ];

    struct SchemaWalk<'a> {
        definitions: &'a Value,
        properties: BTreeMap<String, &'a Value>,
    }

    impl<'a> SchemaWalk<'a> {
        fn properties_of(schema: &'a Value, root: &'a Value) -> BTreeMap<String, &'a Value> {
            let mut walk = Self {
                definitions: root,
                properties: BTreeMap::new(),
            };
            walk.visit(schema, 0);
            walk.properties
        }

        fn visit(&mut self, schema: &'a Value, depth: usize) {
            assert!(depth < 32, "the schema refers to itself");
            if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
                let target = reference
                    .strip_prefix('#')
                    .and_then(|pointer| self.definitions.pointer(pointer))
                    .unwrap_or_else(|| panic!("unknown schema reference {reference}"));
                self.visit(target, depth + 1);
            }
            for combination in ["anyOf", "oneOf", "allOf", "prefixItems"] {
                for part in schema
                    .get(combination)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    self.visit(part, depth + 1);
                }
            }
            if let Some(items) = schema.get("items") {
                self.visit(items, depth + 1);
            }
            for (name, property) in schema
                .get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                self.properties.insert(name.clone(), property);
            }
            for (_, property) in schema
                .get("patternProperties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                self.properties.insert("*".into(), property);
            }
            if let Some(property) = schema.get("additionalProperties")
                && property != &Value::Bool(false)
            {
                self.properties.insert("*".into(), property);
            }
        }
    }

    fn is_unrestricted(schema: &Value, root: &Value) -> bool {
        if let Some(target) = schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| root.pointer(reference.strip_prefix('#')?))
        {
            return is_unrestricted(target, root);
        }
        const RESTRICTIONS: [&str; 8] = [
            "type",
            "enum",
            "const",
            "anyOf",
            "oneOf",
            "allOf",
            "properties",
            "not",
        ];
        for combination in ["anyOf", "oneOf"] {
            let parts = schema.get(combination).and_then(Value::as_array);
            if parts
                .into_iter()
                .flatten()
                .any(|part| is_unrestricted(part, root))
            {
                return true;
            }
        }
        match schema {
            Value::Bool(allowed) => *allowed,
            Value::Object(schema) => !RESTRICTIONS.iter().any(|key| schema.contains_key(*key)),
            _ => false,
        }
    }

    fn settings_schema() -> Value {
        schemars::schema_for!(settings::SettingsContent).to_value()
    }

    fn find_unlisted(
        node: &RuleNode,
        schema: &Value,
        root: &Value,
        path: &str,
        unlisted: &mut Vec<String>,
    ) {
        for (key, property) in SchemaWalk::properties_of(schema, root) {
            let path = format!("{path}{key}");
            match node.child(&key) {
                None => unlisted.push(path),
                Some((_, child)) if child.rule.is_some() => {}
                Some((_, child)) => {
                    find_unlisted(child, property, root, &format!("{path}/"), unlisted)
                }
            }
        }
    }

    #[test]
    fn test_every_setting_has_a_category_or_a_reason_to_stay() {
        let schema = settings_schema();
        let mut unlisted = Vec::new();
        find_unlisted(&RULES, &schema, &schema, "", &mut unlisted);
        assert!(
            SchemaWalk::properties_of(&schema, &schema).len() > 150,
            "the schema was not read"
        );
        assert_eq!(
            unlisted,
            Vec::<String>::new(),
            "these settings need a category in setting_categories.rs, or an entry in \
             STAYING_SETTINGS when they can hold a secret or belong to one computer"
        );
    }

    #[test]
    fn test_every_layer_of_the_settings_file_is_handled() {
        let user_schema = schemars::schema_for!(settings::UserSettingsContent).to_value();
        let schema = settings_schema();
        let plain = SchemaWalk::properties_of(&schema, &schema);
        let layers = SchemaWalk::properties_of(&user_schema, &user_schema)
            .into_keys()
            .filter(|key| !plain.contains_key(key))
            .filter(|key| key != "profiles" && !is_override_key(key))
            .collect::<Vec<_>>();
        assert_eq!(layers, Vec::<String>::new());
    }

    #[test]
    fn test_synced_settings_hold_nothing_suspicious() {
        fn check(schema: &Value, root: &Value, path: &str, depth: usize, found: &mut Vec<String>) {
            // Deep enough for every setting, and an end for a schema that contains itself.
            if depth > 12 {
                return;
            }
            if is_unrestricted(schema, root) {
                found.push(path.to_string());
            }
            for (key, property) in SchemaWalk::properties_of(schema, root) {
                let path = format!("{path}/{key}");
                if key
                    .split(['_', '.', '-'])
                    .any(|word| SUSPICIOUS.contains(&word))
                {
                    found.push(path.clone());
                }
                check(property, root, &path, depth + 1, found);
            }
        }

        fn visit(
            node: &RuleNode,
            schema: &Value,
            root: &Value,
            path: &str,
            found: &mut Vec<String>,
        ) {
            for (key, property) in SchemaWalk::properties_of(schema, root) {
                let Some((_, child)) = node.child(&key) else {
                    continue;
                };
                let path = format!("{path}{key}");
                match child.rule {
                    Some(Rule::Stay) => {}
                    Some(Rule::Sync(_)) => check(property, root, &path, 0, found),
                    None => visit(child, property, root, &format!("{path}/"), found),
                }
            }
        }

        let schema = settings_schema();
        let mut found = Vec::new();
        visit(&RULES, &schema, &schema, "", &mut found);
        let mut unreviewed = found
            .iter()
            .map(|path| {
                path.strip_prefix("languages/*/")
                    .unwrap_or(path)
                    .to_string()
            })
            .filter(|path| !REVIEWED.contains(&path.as_str()))
            .collect::<Vec<_>>();
        unreviewed.sort();
        unreviewed.dedup();
        assert_eq!(unreviewed, Vec::<String>::new());
    }

    #[test]
    fn test_no_setting_is_listed_twice() {
        let mut seen = BTreeSet::new();
        for pattern in [
            UI,
            KEYMAP,
            CODE_EDITING,
            LANGUAGE,
            TOOLS,
            EXTENSIONS,
            SYSTEM,
        ]
        .into_iter()
        .chain(STAYING_SETTINGS.iter().map(|(_, patterns)| *patterns))
        .flatten()
        {
            assert!(seen.insert(*pattern), "{pattern} is listed twice");
        }
        for pattern in &seen {
            let parents = pattern
                .match_indices('/')
                .map(|(index, _)| &pattern[..index]);
            for parent in parents {
                assert!(!seen.contains(parent), "{pattern} is a part of {parent}");
            }
        }
    }

    #[test]
    fn test_staying_settings_are_left_out_in_every_layer() {
        fn planted(pattern: &str) -> Value {
            pattern
                .rsplit('/')
                .fold(json!("planted secret"), |value, key| {
                    let key = if key == "*" { "Any name" } else { key };
                    json!({ key: value })
                })
        }

        for (_, patterns) in STAYING_SETTINGS {
            for pattern in *patterns {
                let settings = planted(pattern);
                let mut user_settings = settings.clone();
                for key in ReleaseChannelOverrides::OVERRIDE_KEYS
                    .iter()
                    .chain(PlatformOverrides::OVERRIDE_KEYS)
                {
                    user_settings[*key] = settings.clone();
                }
                user_settings["profiles"] = json!({ "Work": { "settings": settings } });
                assert_eq!(synced_settings(&user_settings), Vec::new(), "{pattern}");
            }
        }
    }

    #[test]
    fn test_settings_are_found_in_every_layer() {
        let settings = json!({
            "tab_size": 2,
            "unknown_setting": true,
            "windows": { "tab_size": 4 },
            "preview": { "vim_mode": true },
            "languages": { "C/C++": { "tab_size": 8, "tasks": { "variables": { "A": "b" } } } },
            "profiles": { "Work ~": { "base": "default", "settings": { "ui_font_size": 20 } } },
        });
        let mut found = synced_settings(&settings);
        found.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            found,
            vec![
                (
                    "/languages/C~1C++/tab_size".into(),
                    Category::CodeEditing,
                    json!(8)
                ),
                ("/preview/vim_mode".into(), Category::Keymap, json!(true)),
                (
                    "/profiles/Work ~0/base".into(),
                    Category::System,
                    json!("default")
                ),
                (
                    "/profiles/Work ~0/settings/ui_font_size".into(),
                    Category::Ui,
                    json!(20)
                ),
                ("/tab_size".into(), Category::CodeEditing, json!(2)),
                ("/windows/tab_size".into(), Category::CodeEditing, json!(4)),
            ]
        );
        for (pointer, category, _) in found {
            let (pattern, classified) = classify(&pointer).expect("a synced setting");
            assert_eq!(classified, category);
            assert!(known_patterns(category).contains(&pattern), "{pattern}");
        }
    }

    #[test]
    fn test_only_expected_items_are_accepted() {
        for key in [
            "keymap.json",
            "tasks.json",
            "debug.json",
            "snippets/rust.json",
            "themes/My Theme.json",
            "keymaps/index.json",
        ] {
            assert!(classify(key).is_some(), "{key}");
        }
        for key in [
            "",
            "settings.json",
            "themes/",
            "themes/../keymap.json",
            "themes/..",
            "themes/a/b.json",
            r"themes/..\keymap.json",
            r"themes/C:\theme.json",
            "themes/con.json",
            "themes/LPT1.json",
            "themes/theme.exe",
            "themes/.json",
            "../keymap.json",
            "C:/keymap.json",
            "other/file.json",
            "/proxy",
            "/windows/proxy",
            "/profiles/Work/settings/proxy",
            "/agent",
            "/languages/Rust",
            "/tab_size/deeper",
            "/not_a_setting",
        ] {
            assert_eq!(classify(key), None, "{key}");
        }
    }
}
