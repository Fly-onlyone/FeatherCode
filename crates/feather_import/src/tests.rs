use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use fs::{FakeFs, Fs};
use gpui::{Focusable as _, TestAppContext, WeakEntity};
use serde_json::{Value, json};
use settings::{BaseKeymapContent, KeymapFile, Settings as _, SettingsStore, UiDensity};
use theme::Appearance;
use util::path;

use crate::{
    Choices, Places, Preview,
    color_scheme::{self, ThemeImport},
    counterparts::COUNTERPARTS,
    discovery, import,
    import_modal::ImportModal,
    keymap::{self, Shortcut, SourceKeymap, canonical, keystroke},
    load_preview,
    plan::{self, KeymapPlan, PlannedBinding, Section},
    user_keymap,
};

fn keys(first: &str) -> Shortcut {
    Shortcut::Keys {
        first: first.to_string(),
        second: None,
    }
}

fn plan_of(overrides: &[(&str, &[Shortcut])]) -> KeymapPlan {
    let overrides: BTreeMap<String, Vec<Shortcut>> = overrides
        .iter()
        .map(|(id, shortcuts)| (id.to_string(), shortcuts.to_vec()))
        .collect();
    plan::plan(&SourceKeymap {
        name: "Mine".to_string(),
        overrides,
        missing_parent: None,
    })
    .expect("the bundled keymaps can be read")
}

fn bound<'a>(plan: &'a KeymapPlan, keys: &str) -> Vec<&'a PlannedBinding> {
    plan.bindings
        .iter()
        .filter(|binding| binding.keys == keys)
        .collect()
}

fn block_of(plan: &KeymapPlan) -> Option<user_keymap::Block> {
    user_keymap::render_block(plan).expect("the plan can be written")
}

fn merged(contents: &str, plan: &KeymapPlan) -> Option<String> {
    user_keymap::merge(contents, block_of(plan).as_ref()).expect("the keymap can be merged")
}

#[test]
fn test_every_action_of_the_table_exists() {
    let bundled = [
        include_str!("../../../assets/keymaps/default-windows.json"),
        include_str!("../../../assets/keymaps/linux/jetbrains.json"),
        include_str!("../../../assets/keymaps/feather/jetbrains.json"),
    ];
    let mut known = Vec::new();
    for text in bundled {
        for section in settings::parse_json_with_comments::<Vec<Section>>(text)
            .expect("a bundled keymap can be read")
        {
            for action in section.bindings.values() {
                let name = action.get(0).unwrap_or(action);
                known.extend(name.as_str().map(str::to_string));
            }
        }
    }
    // Registered actions that no bundled keymap gives a key.
    known.extend(
        [
            "debugger::RunToCursor",
            "editor::AutoIndent",
            "editor::CopyFileLocation",
            "editor::GoToNextBookmark",
            "editor::GoToPreviousBookmark",
            "editor::SpawnNearestTask",
            "feather_run::EditConfigurations",
            "git::FileHistory",
            "git::Init",
            "git::StashAll",
            "git::StashPop",
            "git_graph::Open",
            "workspace::ActivateNextPane",
            "zed::ResetBufferFontSize",
        ]
        .map(str::to_string),
    );

    for entry in COUNTERPARTS {
        for target in entry.targets {
            let name = if target.action.starts_with('[') {
                let value: Value = serde_json::from_str(target.action).expect("an action in JSON");
                value[0].as_str().expect("an action name").to_string()
            } else {
                target.action.to_string()
            };
            assert!(known.contains(&name), "{}: unknown action {name}", entry.id);
        }
        for java in entry.defaults {
            assert!(keystroke(java).is_some(), "{}: bad keys {java}", entry.id);
        }
    }
}

