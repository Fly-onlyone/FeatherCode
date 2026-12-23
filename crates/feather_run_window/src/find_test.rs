//! Finds a test in the files of the project: the line where it failed, or its definition. Test
//! frameworks name their tests and only some of them the places.

use crate::{
    test_command::Framework,
    test_results::TestTarget,
    test_tree::{TestPath, TestPlace},
};
use anyhow::{Context as _, Result};
use editor::Editor;
use gpui::{AsyncWindowContext, Entity, WeakEntity};
use language::Point;
use project::{Project, ProjectPath};
use std::path::{Path, PathBuf};
use workspace::Workspace;

/// The lines of text in the best files are read, not in all that could hold the test.
const MAX_READ_FILES: usize = 400;

pub async fn open_test(
    workspace: &WeakEntity<Workspace>,
    target: TestTarget,
    directory: Option<PathBuf>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone())?;
    let files = cx.update(|_, cx| {
        project
            .read(cx)
            .visible_worktrees(cx)
            .flat_map(|worktree| {
                let worktree = worktree.read(cx);
                let id = worktree.id();
                worktree
                    .files(false, 0)
                    .map(|entry| ProjectPath {
                        worktree_id: id,
                        path: entry.path.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    })?;

    if let Some(place) = &target.place {
        let found =
            cx.update(|_, cx| place_in_project(&project, place, directory.as_deref(), &files, cx))?;
        if let Some(path) = found {
            return open_line(workspace, path, place.line, cx).await;
        }
    }

    let names = files
        .iter()
        .map(|file| file.path.as_unix_str())
        .collect::<Vec<_>>();
    let candidates = candidate_files(target.framework, &target.path, &names);
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    for index in candidates.into_iter().take(MAX_READ_FILES) {
        let Some(file) = files.get(index) else {
            continue;
        };
        let absolute = project.read_with(cx, |project, cx| project.absolute_path(file, cx));
        let Some(absolute) = absolute else {
            continue;
        };
        // A file that is gone or is no text cannot hold the test.
        let Ok(text) = fs.load(&absolute).await else {
            continue;
        };
        if let Some(line) = line_of_test(target.framework, &target.path, &text) {
            return open_line(workspace, file.clone(), line, cx).await;
        }
    }
    let name = target.path.last().cloned().unwrap_or_default();
    anyhow::bail!("Feather did not find “{name}” in the files of the project.")
}

fn place_in_project(
    project: &Entity<Project>,
    place: &TestPlace,
    directory: Option<&Path>,
    files: &[ProjectPath],
    cx: &gpui::App,
) -> Option<ProjectPath> {
    let project = project.read(cx);
    let path = Path::new(&place.file);
    let absolute = if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        directory.map(|directory| directory.join(path))
    };
    if let Some(found) = absolute
        .and_then(|path| project.find_project_path(path, cx))
        .filter(|found| files.contains(found))
    {
        return Some(found);
    }
    // Cargo names files from the folder of the workspace, and Go only by their names.
    let wanted = place.file.replace('\\', "/");
    files
        .iter()
        .filter(|file| ends_with_path(file.path.as_unix_str(), &wanted))
        .min_by_key(|file| file.path.as_unix_str().len())
        .cloned()
}

async fn open_line(
    workspace: &WeakEntity<Workspace>,
    path: ProjectPath,
    line: u32,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let item = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        })?
        .await?;
    let editor = item
        .downcast::<Editor>()
        .context("The file does not open as text.")?;
    editor.update_in(cx, |editor, window, cx| {
        editor.go_to_singleton_buffer_point(Point::new(line.saturating_sub(1), 0), window, cx);
    })?;
    Ok(())
}

/// Whether the last folders and the name of `path` are those of `wanted`.
fn ends_with_path(path: &str, wanted: &str) -> bool {
    let wanted = wanted.trim_start_matches("./").trim_start_matches("../");
    !wanted.is_empty()
        && path
            .strip_suffix(wanted)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
}

