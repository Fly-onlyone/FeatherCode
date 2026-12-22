use super::*;
use pretty_assertions::assert_eq;

const WORKSPACE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="AutoImportSettings">
    <option name="autoReloadType" value="NONE" />
  </component>
  <component name="ChangeListManager">
    <!-- kept -->
    <list default="true" id="11111111-1111-1111-1111-111111111111" name="Changes" comment="a draft&#10;of two lines">
      <change beforePath="$PROJECT_DIR$/both.txt" beforeDir="false" afterPath="$PROJECT_DIR$/both.txt" afterDir="false" />
      <change beforePath="$PROJECT_DIR$/old.txt" beforeDir="false" afterPath="$PROJECT_DIR$/new.txt" afterDir="false" />
      <change afterPath="$PROJECT_DIR$/folder" afterDir="true" />
      <unknown value="1" />
    </list>
    <list id="22222222-2222-2222-2222-222222222222" name="Later" comment="" future="yes">
      <option name="PRESET" value="true" />
      <change afterPath="$PROJECT_DIR$/added.txt" afterDir="false" />
      <change beforePath="$PROJECT_DIR$/both.txt" beforeDir="false" afterPath="$PROJECT_DIR$/both.txt" afterDir="false" />
      <change beforePath="D:/elsewhere/gone.txt" beforeDir="false" />
    </list>
    <option name="SHOW_DIALOG" value="false" />
    <option name="LAST_RESOLUTION" value="IGNORE" />
  </component>
  <component name="LineStatusTrackerManager">
    <file path="$PROJECT_DIR$/both.txt">
      <ranges>
        <range start1="0" end1="1" start2="0" end2="1" changelist="11111111-1111-1111-1111-111111111111" />
        <range start1="8" end1="8" start2="8" end2="10" changelist="22222222-2222-2222-2222-222222222222" />
      </ranges>
    </file>
  </component>
</project>"#;

const FIRST: &str = "11111111-1111-1111-1111-111111111111";
const SECOND: &str = "22222222-2222-2222-2222-222222222222";

fn macros() -> PathMacros {
    PathMacros {
        project_directory: Some("D:/project".into()),
        ..PathMacros::default()
    }
}

fn changed(change: impl Fn(&mut ChangeLists) -> Result<()>) -> String {
    let mut document = IdeaDocument::parse(WORKSPACE).unwrap();
    let mut lists = ChangeLists::read(&document, &macros()).unwrap();
    change(&mut lists).unwrap();
    lists.write(&mut document, &macros()).unwrap();
    assert_eq!(ChangeLists::read(&document, &macros()).unwrap(), lists);
    document.into_text()
}

#[test]
fn lists_are_read() {
    let document = IdeaDocument::parse(WORKSPACE).unwrap();
    let lists = ChangeLists::read(&document, &macros()).unwrap();
    assert!(ChangeLists::are_in(&document).unwrap());
    let names: Vec<_> = lists
        .lists()
        .iter()
        .map(|list| (list.name.as_str(), list.is_active, list.files.len()))
        .collect();
    assert_eq!(names, [("Changes", true, 3), ("Later", false, 3)]);
    assert_eq!(lists.active().comment, "a draft\nof two lines");
    assert_eq!(
        lists.active().files.get("D:/project/new.txt"),
        Some(&ChangeKind::Added)
    );
    assert_eq!(lists.list_of("D:/elsewhere/gone.txt").name, "Later");
    assert_eq!(lists.list_of("D:/project/not listed.txt").name, "Changes");
    assert!(lists.is_split("D:/project/both.txt"));
    assert_eq!(lists.lines("D:/project/both.txt").unwrap()[1].new, 8..10);
}

#[test]
fn nothing_changes_without_a_change() {
    assert_eq!(changed(|_| Ok(())), WORKSPACE);
}

#[test]
fn each_change_touches_only_its_own_elements() {
    assert_eq!(
        changed(|lists| lists.rename(SECOND, "Much later")),
        WORKSPACE.replace("name=\"Later\"", "name=\"Much later\"")
    );

    assert_eq!(
        changed(|lists| lists.set_active(SECOND)),
        WORKSPACE
            .replace("<list default=\"true\" id", "<list id")
            .replace("future=\"yes\"", "future=\"yes\" default=\"true\"")
    );

    // The renamed file is one change of the IDE. Moving one of its halves takes it apart.
    let moved = changed(|lists| lists.move_file("D:/project/new.txt", ChangeKind::Added, SECOND));
    assert!(!moved.contains("afterPath=\"$PROJECT_DIR$/new.txt\" afterDir=\"false\" />\n      <change afterPath=\"$PROJECT_DIR$/folder\""));
    assert!(moved.contains("<change beforePath=\"$PROJECT_DIR$/old.txt\" beforeDir=\"false\" />"));
    assert!(moved.contains("<change afterPath=\"$PROJECT_DIR$/new.txt\" afterDir=\"false\" />"));
    for kept in [
        "<!-- kept -->",
        "<unknown value=\"1\" />",
        "$PROJECT_DIR$/folder",
        "comment=\"a draft&#10;of two lines\"",
        "<option name=\"PRESET\" value=\"true\" />",
        "<option name=\"LAST_RESOLUTION\" value=\"IGNORE\" />",
        "<option name=\"autoReloadType\" value=\"NONE\" />",
    ] {
        assert!(moved.contains(kept), "{kept}");
    }
}