#[test]
fn test_keystrokes_with_odd_names() {
    for (java, expected) in [
        ("control OPEN_BRACKET", "ctrl-["),
        ("control BACK_QUOTE", "ctrl-`"),
        ("control BACK_SLASH", "ctrl-\\"),
        ("control MINUS", "ctrl--"),
        ("control NUMPAD5", "ctrl-5"),
        ("control ADD", "ctrl-+"),
        ("shift control alt DOWN", "ctrl-alt-shift-down"),
        ("meta PAGE_UP", "win-pageup"),
        ("Alt Shift O", "alt-shift-o"),
        ("ctrl TAB", "ctrl-tab"),
        ("shift BACK_SPACE", "shift-backspace"),
        ("F24", "f24"),
    ] {
        assert_eq!(keystroke(java).as_deref(), Some(expected), "{java}");
        assert!(canonical(expected).is_some(), "{expected} does not parse");
    }
    for java in ["PAUSE", "control", "released A", "typed x", "control A B"] {
        assert_eq!(keystroke(java), None, "{java}");
    }
    assert_eq!(canonical("ctrl-{"), canonical("ctrl-shift-["));
    assert_eq!(canonical("ctrl-~"), canonical("ctrl-shift-`"));
}

#[test]
fn test_new_shortcuts_and_chords_are_bound() {
    let chord = Shortcut::Keys {
        first: "control K".to_string(),
        second: Some("control G".to_string()),
    };
    let plan = plan_of(&[("GotoLine", &[keys("control G"), chord])]);

    let bindings = bound(&plan, "ctrl-k ctrl-g");
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].context, "Editor && mode == full");
    assert_eq!(bindings[0].action, json!("go_to_line::Toggle"));
    // The restated default is Feather's already.
    assert!(bound(&plan, "ctrl-g").is_empty());
    assert!(plan.unbindings.is_empty());
    assert_eq!(plan.taken_over, 1);
}

#[test]
fn test_removed_shortcuts_are_unbound() {
    let plan = plan_of(&[("ActivateBookmarksToolWindow", &[])]);

    assert!(plan.bindings.is_empty());
    assert_eq!(plan.removed, 1);
    assert_eq!(plan.unbindings.len(), 1);
    assert_eq!(plan.unbindings[0].keys, "alt-2");
    assert_eq!(
        plan.unbindings[0].action,
        json!("feather_bookmarks::ToggleFocus")
    );
}

#[test]
fn test_removal_takes_the_action_that_would_show_up_instead() {
    let plan = plan_of(&[("RecentFiles", &[keys("control alt R")])]);

    let unbound = plan
        .unbindings
        .iter()
        .map(|unbinding| unbinding.action.clone())
        .collect::<Vec<_>>();
    assert!(unbound.contains(&json!("feather_search::ToggleRecentFiles")));
    assert!(unbound.contains(&json!("file_finder::Toggle")));
    assert!(!bound(&plan, "ctrl-alt-r").is_empty());
}

#[test]
fn test_moving_keys_between_actions_keeps_the_new_owner() {
    let plan = plan_of(&[("EditorDeleteLine", &[]), ("$Redo", &[keys("control Y")])]);

    assert_eq!(
        bound(&plan, "ctrl-y")
            .iter()
            .map(|binding| binding.action.clone())
            .collect::<Vec<_>>(),
        [json!("editor::Redo")]
    );
    assert!(
        plan.unbindings.iter().all(
            |unbinding| unbinding.action != json!("editor::Redo") || unbinding.keys != "ctrl-y"
        )
    );
    assert!(
        plan.unbindings
            .iter()
            .any(|unbinding| unbinding.action == json!("editor::DeleteLine"))
    );
}

#[test]
fn test_duplicate_shortcuts_go_to_one_action_and_are_listed() {
    let shortcut = [keys("control alt shift K")];
    let plan = plan_of(&[("GotoClass", &shortcut), ("GotoFile", &shortcut)]);

    assert!(
        bound(&plan, "ctrl-alt-shift-k")
            .iter()
            .all(|binding| binding.action == json!("project_symbols::Toggle"))
    );
    assert_eq!(plan.taken_over, 1);
    assert_eq!(plan.left_out.len(), 1);
    assert!(plan.left_out[0].contains("GotoClass"));
    assert!(plan.left_out[0].contains("GotoFile"));
}

