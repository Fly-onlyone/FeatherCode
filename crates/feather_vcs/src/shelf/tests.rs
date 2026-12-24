use super::*;
use fs::RealFs;
use gpui::TestAppContext;
use pretty_assertions::assert_eq;
use std::sync::Arc;

struct TestShelf {
    directory: tempfile::TempDir,
    fs: Arc<dyn Fs>,
    shelf: Shelf,
}

impl TestShelf {
    fn new(cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let shelf = Shelf::new(directory.path(), Vec::new(), macros(directory.path()), None);
        Self {
            fs: RealFs::new(None, cx.executor()),
            directory,
            shelf,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.directory.path().join(path)
    }

    #[track_caller]
    fn put(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn get(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(path)).ok()
    }

    fn file(&self, before: Version, after: Version) -> FileToShelve {
        let version = |(path, content): (&str, &[u8])| VersionToShelve {
            path: self.path(path),
            content: content.to_vec(),
            is_executable: false,
        };
        FileToShelve {
            before: before.map(version),
            after: after.map(version),
            is_converted: false,
            chosen_lines: None,
        }
    }

    async fn load(&self) -> Vec<ShelvedList> {
        self.shelf.load(self.fs.as_ref()).await.unwrap()
    }

    async fn unshelve(&self, files: &[ShelvedFile]) -> Result<Vec<PathBuf>> {
        self.shelf
            .unshelve(self.fs.as_ref(), files, |_| false)
            .await
    }
}

type Version<'a> = Option<(&'a str, &'a [u8])>;

fn at<'a>(path: &'a str, content: &'a [u8]) -> Version<'a> {
    Some((path, content))
}

fn macros(root: &Path) -> PathMacros {
    PathMacros {
        project_directory: Some(root.to_string_lossy().into_owned()),
        ..PathMacros::default()
    }
}

fn utf_16(text: &str) -> Vec<u8> {
    [0xFF, 0xFE]
        .into_iter()
        .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
        .collect()
}

#[gpui::test]
async fn every_kind_of_change_comes_back(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let old_utf_16 = utf_16("eins\r\nzwei\r\n");
    let new_utf_16 = utf_16("eins\r\nzwölf\r\n");
    let changes: Vec<(Version, Version, bool)> = vec![
        (
            at("text.txt", b"one\ntwo\n"),
            at("text.txt", b"one\n2\n"),
            true,
        ),
        (
            at("windows.txt", b"one\r\ntwo\r\n"),
            at("windows.txt", b"one\r\n2\r\nthree\r\n"),
            true,
        ),
        (
            at("no newline.txt", b"one\ntwo\n"),
            at("no newline.txt", b"one\ntwo"),
            true,
        ),
        (
            at("utf16.txt", &old_utf_16),
            at("utf16.txt", &new_utf_16),
            true,
        ),
        (
            at("old name.txt", b"1\n2\n3\n4\n"),
            at("folder/new name.txt", b"1\n2\n3\nfour\n"),
            true,
        ),
        (at("deleted.txt", b"gone\r\n"), None, true),
        (at("empty deleted.txt", b""), None, true),
        (None, at("folder/new.txt", b"\xEF\xBB\xBFnew\r\nfile"), true),
        (None, at("empty.txt", b""), true),
        // Neither a patch nor its reader in an IDE could give these bytes back.
        (
            at("mixed.txt", b"a\nb\n"),
            at("mixed.txt", b"a\r\nb\nc\r\n"),
            false,
        ),
        (
            at("image.png", b"\x89PNG\r\n\x1a\n\0\x01"),
            at("image.png", b"\x89PNG\r\n\x1a\n\0\x02"),
            false,
        ),
        (None, at("new.bin", b"\0\0\x01"), false),
        (at("old.bin", b"\0\0\x02"), None, false),
    ];
    let files: Vec<FileToShelve> = changes
        .iter()
        .map(|(before, after, _)| test.file(*before, *after))
        .collect();

    let (list, rest) = test
        .shelf
        .write(test.fs.as_ref(), "Work: in progress\n", &files)
        .await
        .unwrap();

    assert_eq!(list.description, "Work: in progress ");
    assert!(test.get(".idea/.gitignore").is_some());
    let text = test
        .get(".idea/shelf/Work__in_progress/shelved.patch")
        .unwrap();
    assert!(!text.contains(&b'\r'));
    let xml = String::from_utf8(test.get(".idea/shelf/Work__in_progress.xml").unwrap()).unwrap();
    assert!(xml.starts_with("<changelist name=\"Work__in_progress\" date=\""));
    assert!(xml.contains(
        "<option name=\"PATH\" value=\"$PROJECT_DIR$/.idea/shelf/Work__in_progress/shelved.patch\" />"
    ));
    assert!(xml.contains(
        "  <binary>
    <option name=\"BEFORE_PATH\" value=\"image.png\" />
    <option name=\"AFTER_PATH\" value=\"image.png\" />
    <option name=\"SHELVED_PATH\" value=\"$PROJECT_DIR$/.idea/shelf/Work__in_progress/image.png\" />
  </binary>"
    ));

    for ((before, after, is_text), rest) in changes.iter().zip(&rest) {
        assert_eq!(rest.as_deref(), before.map(|(_, content)| content));
        let path = after.or(*before).unwrap().0;
        let shelved = list.files.iter().find(|file| file.path() == path).unwrap();
        assert_eq!(matches!(shelved, ShelvedFile::Text(_)), *is_text, "{path}");
        if let Some((path, content)) = before {
            test.put(path, content);
        }
    }

    let lists = test.load().await;
    assert_eq!(lists.len(), 1);
    let mut written = test.unshelve(&lists[0].files).await.unwrap();
    written.sort();
    assert_eq!(written.len(), changes.len() + 1, "{written:?}");
    for (before, after, _) in &changes {
        if let Some((path, content)) = after {
            assert_eq!(test.get(path).as_deref(), Some(*content), "{path}");
        }
        if let Some((path, _)) = before
            && after.is_none_or(|(after, _)| after != *path)
        {
            assert_eq!(test.get(path), None, "{path}");
        }
    }

    // Everything is there already.
    assert!(test.unshelve(&lists[0].files).await.unwrap().is_empty());
}

#[gpui::test]
async fn a_shelf_of_a_jetbrains_ide_is_unshelved(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    test.put(
        ".idea/shelf/Uncommitted_changes_[Changes].xml",
        r#"<changelist name="Uncommitted_changes_[Changes]" date="1700000000000" recycled="false" toDelete="true">
  <option name="PATH" value="$PROJECT_DIR$/.idea/shelf/Uncommitted_changes_[Changes]/shelved.patch" />
  <option name="DESCRIPTION" value="Uncommitted changes &quot;x&quot; [Changes]" />
  <binary>
    <option name="BEFORE_PATH" value="logo.ico" />
    <option name="AFTER_PATH" value="logo.ico" />
    <option name="SHELVED_PATH" value="$PROJECT_DIR$/.idea/shelf/Uncommitted_changes_[Changes]/logo.ico" />
  </binary>
  <binary>
    <option name="BEFORE_PATH" value="old.ico" />
  </binary>
</changelist>"#,
    );
    test.put(
        ".idea/shelf/Uncommitted_changes_[Changes]/logo.ico",
        b"\0\0\x01\0new",
    );
    test.put(
        ".idea/shelf/Uncommitted_changes_[Changes]/shelved.patch",
        "Index: src/latin.txt
IDEA additional info:
Subsystem: com.intellij.openapi.diff.impl.patch.CharsetEP
<+>windows-1252
===================================================================
diff --git a/src/latin.txt b/src/latin.txt
--- a/src/latin.txt\t(revision 0123456789012345678901234567890123456789)
+++ b/src/latin.txt\t(date 1700000000000)
@@ -1,2 +1,2 @@
 première
-deuxième
\\ No newline at end of file
+troisième
\\ No newline at end of file
Index: wide.txt
IDEA additional info:
Subsystem: com.intellij.openapi.diff.impl.patch.CharsetEP
<+>UTF-16LE
===================================================================
diff --git a/wide.txt b/wide.txt
--- a/wide.txt\t(revision 0123456789012345678901234567890123456789)
+++ b/wide.txt\t(date 1700000000000)
@@ -1,1 +1,2 @@
 eins
+zwölf
Index: old name.txt
IDEA additional info:
Subsystem: com.intellij.openapi.diff.impl.patch.CharsetEP
<+>UTF-8
===================================================================
diff --git a/old name.txt b/moved/new name.txt
rename from old name.txt
rename to moved/new name.txt
--- a/old name.txt\t(revision 0123456789012345678901234567890123456789)
+++ b/moved/new name.txt\t(date 1700000000000)
@@ -1,2 +1,2 @@
 one
-two
+2
Index: added.txt
===================================================================
diff --git a/added.txt b/added.txt
new file mode 100644
--- /dev/null\t(date 1700000000000)
+++ b/added.txt\t(date 1700000000000)
@@ -0,0 +1,1 @@
+added
diff --git a/empty.txt b/empty.txt
new file mode 100644
",
    );
    test.put("src/latin.txt", b"premi\xe8re\r\ndeuxi\xe8me");
    test.put("wide.txt", utf_16("eins\r\n"));
    test.put("old name.txt", "one\ntwo\n");
    test.put("logo.ico", b"\0\0\x01\0old");
    test.put("old.ico", b"\0\0\x01\0gone");

    let lists = test.load().await;
    let [list] = lists.as_slice() else {
        panic!("{lists:?}");
    };
    assert_eq!(list.problem, None);
    assert_eq!(list.description, "Uncommitted changes \"x\" [Changes]");
    assert_eq!(list.date, 1_700_000_000_000);
    assert_eq!(list.files.len(), 7);

    test.unshelve(&list.files).await.unwrap();

    assert_eq!(
        test.get("src/latin.txt").unwrap(),
        b"premi\xe8re\r\ntroisi\xe8me"
    );
    assert_eq!(test.get("wide.txt").unwrap(), utf_16("eins\r\nzwölf\r\n"));
    assert_eq!(test.get("old name.txt"), None);
    assert_eq!(test.get("moved/new name.txt").unwrap(), b"one\n2\n");
    assert_eq!(test.get("added.txt").unwrap(), b"added\n");
    assert_eq!(test.get("empty.txt").unwrap(), b"");
    assert_eq!(test.get("logo.ico").unwrap(), b"\0\0\x01\0new");
    assert_eq!(test.get("old.ico"), None);

    // The IDE's own marks stay.
    test.shelf
        .rename(test.fs.as_ref(), list, "Better name")
        .await
        .unwrap();
    test.shelf
        .set_unshelved(test.fs.as_ref(), list)
        .await
        .unwrap();
    let xml = String::from_utf8(
        test.get(".idea/shelf/Uncommitted_changes_[Changes].xml")
            .unwrap(),
    )
    .unwrap();
    assert!(xml.contains("recycled=\"true\" toDelete=\"true\""));
    assert!(xml.contains("<option name=\"DESCRIPTION\" value=\"Better name\" />"));
    assert!(test.load().await[0].is_unshelved);
}

#[gpui::test]
async fn a_shelf_that_does_not_fit_changes_nothing(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let old: String = (1..=30).map(|number| format!("line {number}\n")).collect();
    let new = old
        .replace("line 3\n", "changed 3\n")
        .replace("line 20\n", "changed 20\n");
    let files = [
        test.file(at("a.txt", b"one\n"), at("a.txt", b"two\n")),
        test.file(at("b.txt", old.as_bytes()), at("b.txt", new.as_bytes())),
        test.file(None, at("c.bin", b"\x89PNG\r\n\x1a\n\x01")),
    ];
    let (list, _) = test
        .shelf
        .write(test.fs.as_ref(), "", &files)
        .await
        .unwrap();
    assert!(test.get(".idea/shelf/Changes.xml").is_some());
    let edited = old.replace("line 20\n", "edited since\n");
    test.put("a.txt", "one\n");
    test.put("b.txt", &edited);
    test.put("c.bin", b"\x89PNG\r\n\x1a\nother");

    let error = test.unshelve(&list.files).await.unwrap_err();
    let conflicts = error.downcast_ref::<Conflicts>().unwrap();
    assert_eq!(conflicts.0.len(), 2);
    assert_eq!(conflicts.0[0].path, "b.txt");
    assert_eq!(
        conflicts.0[0].hunks,
        [FailedHunk {
            line: 20,
            text: "line 20".into()
        }]
    );
    assert_eq!(conflicts.0[1].path, "c.bin");
    let message = error.to_string();
    assert!(message.contains("b.txt, line 20: line 20"), "{message}");
    assert_eq!(test.get("a.txt").unwrap(), b"one\n");
    assert_eq!(test.get("b.txt").unwrap(), edited.as_bytes());
    assert_eq!(test.get("c.bin").unwrap(), b"\x89PNG\r\n\x1a\nother");

    // The part that fits can be taken alone.
    test.unshelve(&list.files[..1]).await.unwrap();
    assert_eq!(test.get("a.txt").unwrap(), b"two\n");
}

#[gpui::test]
async fn a_binary_file_does_not_replace_other_work(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let files = [test.file(
        at("a.bin", b"\x89PNG\r\n\x1a\nold"),
        at("a.bin", b"\x89PNG\r\n\x1a\nnew"),
    )];
    let (list, _) = test
        .shelf
        .write(test.fs.as_ref(), "Binary", &files)
        .await
        .unwrap();
    test.put("a.bin", b"\x89PNG\r\n\x1a\nedited");
    let changed = test.path("a.bin");
    test.shelf
        .unshelve(test.fs.as_ref(), &list.files, |path| path == changed)
        .await
        .unwrap_err();
    assert_eq!(test.get("a.bin").unwrap(), b"\x89PNG\r\n\x1a\nedited");
    test.unshelve(&list.files).await.unwrap();
    assert_eq!(test.get("a.bin").unwrap(), b"\x89PNG\r\n\x1a\nnew");
}

#[gpui::test]
async fn chosen_lines_go_to_the_shelf_and_the_others_stay(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    // The last commit has other line breaks, as with `core.autocrlf`.
    let old = b"a\r\nb\r\nc\r\nd\r\n";
    let new = b"A\nb\nC\nd\ne\n";
    let mut file = test.file(at("a.txt", old), at("a.txt", new));
    file.is_converted = true;
    file.chosen_lines = Some(ChosenLines {
        ranges: vec![(0..1, 0..1), (2..3, 2..3), (4..4, 4..5)],
        chosen: BTreeMap::from([(0, HunkPart::Whole), (2, HunkPart::Whole)]),
    });
    let (list, rest) = test
        .shelf
        .write(test.fs.as_ref(), "Part", std::slice::from_ref(&file))
        .await
        .unwrap();
    assert_eq!(rest, [Some(b"a\r\nb\nC\nd\n".to_vec())]);
    test.put("a.txt", rest[0].as_ref().unwrap());
    test.unshelve(&list.files).await.unwrap();
    assert_eq!(test.get("a.txt").unwrap(), new);

    // The ranges are of another text.
    file.chosen_lines = Some(ChosenLines {
        ranges: vec![(1..1, 0..1)],
        chosen: BTreeMap::from([(0, HunkPart::Whole)]),
    });
    test.shelf
        .write(test.fs.as_ref(), "Part", &[file])
        .await
        .unwrap_err();
    assert_eq!(test.load().await.len(), 1);
}

#[gpui::test]
async fn what_a_shelf_cannot_hold_is_refused(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let mut file = test.file(at("run.sh", b"one\n"), at("run.sh", b"two\n"));
    if let Some(after) = &mut file.after {
        after.is_executable = true;
    }
    let error = test
        .shelf
        .write(test.fs.as_ref(), "Mode", &[file])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("mode"), "{error:#}");
    test.shelf
        .write(test.fs.as_ref(), "Nothing", &[])
        .await
        .unwrap_err();
    assert!(test.load().await.is_empty());

