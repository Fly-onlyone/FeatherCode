use super::*;
use pretty_assertions::assert_eq;

fn modified(old: &str, new: &str) -> FilePatch {
    FilePatch::between("src/a.txt", "src/a.txt", Some(old), Some(new))
}

fn applied(patch: &FilePatch, current: &str) -> Result<String, Vec<FailedHunk>> {
    patch
        .apply(Some(current.as_bytes()))
        .map(|content| String::from_utf8(content.unwrap()).unwrap())
}

fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|number| format!("line {number}\n"))
        .collect()
}

#[test]
fn a_patch_is_written_like_jetbrains_writes_it() {
    let mut changed = modified("a\nb\nc\nd\ne\nf", "a\nB\nc\nd\ne\nf");
    changed.charset = Some("UTF-8".into());
    let added = FilePatch::between("new file.txt", "new file.txt", None, Some("one\n"));
    let deleted = FilePatch::between("old.txt", "old.txt", Some("one\ntwo\n"), None);
    let renamed = FilePatch::between("from.txt", "to.txt", Some("same\n"), Some("same\n"));
    let empty = FilePatch::between("empty.txt", "empty.txt", None, Some(""));
    let filled = modified("", "text\n");
    let patches = [renamed, changed, added, deleted, empty, filled];

    let text = write(&patches);

    assert_eq!(
        text,
        "Index: src/a.txt
IDEA additional info:
Subsystem: com.intellij.openapi.diff.impl.patch.CharsetEP
<+>UTF-8
===================================================================
diff --git a/src/a.txt b/src/a.txt
--- a/src/a.txt\t(revision HEAD)
+++ b/src/a.txt\t(revision shelved)
@@ -1,5 +1,5 @@
 a
-b
+B
 c
 d
 e
Index: new file.txt
===================================================================
diff --git a/new file.txt b/new file.txt
new file mode 100644
--- /dev/null\t(revision HEAD)
+++ b/new file.txt\t(revision shelved)
@@ -0,0 +1,1 @@
+one
Index: old.txt
===================================================================
diff --git a/old.txt b/old.txt
deleted file mode 100644
--- a/old.txt\t(revision HEAD)
+++ /dev/null\t(revision HEAD)
@@ -1,2 +0,0 @@
-one
-two
Index: src/a.txt
===================================================================
diff --git a/src/a.txt b/src/a.txt
--- a/src/a.txt\t(revision HEAD)
+++ b/src/a.txt\t(revision shelved)
@@ -1,0 +1,1 @@
+text
diff --git a/from.txt b/to.txt
rename from from.txt
rename to to.txt
diff --git a/empty.txt b/empty.txt
new file mode 100644
"
    );
    let [renamed, changed, added, deleted, empty, filled] = patches;
    assert_eq!(
        parse(&text).unwrap(),
        [changed, added, deleted, filled, renamed, empty]
    );
}

#[test]
fn a_patch_of_a_jetbrains_ide_is_read() {
    let text = "Index: src/größe.txt
IDEA additional info:
Subsystem: com.intellij.openapi.diff.impl.patch.BaseRevisionTextPatchEP
<+>Größe\\nalt\\nEnde
Subsystem: com.intellij.openapi.diff.impl.patch.CharsetEP
<+>windows-1252
===================================================================
diff --git a/src/größe.txt b/src/größe.txt
--- a/src/größe.txt\t(revision 0123456789012345678901234567890123456789)
+++ b/src/größe.txt\t(date 1700000000000)
@@ -1,3 +1,3 @@
 Größe
-alt
+neu
 Ende
\\ No newline at end of file
Index: my file.txt
===================================================================
diff --git a/my file.txt b/other/my file.txt
rename from my file.txt
rename to other/my file.txt
--- a/my file.txt\t(revision 0123456789012345678901234567890123456789)
+++ b/other/my file.txt\t(date 1700000000000)
@@ -1,2 +1,2 @@
-one
+--- not a header

";
    let patches = parse(text).unwrap();
    assert_eq!(patches.len(), 2);
    let [first, second] = patches.as_slice() else {
        unreachable!()
    };
    assert_eq!(first.before, "src/größe.txt");
    assert_eq!(first.charset.as_deref(), Some("windows-1252"));
    assert_eq!(first.kind, PatchKind::Modified);
    assert_eq!(
        first.apply(Some(b"Gr\xf6\xdfe\r\nalt\r\nEnde")),
        Ok(Some(b"Gr\xf6\xdfe\r\nneu\r\nEnde".to_vec()))
    );
    assert_eq!(second.before, "my file.txt");
    assert_eq!(second.after, "other/my file.txt");
    assert_eq!(second.kind, PatchKind::Modified);
    assert_eq!(
        applied(second, "one\n\n"),
        Ok("--- not a header\n\n".into())
    );
}