#[test]
fn test_unknown_actions_and_mouse_shortcuts_are_listed() {
    let plan = plan_of(&[
        ("SomeUnknownAction", &[keys("control alt U")]),
        ("RunAnything", &[]),
        (
            "GotoDeclaration",
            &[keys("control B"), Shortcut::Mouse("button2".to_string())],
        ),
    ]);

    assert_eq!(
        plan.without_counterpart,
        [
            "RunAnything (shortcut removed)",
            "SomeUnknownAction: ctrl-alt-u"
        ]
    );
    assert_eq!(plan.left_out.len(), 1);
    assert!(plan.left_out[0].contains("mouse button2"));
    assert!(plan.bindings.is_empty());
    assert!(plan.unbindings.is_empty());
}

#[test]
fn test_import_into_a_keymap_with_the_same_keys() {
    let user = r#"// Mine
[
  {
    "context": "Workspace",
    "bindings": {
      "ctrl-alt-shift-k": "workspace::NewFile" // a "]" in a comment
    }
  }
]
"#;
    let plan = plan_of(&[("GotoFile", &[keys("control alt shift K")])]);

    let result = merged(user, &plan).expect("something to add");

    assert!(result.starts_with("// Mine\n["));
    assert!(result.contains(r#""ctrl-alt-shift-k": "workspace::NewFile" // a "]" in a comment"#));
    let sections = KeymapFile::parse(&result).expect("a valid keymap");
    assert!(sections.sections().count() > 1);
    let own = result.find("workspace::NewFile").expect("the user's entry");
    let imported = result.find("file_finder::Toggle").expect("the import");
    assert!(own < imported, "the later entry wins");
    let same = user_keymap::same_keys(user, &plan).expect("a valid keymap");
    assert_eq!(same.len(), 1);
    assert!(same[0].contains("workspace::NewFile"));
}

#[test]
fn test_repeated_import_changes_nothing() {
    let plan = plan_of(&[("GotoFile", &[keys("control alt shift K")])]);
    let once = merged("[]", &plan).expect("something to add");

    assert_eq!(merged(&once, &plan), None);
    // Also after the keys were changed by hand: the same keymap is not imported again.
    let edited = once.replace("ctrl-alt-shift-k", "ctrl-alt-shift-j");
    assert_eq!(merged(&edited, &plan), None);
}

#[test]
fn test_another_keymap_replaces_only_the_block() {
    let first = plan_of(&[("GotoFile", &[keys("control alt shift K")])]);
    let second = plan_of(&[("GotoFile", &[keys("control alt shift J")])]);
    let user = "[\n  { \"context\": \"Editor\", \"bindings\": { \"f1\": \"editor::Hover\" } }\n]\n";
    let once = merged(user, &first).expect("something to add");
    let end = once.rfind(']').expect("an array");
    let later = format!(
        "{}  {{ \"bindings\": {{ \"f4\": \"zed::Quit\" }} }}\n{}",
        &once[..end],
        &once[end..]
    );

    let result = merged(&later, &second).expect("a different keymap");

    assert!(!result.contains("ctrl-alt-shift-k"));
    assert!(result.contains("ctrl-alt-shift-j"));
    assert!(result.contains("editor::Hover"));
    assert!(result.contains("zed::Quit"));
    assert_eq!(result.matches("import begins").count(), 1);
}

#[test]
fn test_line_endings_are_kept() {
    let plan = plan_of(&[("GotoFile", &[keys("control alt shift K")])]);

    let result = merged("[\r\n]\r\n", &plan).expect("something to add");

    assert_eq!(result.matches('\n').count(), result.matches("\r\n").count());
}

#[test]
fn test_a_broken_keymap_file_is_left_alone() {
    let plan = plan_of(&[("GotoFile", &[keys("control alt shift K")])]);
    let block = block_of(&plan);

    assert!(user_keymap::merge("[ { ", block.as_ref()).is_err());
    let half = "[\n  // Feather: JetBrains import begins [0].\n]\n";
    assert!(user_keymap::merge(half, block.as_ref()).is_err());
}

const SCHEME: &str = r#"<scheme name="_@user_Night" version="142" parent_scheme="Darcula">
  <colors>
    <option name="CARET_COLOR" value="ff" />
    <option name="GUTTER_BACKGROUND" value="101010" windows="202020" />
    <option name="ADDED_LINES_COLOR" value="" />
  </colors>
  <attributes>
    <option name="TEXT">
      <value>
        <option name="FOREGROUND" value="c0c0c0" />
        <option name="BACKGROUND" value="1e1e1e" />
      </value>
    </option>
    <option name="DEFAULT_KEYWORD">
      <value>
        <option name="FOREGROUND" value="cc7832" />
        <option name="FONT_TYPE" value="3" />
      </value>
    </option>
    <option name="DEFAULT_NUMBER" baseAttributes="DEFAULT_KEYWORD" />
    <option name="CONSOLE_RED_OUTPUT">
      <value>
        <option name="FOREGROUND" value="ff6b68" />
      </value>
    </option>
    <option name="ERRORS_ATTRIBUTES">
      <value>
        <option name="EFFECT_COLOR" value="bc3f3c" />
      </value>
    </option>
  </attributes>
</scheme>"#;

async fn theme_of(cx: &mut TestAppContext, scheme: &str) -> anyhow::Result<ThemeImport> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/ide"),
        json!({ "colors": { "scheme.icls": scheme } }),
    )
    .await;
    let ide = PathBuf::from(path!("/ide"));
    let active = if scheme.contains("Day") {
        "Day"
    } else {
        "Night"
    };
    let scheme = color_scheme::load_scheme(fs.as_ref(), &ide, active)
        .await?
        .expect("the scheme is there");
    color_scheme::theme_from_scheme(&scheme)
}