    let outside = ShelvedFile::Text(FilePatch::between(
        "../outside.txt",
        "../outside.txt",
        None,
        Some("text"),
    ));
    let error = test.unshelve(&[outside]).await.unwrap_err();
    assert!(error.to_string().contains("outside"), "{error:#}");
}

#[gpui::test]
async fn lists_are_deleted_and_restored(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let files = [test.file(None, at("a.txt", b"one\n"))];
    for _ in 0..2 {
        test.shelf
            .write(test.fs.as_ref(), "Same name", &files)
            .await
            .unwrap();
    }
    let lists = test.load().await;
    assert_eq!(lists.len(), 2);
    assert!(test.get(".idea/shelf/Same_name1/shelved.patch").is_some());

    test.shelf
        .set_deleted(test.fs.as_ref(), &lists[0], true)
        .await
        .unwrap();
    let deleted = test
        .load()
        .await
        .into_iter()
        .find(|list| list.is_deleted)
        .unwrap();
    assert_eq!(deleted.file, lists[0].file);
    test.shelf
        .set_deleted(test.fs.as_ref(), &deleted, false)
        .await
        .unwrap();
    assert!(test.load().await.iter().all(|list| !list.is_deleted));

    test.shelf
        .delete_for_good(test.fs.as_ref(), &deleted)
        .await
        .unwrap();
    let rest = test.load().await;
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].file, lists[1].file);

    test.put(".idea/shelf/broken.xml", "<changelist");
    let lists = test.load().await;
    assert_eq!(lists.len(), 2);
    assert!(lists[1].problem.is_some());
}