/// The files that can define the test, the best first.
fn candidate_files(framework: Framework, path: &TestPath, files: &[&str]) -> Vec<usize> {
    let score = |file: &str| -> Option<usize> {
        match framework {
            Framework::CargoTest | Framework::Nextest => {
                if !file.ends_with(".rs") {
                    return None;
                }
                // Modules have the names of their files, mostly.
                let parts = file.trim_end_matches(".rs").split('/').collect::<Vec<_>>();
                // Only what is under `src` names modules. Without one, the folder `tests` holds
                // programs of their own and is not the module of that name.
                let module_parts = match parts.iter().position(|part| *part == "src") {
                    Some(source_folder) => parts
                        .iter()
                        .skip(source_folder + 1)
                        .copied()
                        .collect::<Vec<_>>(),
                    None => parts
                        .iter()
                        .enumerate()
                        .filter(|(index, part)| index + 1 == parts.len() || **part != "tests")
                        .map(|(_, part)| *part)
                        .collect(),
                };
                let modules = path
                    .get(1..)
                    .unwrap_or_default()
                    .iter()
                    .filter(|module| module_parts.contains(&module.as_str()))
                    .count();
                let program = path.first().map(String::as_str).unwrap_or_default();
                let source = program
                    .rsplit_once(" (")
                    .and_then(|(_, source)| source.strip_suffix(')'))
                    .unwrap_or_default()
                    .replace('\\', "/");
                // `demo::it` and `demo (tests/it.rs)` name a program and a file of it.
                let name = program
                    .split([' ', ':'])
                    .next()
                    .unwrap_or_default()
                    .replace('_', "-");
                let is_in_package = parts
                    .iter()
                    .any(|part| !name.is_empty() && part.replace('_', "-") == name);
                let is_documentation = path
                    .get(1)
                    .and_then(|name| name.split_once(" - "))
                    .is_some_and(|(source, _)| ends_with_path(file, &source.replace('\\', "/")));
                Some(
                    modules * 4
                        + usize::from(ends_with_path(file, &source)) * 3
                        + usize::from(is_in_package)
                        + usize::from(is_documentation) * 100,
                )
            }
            Framework::GoTest => {
                let (folder, name) = file.rsplit_once('/').unwrap_or(("", file));
                if !name.ends_with("_test.go") {
                    return None;
                }
                // The end of the package is the folder, and its start the name of the module.
                let package = path.first().map(String::as_str).unwrap_or_default();
                let common = package
                    .rsplit('/')
                    .zip(folder.rsplit('/'))
                    .take_while(|(left, right)| left == right)
                    .count();
                Some(common)
            }
            Framework::Unittest => {
                let module = path.first()?.replace('.', "/");
                let file = file.strip_suffix(".py")?;
                ends_with_path(file, &module).then_some(1)
            }
            // These name the file itself.
            Framework::Pytest | Framework::Jest | Framework::Vitest => {
                ends_with_path(file, &path.first()?.replace('\\', "/")).then_some(1)
            }
            Framework::NodeTest => {
                let extension = file.rsplit('.').next()?;
                let is_script = matches!(extension, "js" | "cjs" | "mjs" | "ts" | "cts" | "mts");
                is_script.then(|| usize::from(file.contains("test")))
            }
        }
    };
    let mut scored = files
        .iter()
        .enumerate()
        .filter_map(|(index, file)| Some((index, score(file)?)))
        .collect::<Vec<_>>();
    // Of equal ones the nearest to the root comes first.
    scored.sort_by_key(|(index, score)| {
        (
            std::cmp::Reverse(*score),
            files.get(*index).map_or(0, |file| file.len()),
        )
    });
    scored.into_iter().map(|(index, _)| index).collect()
}

/// The line of the definition, from 1.
fn line_of_test(framework: Framework, path: &TestPath, text: &str) -> Option<u32> {
    let find = |is_definition: &dyn Fn(&str) -> bool| {
        text.lines()
            .position(|line| is_definition(line.trim()))
            .and_then(|index| u32::try_from(index + 1).ok())
    };
    let name = path.last()?;
    match framework {
        Framework::CargoTest | Framework::Nextest => {
            // `src/lib.rs - add (line 3)`
            if let Some(line) = name
                .rsplit_once(" (line ")
                .and_then(|(_, line)| line.strip_suffix(')'))
            {
                return line.parse().ok();
            }
            if path.len() == 1 {
                return Some(1);
            }
            find(&|line| defines(line, "fn ", name)).or_else(|| {
                find(&|line| defines(line, "mod ", name) && line.trim_end().ends_with('{'))
            })
        }
        Framework::GoTest => {
            let test = path.get(1)?;
            let line = find(&|line| defines(line, "func ", test));
            // A subtest has spaces where its name has underscores.
            let subtest = path.get(2).and_then(|_| {
                let name = name.replace('_', " ");
                find(&|line| {
                    line.contains(&format!("\"{name}\""))
                        || line.contains(&format!("\"{}\"", name.replace(' ', "_")))
                })
            });
            line.and_then(|line| subtest.filter(|subtest| *subtest > line).or(Some(line)))
        }
        Framework::Pytest | Framework::Unittest => {
            if path.len() == 1 {
                return Some(1);
            }
            // The parameters of a test stand behind its name.
            let names = path
                .iter()
                .skip(1)
                .map(|name| name.split('[').next().unwrap_or(name))
                .filter(|name| !name.starts_with('('))
                .collect::<Vec<_>>();
            let mut line = 0;
            for name in names {
                // Each name stands behind that of its class.
                let found = text
                    .lines()
                    .enumerate()
                    .skip(line)
                    .find(|(_, line)| {
                        let line = line.trim();
                        defines(line, "def ", name) || defines(line, "class ", name)
                    })
                    .map(|(index, _)| index + 1)?;
                line = found;
            }
            u32::try_from(line).ok()
        }
        Framework::NodeTest | Framework::Jest | Framework::Vitest => {
            if path.len() == 1 && framework != Framework::NodeTest {
                return Some(1);
            }
            find(&|line| {
                ['\'', '"', '`'].iter().any(|quote| {
                    line.contains(&format!("({quote}{name}{quote}"))
                        || line.starts_with(&format!("{quote}{name}{quote}"))
                })
            })
        }
    }
}