fn style(theme: &ThemeImport) -> Value {
    theme_settings::deserialize_user_theme(theme.json.as_bytes()).expect("a theme Feather reads");
    let family: Value = serde_json::from_str(&theme.json).expect("JSON");
    family["themes"][0]["style"].clone()
}

#[gpui::test]
async fn test_dark_scheme_over_material(cx: &mut TestAppContext) {
    let theme = theme_of(cx, SCHEME).await.expect("a theme");
    let style = style(&theme);

    assert_eq!(theme.name, "Night (JetBrains)");
    assert_eq!(theme.file_name, "jetbrains-night.json");
    assert_eq!(theme.appearance, Appearance::Dark);
    assert_eq!(theme.base_name, "Material Oceanic");
    assert_eq!(style["editor.background"], "#1e1e1eff");
    assert_eq!(style["editor.gutter.background"], "#202020ff");
    // Leading zeros are dropped by the IDE.
    assert_eq!(style["players"][0]["cursor"], "#0000ffff");
    assert_eq!(style["terminal.ansi.red"], "#ff6b68ff");
    assert_eq!(style["error"], "#bc3f3cff");
    assert_eq!(style["syntax"]["keyword"]["color"], "#cc7832ff");
    assert_eq!(style["syntax"]["keyword"]["font_style"], "italic");
    assert_eq!(style["syntax"]["keyword"]["font_weight"], 700);
    assert_eq!(style["syntax"]["number"]["color"], "#cc7832ff");
    // Missing from the scheme, so Material's.
    assert_eq!(style["version_control.added"], "#c3e88dff");
    assert_eq!(style["terminal.ansi.green"], "#c3e88dff");
    assert_eq!(style["syntax"]["comment"]["color"], "#546e7aff");
}

#[gpui::test]
async fn test_light_scheme(cx: &mut TestAppContext) {
    let scheme = r#"<scheme name="Day" version="142" parent_scheme="Default">
  <attributes>
    <option name="DEFAULT_STRING">
      <value><option name="FOREGROUND" value="8000" /></value>
    </option>
  </attributes>
</scheme>"#;

    let theme = theme_of(cx, scheme).await.expect("a theme");

    assert_eq!(theme.appearance, Appearance::Light);
    assert_eq!(theme.own_entries, 1);
    let style = style(&theme);
    assert_eq!(style["syntax"]["string"]["color"], "#008000ff");
    assert!(style["editor.background"].is_string());
}