#[test]
fn the_shelf_can_be_in_another_folder() {
    let workspace = IdeaDocument::parse(
        r#"<project version="4">
  <component name="VcsManagerConfiguration">
    <option name="USE_CUSTOM_SHELF_PATH" value="true" />
    <option name="CUSTOM_SHELF_PATH" value="$PROJECT_DIR$/my shelf" />
  </component>
</project>"#,
    )
    .unwrap();
    let root = Path::new("/project");
    let shelf = Shelf::new(root, Vec::new(), macros(root), Some(&workspace));
    assert_eq!(shelf.folder, Path::new("/project/my shelf"));
    let shelf = Shelf::new(root, Vec::new(), macros(root), None);
    assert_eq!(shelf.folder, Path::new("/project/.idea/shelf"));
    assert_eq!(shelf.relative(Path::new("/project/a/b.txt")), "a/b.txt");
    assert_eq!(shelf.relative(Path::new("/other/b.txt")), "../other/b.txt");
}

#[gpui::test]
fn renamed_files_are_joined(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let files = vec![
        test.file(None, at("new.txt", b"1\n2\n3\nfour\n")),
        test.file(at("old.txt", b"1\n2\n3\n4\n"), None),
        test.file(at("gone.txt", b"other\n"), None),
        test.file(at("same.txt", b"1\n"), at("same.txt", b"2\n")),
    ];
    let joined = join_renamed(files);
    assert_eq!(joined.len(), 3);
    let renamed = joined
        .iter()
        .find(|file| file.before.as_ref().unwrap().path == test.path("old.txt"))
        .unwrap();
    assert_eq!(renamed.after.as_ref().unwrap().path, test.path("new.txt"));
}