#[test]
fn a_new_list_stands_before_the_options() {
    let text = changed(|lists| {
        lists.create_with_id("33333333", "New \"list\"")?;
        lists.move_file("D:/project/added.txt", ChangeKind::Added, "33333333")
    });
    let list = text.find("&quot;list&quot;").unwrap();
    assert!(list > text.find("future=\"yes\"").unwrap());
    assert!(list < text.find("SHOW_DIALOG").unwrap());
    assert_eq!(text.matches("added.txt").count(), 1);
    assert_eq!(text.matches("</list>").count(), 3);
}

#[test]
fn a_deleted_list_gives_its_files_to_the_active_one() {
    let text = changed(|lists| lists.delete(SECOND));
    assert!(!text.contains(SECOND));
    assert!(text.contains("D:/elsewhere/gone.txt"));
    assert!(!text.contains("<range "));

    let mut lists = ChangeLists::read(&IdeaDocument::parse(WORKSPACE).unwrap(), &macros()).unwrap();
    lists.delete(FIRST).unwrap();
    assert_eq!(lists.active().name, "Later");
    assert_eq!(lists.active().files.len(), 5);
    lists.delete(SECOND).unwrap_err();
}

#[test]
fn names_are_checked() {
    let mut lists = ChangeLists::default();
    let id = lists.create(" Mine ", "").unwrap();
    assert_eq!(lists.list(&id).unwrap().name, "Mine");
    lists.create("Mine", "").unwrap_err();
    lists.create("  ", "").unwrap_err();
    lists.rename(&id, DEFAULT_LIST_NAME).unwrap_err();
    lists.rename(&id, "Mine").unwrap();
    lists.rename("missing", "Other").unwrap_err();
}

#[test]
fn new_changes_go_to_the_active_list() {
    let mut lists = ChangeLists::default();
    let first = lists.active().id.clone();
    let second = lists.create("Second", "").unwrap();
    let before = ("D:/p/before.txt".to_string(), ChangeKind::Modified);
    let after = ("D:/p/after.txt".to_string(), ChangeKind::Added);
    lists.settle(std::slice::from_ref(&before));
    lists.set_active(&second).unwrap();
    lists.settle(&[before.clone(), after.clone()]);
    assert_eq!(lists.list_of(&before.0).id, first);
    assert_eq!(lists.list_of(&after.0).id, second);

    lists.forget(|path| path == before.0);
    assert!(lists.list(&first).unwrap().files.is_empty());
    assert!(lists.list(&second).unwrap().files.contains_key(&after.0));
}

#[test]
fn lines_of_one_file_can_be_in_two_lists() {
    let path = "D:/project/added.txt";
    let lines = |list: &str, start: usize| ListedLines {
        old: start..start + 1,
        new: start..start + 2,
        list: list.to_string(),
    };
    let text = changed(|lists| {
        lists.set_lines(
            path,
            ChangeKind::Modified,
            vec![lines(FIRST, 1), lines(SECOND, 5)],
        )
    });
    assert!(text.contains(
        "<range start1=\"5\" end1=\"6\" start2=\"5\" end2=\"7\" changelist=\"22222222-2222-2222-2222-222222222222\" />"
    ));
    // Before and after in both lists, although the second one had it as a new file, and once with
    // its lines.
    assert_eq!(text.matches("added.txt").count(), 5);
    // The other file with lines in two lists stays as it was.
    assert!(text.contains("start1=\"8\" end1=\"8\" start2=\"8\" end2=\"10\""));

    let text = changed(|lists| {
        lists.set_lines(
            path,
            ChangeKind::Modified,
            vec![lines(FIRST, 1), lines(FIRST, 5)],
        )
    });
    assert_eq!(text.matches("added.txt").count(), 2);
}

#[test]
fn lines_are_found_again() {
    let listed = [
        ListedLines {
            old: 4..5,
            new: 4..8,
            list: "a".into(),
        },
        ListedLines {
            old: 20..20,
            new: 23..24,
            list: "b".into(),
        },
    ];
    let lists = |ranges: &[(Range<usize>, Range<usize>)]| lists_of_ranges(ranges, &listed, "new");
    assert_eq!(lists(&[(4..5, 4..8), (20..20, 23..24)]), ["a", "b"]);
    assert_eq!(
        lists(&[(0..0, 0..2), (4..5, 6..10), (20..20, 25..26)]),
        ["new", "a", "b"],
        "two lines were added above"
    );
    assert_eq!(
        lists(&[(23..23, 23..24)]),
        ["b"],
        "the lines above were committed"
    );
    assert_eq!(lists(&[(4..6, 4..9)]), ["a"], "the lines were edited");
}

#[test]
fn a_file_without_lists_gets_them() {
    let mut document = IdeaDocument::new_project().unwrap();
    assert!(!ChangeLists::are_in(&document).unwrap());
    let mut lists = ChangeLists::read(&document, &macros()).unwrap();
    lists.create("Mine", "").unwrap();
    lists.write(&mut document, &macros()).unwrap();
    assert!(ChangeLists::are_in(&document).unwrap());
    assert_eq!(ChangeLists::read(&document, &macros()).unwrap(), lists);
    assert!(!document.text().contains(LINES_COMPONENT));
}