#[gpui::test]
async fn test_broken_schemes(cx: &mut TestAppContext) {
    for broken in ["<scheme name=\"Night\"", "<keymap name=\"Night\"/>"] {
        assert!(theme_of(cx, broken).await.is_err(), "{broken}");
    }
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
}

fn places() -> Places {
    Places {
        jetbrains: Some(PathBuf::from(path!("/jetbrains"))),
        keymap_file: PathBuf::from(path!("/config/keymap.json")),
        keymap_backup: PathBuf::from(path!("/config/keymap_before_jetbrains_import.json")),
        themes_dir: PathBuf::from(path!("/config/themes")),
    }
}

const CHILD_KEYMAP: &str = r#"<keymap version="1" name="Child" parent="Base">
  <action id="ActivateBookmarksToolWindow" />
  <action id="GotoFile">
    <keyboard-shortcut first-keystroke="control alt shift K" />
  </action>
</keymap>"#;

const BASE_KEYMAP: &str = r#"<keymap version="1" name="Base" parent="$default">
  <action id="GotoFile">
    <keyboard-shortcut first-keystroke="control alt shift J" />
  </action>
  <action id="GotoLine">
    <keyboard-shortcut first-keystroke="control alt shift L" />
  </action>
</keymap>"#;

fn choice(component: &str, element: &str, name: &str) -> String {
    format!(
        r#"<application><component name="{component}"><{element} name="{name}" /></component></application>"#
    )
}

async fn fake_computer(cx: &mut TestAppContext, child_keymap: &str) -> Arc<FakeFs> {
    let fs = FakeFs::new(cx.executor());
    let keymap = choice("KeymapManager", "active_keymap", "Child");
    let scheme = choice("EditorColorsManagerImpl", "global_color_scheme", "Night");
    fs.insert_tree(
        path!("/jetbrains"),
        json!({
            "RustRover2026.3": {
                "options": {
                    "windows": { "keymap.xml": keymap },
                    "colors.scheme.xml": scheme,
                },
                "keymaps": { "child.xml": child_keymap, "base.xml": BASE_KEYMAP },
                "colors": { "_@user_Night.icls": SCHEME },
            },
            "IntelliJIdea2024.3": { "options": {} },
            "Toolbox": { "options": {} },
            "consentOptions": {},
        }),
    )
    .await;
    fs.insert_tree(path!("/config"), json!({})).await;
    fs.create_dir(paths::config_dir())
        .await
        .expect("a folder for the settings");
    fs
}

async fn preview_of_newest(fs: &FakeFs) -> Preview {
    let ides = discovery::find_ides(fs, &PathBuf::from(path!("/jetbrains")))
        .await
        .expect("the folder can be read");
    load_preview(fs, &places(), &ides[0]).await
}

async fn run_import(
    cx: &mut TestAppContext,
    fs: Arc<FakeFs>,
    preview: &Preview,
) -> anyhow::Result<()> {
    let choices = Choices {
        keymap: true,
        look: true,
    };
    let mut async_cx = cx.to_async();
    let result = import(fs, &places(), preview, choices, &mut async_cx).await;
    cx.run_until_parked();
    result
}

#[gpui::test]
async fn test_finds_ides_newest_first(cx: &mut TestAppContext) {
    let fs = fake_computer(cx, CHILD_KEYMAP).await;

    let ides = discovery::find_ides(fs.as_ref(), &PathBuf::from(path!("/jetbrains")))
        .await
        .expect("the folder can be read");

    assert_eq!(
        ides.iter().map(|ide| ide.name.as_str()).collect::<Vec<_>>(),
        ["RustRover 2026.3", "IntelliJ IDEA 2024.3"]
    );
    assert_eq!(ides[0].keymap, Ok(Some("Child".to_string())));
    assert_eq!(ides[0].color_scheme, Ok(Some("Night".to_string())));
    assert_eq!(ides[1].keymap, Ok(None));
}