/// Whether the line declares `name`, with a word before it such as `fn `.
fn defines(line: &str, word: &str, name: &str) -> bool {
    line.split_once(word)
        .filter(|(before, _)| {
            // `pub async fn`, and not a comment or a text.
            !before.contains(['"', '/', '#'])
        })
        .and_then(|(_, rest)| rest.strip_prefix(name))
        .is_some_and(|rest| {
            !rest.starts_with(|character: char| character.is_alphanumeric() || character == '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(names: &[&str]) -> TestPath {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn best<'a>(framework: Framework, names: &[&str], files: &[&'a str]) -> Option<&'a str> {
        let index = *candidate_files(framework, &path(names), files).first()?;
        files.get(index).copied()
    }

    #[test]
    fn looks_first_where_the_test_most_likely_is() {
        let files = [
            "crates/other/src/parser.rs",
            "crates/demo/src/lib.rs",
            "crates/demo/src/parser.rs",
            "crates/demo/tests/it.rs",
            "README.md",
        ];
        let rust = |names: &[&str]| best(Framework::CargoTest, names, &files);
        assert_eq!(
            rust(&["demo (src/lib.rs)", "parser", "tests", "reads"]),
            Some("crates/demo/src/parser.rs")
        );
        assert_eq!(
            rust(&["it (tests/it.rs)", "works"]),
            Some("crates/demo/tests/it.rs")
        );
        assert_eq!(
            rust(&["Doc-tests demo", "crates/demo/src/lib.rs - add (line 3)"]),
            Some("crates/demo/src/lib.rs")
        );

        let files = ["store/store_test.go", "api/api_test.go", "api/api.go"];
        assert_eq!(
            best(
                Framework::GoTest,
                &["example.com/demo/api", "TestA"],
                &files
            ),
            Some("api/api_test.go")
        );
        let files = ["app/test_a.py", "tests/test_a.py"];
        assert_eq!(
            best(
                Framework::Unittest,
                &["tests.test_a", "TestA", "test_x"],
                &files
            ),
            Some("tests/test_a.py")
        );
        assert_eq!(
            best(Framework::Pytest, &["test_b.py", "test_x"], &files),
            None
        );
    }

    #[test]
    fn finds_the_line_of_a_definition() {
        let rust = "// fn works is below\nfn works_too() {}\n\n#[test]\nasync fn works() {}\nmod tests {\n";
        let line = |framework, names: &[&str], text| line_of_test(framework, &path(names), text);
        assert_eq!(line(Framework::CargoTest, &["d", "works"], rust), Some(5));
        assert_eq!(line(Framework::CargoTest, &["d", "tests"], rust), Some(6));
        assert_eq!(line(Framework::CargoTest, &["d", "missing"], rust), None);
        assert_eq!(
            line(
                Framework::CargoTest,
                &["d", "src/lib.rs - add (line 12)"],
                ""
            ),
            Some(12)
        );

        let python = "def test_x():\n    pass\n\nclass TestA:\n    def test_x(self):\n";
        assert_eq!(
            line(Framework::Pytest, &["a.py", "test_x[1]"], python),
            Some(1)
        );
        assert_eq!(
            line(Framework::Pytest, &["a.py", "TestA", "test_x"], python),
            Some(5)
        );

        let script = "describe('math', () => {\n  it(\"adds 1\", () => {});\n});\n";
        assert_eq!(
            line(Framework::Jest, &["a.test.js", "math", "adds 1"], script),
            Some(2)
        );

        let go = "func TestAdd(t *testing.T) {\n\tt.Run(\"with zero\", f)\n}\n";
        assert_eq!(
            line(Framework::GoTest, &["p", "TestAdd", "with_zero"], go),
            Some(2)
        );
        assert_eq!(
            line(Framework::GoTest, &["p", "TestAdd", "gone"], go),
            Some(1)
        );
    }

    #[test]
    fn compares_whole_names_of_files() {
        assert!(ends_with_path("a/src/lib.rs", "src/lib.rs"));
        assert!(ends_with_path("src/lib.rs", "./src/lib.rs"));
        assert!(!ends_with_path("a/mylib.rs", "lib.rs"));
        assert!(!ends_with_path("a/lib.rs", ""));
    }
}