#[gpui::test]
async fn single_lines_of_a_chunk_go_to_the_shelf(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let old = b"a\nb\nc";
    let new = b"a\nB\nC\n";
    let mut file = test.file(at("a.txt", old), at("a.txt", new));
    file.chosen_lines = Some(ChosenLines {
        ranges: vec![(1..3, 1..3)],
        chosen: BTreeMap::from([(
            0,
            HunkPart::Lines {
                old: [1].into(),
                new: [1].into(),
            },
        )]),
    });
    let (list, rest) = test
        .shelf
        .write(test.fs.as_ref(), "Part", std::slice::from_ref(&file))
        .await
        .unwrap();
    assert_eq!(rest, [Some(b"a\nB\nc".to_vec())]);
    test.put("a.txt", rest[0].as_ref().unwrap());
    test.unshelve(&list.files).await.unwrap();
    assert_eq!(test.get("a.txt").unwrap(), new);
}

#[gpui::test]
async fn a_patch_from_elsewhere_finds_its_files(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    test.put("src/a.txt", b"one\n");
    let patch = |path: &str, text: &str| FilePatch::between(path, path, Some("one\n"), Some(text));
    let locate = async |patches| test.shelf.locate(test.fs.as_ref(), patches).await;

    // As from a folder above the project, next to a new file.
    let located = locate(vec![
        patch("work/project/src/a.txt", "two\n"),
        FilePatch::between(
            "work/project/src/new.txt",
            "work/project/src/new.txt",
            None,
            Some("new\n"),
        ),
    ])
    .await
    .unwrap();
    assert_eq!(
        located
            .iter()
            .map(|patch| patch.after.as_str())
            .collect::<Vec<_>>(),
        ["src/a.txt", "src/new.txt"]
    );
    let files: Vec<ShelvedFile> = located.into_iter().map(ShelvedFile::Text).collect();
    test.unshelve(&files).await.unwrap();
    assert_eq!(test.get("src/a.txt").unwrap(), b"two\n");
    assert_eq!(test.get("src/new.txt").unwrap(), b"new\n");

    // The file is there, but not with these lines, so the other one is not written either.
    let located = locate(vec![patch("src/a.txt", "three\n"), {
        FilePatch::between("src/other.txt", "src/other.txt", None, Some("other\n"))
    }])
    .await
    .unwrap();
    let files: Vec<ShelvedFile> = located.into_iter().map(ShelvedFile::Text).collect();
    test.unshelve(&files).await.unwrap_err();
    assert_eq!(test.get("src/a.txt").unwrap(), b"two\n");
    assert!(test.get("src/other.txt").is_none());

    let error = locate(vec![patch("nowhere.txt", "two\n")])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("nowhere.txt"), "{error}");
    locate(vec![patch("../outside.txt", "two\n")])
        .await
        .unwrap_err();
    locate(Vec::new()).await.unwrap_err();
}