#[gpui::test]
async fn test_no_jetbrains_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());

    let ides = discovery::find_ides(fs.as_ref(), &PathBuf::from(path!("/nowhere")))
        .await
        .expect("a missing folder is not an error");

    assert!(ides.is_empty());
}

#[gpui::test]
async fn test_parent_keymaps(cx: &mut TestAppContext) {
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    let ide = PathBuf::from(path!("/jetbrains/RustRover2026.3"));

    let source = keymap::load_keymap(fs.as_ref(), &ide, Some("Child"))
        .await
        .expect("a keymap");

    assert_eq!(source.overrides["GotoFile"], [keys("control alt shift K")]);
    assert_eq!(source.overrides["GotoLine"], [keys("control alt shift L")]);
    assert!(source.overrides["ActivateBookmarksToolWindow"].is_empty());
    assert_eq!(source.missing_parent, None);
    assert!(
        keymap::load_keymap(fs.as_ref(), &ide, Some("Eclipse"))
            .await
            .is_err()
    );
    assert!(
        keymap::load_keymap(fs.as_ref(), &ide, None)
            .await
            .expect("the default")
            .overrides
            .is_empty()
    );
}

#[gpui::test]
async fn test_import_and_import_again(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    let user = "[\n  { \"bindings\": { \"f4\": \"zed::Quit\" } }\n]\n";
    fs.insert_file(path!("/config/keymap.json"), user.into())
        .await;
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.base_keymap = Some(BaseKeymapContent::VSCode);
        });
    });
    let preview = preview_of_newest(&fs).await;

    run_import(cx, fs.clone(), &preview).await.expect("import");

    let keymap = fs
        .load(&places().keymap_file)
        .await
        .expect("the keymap file");
    assert!(keymap.contains("zed::Quit"));
    assert!(keymap.contains("ctrl-alt-shift-k"));
    assert!(keymap.contains("feather_bookmarks::ToggleFocus"));
    let backup = fs.load(&places().keymap_backup).await.expect("a backup");
    assert_eq!(backup, user);
    let theme_file = places().themes_dir.join("jetbrains-night.json");
    let theme = fs.load(&theme_file).await.expect("the theme");
    let settings = fs
        .load(paths::settings_file())
        .await
        .expect("the settings file");
    assert!(settings.contains("Night (JetBrains)"));
    assert!(settings.contains(r#""base_keymap": "JetBrains""#));

    let preview = preview_of_newest(&fs).await;
    run_import(cx, fs.clone(), &preview)
        .await
        .expect("import again");

    assert_eq!(
        fs.load(&places().keymap_file).await.expect("keymap"),
        keymap
    );
    assert_eq!(
        fs.load(&places().keymap_backup).await.expect("backup"),
        user
    );
    assert_eq!(fs.load(&theme_file).await.expect("theme"), theme);
    assert_eq!(
        fs.load(paths::settings_file()).await.expect("settings"),
        settings
    );
}

#[gpui::test]
async fn test_a_broken_user_keymap_changes_nothing(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    fs.insert_file(path!("/config/keymap.json"), "[ {".into())
        .await;
    let preview = preview_of_newest(&fs).await;

    assert!(preview.keymap.is_err());
    assert!(run_import(cx, fs.clone(), &preview).await.is_err());

    assert_eq!(fs.load(&places().keymap_file).await.expect("keymap"), "[ {");
    assert!(!fs.is_dir(&places().themes_dir).await);
    assert!(!fs.is_file(paths::settings_file()).await);
}

#[gpui::test]
async fn test_a_broken_jetbrains_keymap_leaves_the_colors(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, "<keymap name=\"Child\"").await;

    let preview = preview_of_newest(&fs).await;

    let error = preview.keymap.expect_err("broken XML");
    assert!(error.contains("child.xml"), "{error}");
    assert!(preview.colors.is_ok());
}