#[test]
fn unusual_names_are_read() {
    let names = |line: &str| names_of_git_header(line).unwrap();
    let pair = |before: &str, after: &str| (before.to_string(), after.to_string());
    assert_eq!(names("a/one b/one"), pair("one", "one"));
    assert_eq!(names("a/x b/y b/x b/y"), pair("x b/y", "x b/y"));
    assert_eq!(names("a/old b/new"), pair("old", "new"));
    assert_eq!(
        names("\"a/gr\\303\\266\\303\\237e\" \"b/tab\\t\""),
        pair("größe", "tab\t")
    );
}

#[test]
fn a_new_file_gets_its_form_back() {
    let mut patch = FilePatch::between("a", "a", None, Some("é\r\nend"));
    patch.charset = Some("UTF-16LE".into());
    patch.form = Some(FileForm {
        windows_line_breaks: true,
        has_bom: false,
    });
    let expected: Vec<u8> = "é\r\nend"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let patch = parse(&write(&[patch])).unwrap().remove(0);
    assert_eq!(patch.apply(None), Ok(Some(expected.clone())));
    // The file is there already, with exactly this content.
    assert_eq!(patch.apply(Some(&expected)), Ok(Some(expected)));
    patch.apply(Some(b"other")).unwrap_err();

    // JetBrains writes only the name of the encoding.
    let mut patch = FilePatch::between("a", "a", None, Some("é\n"));
    patch.charset = Some("UTF-16LE".into());
    assert_eq!(
        patch.apply(None),
        Ok(Some(vec![0xFF, 0xFE, 0xE9, 0, 0x0A, 0]))
    );
    patch.charset = Some("no such encoding".into());
    patch.apply(None).unwrap_err();
}

#[test]
fn hunks_find_their_place() {
    let old = numbered_lines(40);
    let new = old
        .replace("line 5\n", "changed 5\n")
        .replace("line 30\n", "changed 30\nadded\n");
    let patch = modified(&old, &new);
    assert_eq!(patch.hunks.len(), 2);

    assert_eq!(applied(&patch, &old), Ok(new.clone()));
    assert_eq!(
        applied(&patch, &format!("first\nsecond\n{old}")),
        Ok(format!("first\nsecond\n{new}"))
    );
    assert_eq!(
        applied(&patch, &old.replace('\n', "\r\n")),
        Ok(new.replace('\n', "\r\n"))
    );
    assert_eq!(applied(&patch, &new), Ok(new.clone()), "already applied");
    assert_eq!(
        applied(&patch, &old.replace("line 5\n", "changed 5\n")),
        Ok(new),
        "one of two is already applied"
    );

    let failed = applied(&patch, &old.replace("line 31\n", "other\n")).unwrap_err();
    assert_eq!(
        failed,
        [FailedHunk {
            line: 30,
            text: "line 30".into()
        }]
    );
}

#[test]
fn the_end_of_a_file_is_exact() {
    for (old, new) in [
        ("a", "a\n"),
        ("a\n", "a"),
        ("a\nb", "a\nb\nc"),
        ("a\nb\n", "a\nb\nc\n"),
        ("a\nb\n", "a\n"),
        ("", "a"),
        ("a\n", ""),
        ("\n\n", "\n"),
    ] {
        let patch = parse(&write(&[modified(old, new)])).unwrap().remove(0);
        assert_eq!(applied(&patch, old), Ok(new.into()), "{old:?} to {new:?}");
        assert_eq!(
            FilePatch::between("a", "a", None, Some(new)).apply(None),
            Ok(Some(new.as_bytes().to_vec()))
        );
        assert_eq!(
            FilePatch::between("a", "a", Some(old), None).apply(Some(old.as_bytes())),
            Ok(None)
        );
    }
    let patch = modified("a\nb\nc\n", "a\nb\nc\nd\n");
    assert_eq!(
        applied(&patch, "a\nb\nc\nd\n"),
        Ok("a\nb\nc\nd\n".into()),
        "lines are not added twice"
    );
}

#[test]
fn a_broken_patch_is_refused() {
    for text in [
        "--- a/x\n",
        "--- a/x\n+++ b/x\n@@ -1,2 +1,1 @@\n-a\n",
        "--- a/x\n+++ b/x\n@@ nonsense @@\n",
        "diff --git a/x b/x\nindex 1..2\nGIT binary patch\nliteral 1\n",
    ] {
        parse(text).unwrap_err();
    }
    assert!(parse("").unwrap().is_empty());
}