#[gpui::test]
async fn an_imported_patch_is_a_shelved_list(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let patches = [FilePatch::between(
        "a.txt",
        "a.txt",
        Some("one\n"),
        Some("two\n"),
    )];
    test.shelf
        .import(test.fs.as_ref(), "from-mail", &patches)
        .await
        .unwrap();
    test.shelf
        .import(test.fs.as_ref(), "empty", &[])
        .await
        .unwrap_err();
    let lists = test.load().await;
    let [list] = lists.as_slice() else {
        panic!("{lists:?}");
    };
    assert_eq!(list.description, "from-mail");
    test.put("a.txt", b"one\n");
    test.unshelve(&list.files).await.unwrap();
    assert_eq!(test.get("a.txt").unwrap(), b"two\n");
}

#[gpui::test]
async fn unshelved_files_leave_their_list(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let files = [
        test.file(at("a.txt", b"one\n"), at("a.txt", b"two\n")),
        test.file(at("b.txt", b"one\n"), at("b.txt", b"two\n")),
        test.file(None, at("c.bin", b"\x89PNG\r\n\x1a\nc")),
        test.file(None, at("d.bin", b"\x89PNG\r\n\x1a\nd")),
    ];
    let (list, _) = test
        .shelf
        .write(test.fs.as_ref(), "Work", &files)
        .await
        .unwrap();
    // What only a JetBrains IDE understands stays with the files that stay.
    let patch = String::from_utf8(test.get(".idea/shelf/Work/shelved.patch").unwrap()).unwrap();
    let unknown = "Subsystem: com.example.Unknown\n<+>kept\n";
    let marked = patch.replace(
        "IDEA additional info:\n",
        &format!("IDEA additional info:\n{unknown}"),
    );
    assert_ne!(marked, patch);
    test.put(".idea/shelf/Work/shelved.patch", &marked);

    let taken: Vec<ShelvedFile> = list
        .files
        .iter()
        .filter(|file| ["a.txt", "d.bin"].contains(&file.path()))
        .cloned()
        .collect();
    test.shelf
        .keep_rest(test.fs.as_ref(), &list, &taken)
        .await
        .unwrap();

    let lists = test.load().await;
    assert_eq!(lists.len(), 2);
    let paths = |list: &ShelvedList| {
        list.files
            .iter()
            .map(|file| file.path().to_string())
            .collect::<Vec<_>>()
    };
    let rest = lists.iter().find(|list| !list.is_unshelved).unwrap();
    let copy = lists.iter().find(|list| list.is_unshelved).unwrap();
    assert_eq!(rest.file, list.file);
    assert_eq!(paths(rest), ["b.txt", "c.bin"]);
    assert_eq!(paths(copy), ["a.txt", "d.bin"]);
    assert_eq!(copy.description, "Work");
    for file in [
        ".idea/shelf/Work/shelved.patch",
        ".idea/shelf/Work1/shelved.patch",
    ] {
        let patch = String::from_utf8(test.get(file).unwrap()).unwrap();
        assert_eq!(patch.matches(unknown).count(), 1, "{file}");
    }

    // Both can still be unshelved.
    test.put("a.txt", "one\n");
    test.put("b.txt", "one\n");
    test.unshelve(&rest.files).await.unwrap();
    test.unshelve(&copy.files).await.unwrap();
    assert_eq!(test.get("a.txt").unwrap(), b"two\n");
    assert_eq!(test.get("b.txt").unwrap(), b"two\n");
    assert_eq!(test.get("c.bin").unwrap(), b"\x89PNG\r\n\x1a\nc");
    assert_eq!(test.get("d.bin").unwrap(), b"\x89PNG\r\n\x1a\nd");
}