#[gpui::test]
async fn test_dialog_by_keyboard(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    let (modal, cx) = cx.add_window_view({
        let fs = fs.clone();
        move |_, cx| ImportModal::new(fs, places(), WeakEntity::new_invalid(), cx)
    });
    modal.update_in(cx, |modal, window, cx| {
        let focus_handle = modal.focus_handle(cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();

    // The rows are two IDEs and the two boxes, then come Cancel and Import. Three steps back is the
    // box of the colours, which this unchecks.
    for _ in 0..3 {
        cx.dispatch_action(menu::SelectPrevious);
    }
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.dispatch_action(menu::SecondaryConfirm);
    cx.run_until_parked();

    let keymap = fs
        .load(&places().keymap_file)
        .await
        .expect("the keymap file");
    assert!(keymap.contains("ctrl-alt-shift-k"));
    assert!(!fs.is_dir(&places().themes_dir).await);
}

#[gpui::test]
async fn test_dialog_buttons_by_keyboard(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    let (modal, cx) = cx.add_window_view(move |_, cx| {
        ImportModal::new(fs, places(), WeakEntity::new_invalid(), cx)
    });
    modal.update_in(cx, |modal, window, cx| {
        let focus_handle = modal.focus_handle(cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();

    // Tab is bound to this: two IDEs and two boxes come before the buttons.
    for _ in 0..4 {
        cx.dispatch_action(menu::SelectNext);
    }
    modal.update_in(cx, |modal, window, _| {
        assert!(modal.cancel_focus_handle.is_focused(window));
    });
    cx.dispatch_action(menu::SelectNext);
    modal.update_in(cx, |modal, window, _| {
        assert!(modal.import_focus_handle.is_focused(window));
    });
    cx.dispatch_action(menu::SelectNext);
    modal.update_in(cx, |modal, window, cx| {
        assert!(modal.focus_handle(cx).is_focused(window));
    });
}

const COMPACT_LOOK: &str = r#"<application>
  <component name="UISettings">
    <option name="OPEN_IN_PREVIEW_TAB_IF_POSSIBLE" value="true" />
    <option name="UI_DENSITY" value="COMPACT" />
  </component>
</application>"#;

#[gpui::test]
async fn test_the_density_is_taken_over(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    fs.insert_file(
        path!("/jetbrains/RustRover2026.3/options/ui.lnf.xml"),
        COMPACT_LOOK.into(),
    )
    .await;

    let preview = preview_of_newest(&fs).await;
    assert_eq!(preview.density, Ok(UiDensity::Compact));
    run_import(cx, fs.clone(), &preview).await.expect("import");

    let settings = fs
        .load(paths::settings_file())
        .await
        .expect("the settings file");
    assert!(
        settings.contains(r#""unstable.ui_density": "compact""#),
        "{settings}"
    );
}

#[gpui::test]
async fn test_an_ide_with_built_in_colors_still_gives_its_density(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/jetbrains"),
        json!({ "Rider2026.3": { "options": { "ui.lnf.xml": COMPACT_LOOK } } }),
    )
    .await;
    fs.insert_tree(path!("/config"), json!({})).await;
    fs.create_dir(paths::config_dir())
        .await
        .expect("a folder for the settings");

    let preview = preview_of_newest(&fs).await;
    assert!(preview.colors.is_err());
    assert!(preview.has_look());
    run_import(cx, fs.clone(), &preview).await.expect("import");

    let settings = fs
        .load(paths::settings_file())
        .await
        .expect("the settings file");
    assert!(settings.contains(r#""unstable.ui_density": "compact""#));
    assert!(!fs.is_dir(&places().themes_dir).await);
}

#[gpui::test]
async fn test_the_default_density_replaces_the_compact_one(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = fake_computer(cx, CHILD_KEYMAP).await;
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.theme.ui_density = Some(UiDensity::Compact);
        });
    });
    cx.update(|cx| {
        assert_eq!(
            theme_settings::ThemeSettings::get_global(cx).ui_density,
            theme::UiDensity::Compact
        );
    });

    let preview = preview_of_newest(&fs).await;
    assert_eq!(preview.density, Ok(UiDensity::Default));
    run_import(cx, fs.clone(), &preview).await.expect("import");

    let settings = fs
        .load(paths::settings_file())
        .await
        .expect("the settings file");
    assert!(settings.contains(r#""unstable.ui_density": "default""#));
}