#[gpui::test]
async fn a_list_that_changed_meanwhile_is_not_written(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let files = [
        test.file(at("a.txt", b"one\n"), at("a.txt", b"two\n")),
        test.file(at("b.txt", b"one\n"), at("b.txt", b"two\n")),
    ];
    let (list, _) = test
        .shelf
        .write(test.fs.as_ref(), "Work", &files)
        .await
        .unwrap();
    let patch_file = ".idea/shelf/Work/shelved.patch";
    let patch = String::from_utf8(test.get(patch_file).unwrap()).unwrap();
    let changed = patch.replace("+two", "+three");
    test.put(patch_file, &changed);
    test.shelf
        .keep_rest(test.fs.as_ref(), &list, &list.files[..1])
        .await
        .unwrap_err();
    assert_eq!(test.get(patch_file).unwrap(), changed.as_bytes());
    assert_eq!(test.load().await.len(), 1);
}

#[gpui::test]
async fn a_patch_is_made_between_two_kinds_of_line_break(cx: &mut TestAppContext) {
    let test = TestShelf::new(cx);
    let file =
        |before: &[u8], after: &[u8]| test.file(at("src/b.txt", before), at("src/b.txt", after));

    let patches = test
        .shelf
        .patches_of(&[file(b"one\r\ntwo\r\n", b"one\nthree\n")])
        .unwrap();
    let text = crate::patch::write(&patches);
    assert!(text.contains("-two") && text.contains("+three"), "{text}");
    assert!(!text.contains("-one"), "{text}");

    let refusal = |file| test.shelf.patches_of(&[file]).unwrap_err().to_string();
    assert!(refusal(file(b"one\r\n", b"one\n")).contains("Only the line breaks"));
    assert!(refusal(file(b"one\n", b"\0\x01")).contains("not text"));
}
