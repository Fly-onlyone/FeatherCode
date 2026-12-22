//! The names of a session's branch and folder.

const BRANCH_PREFIX: &str = "feather/";
const MAX_NAME_LENGTH: usize = 40;
const MAX_TITLE_LENGTH: usize = 60;

/// Names that Windows keeps for devices. Git stores a branch as a file with the branch's name.
const RESERVED: &[&str] = &["con", "prn", "aux", "nul"];

/// A short title for the task: its first line.
pub fn title_for_task(task: &str) -> String {
    let line = task
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Session");
    util::truncate_and_trailoff(line, MAX_TITLE_LENGTH)
}

/// A branch name made of the first words of the task, different from all `taken` ones.
pub fn branch_for_task(task: &str, taken: &[String]) -> String {
    let mut name = String::new();
    for word in task
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let word = word.to_lowercase();
        let separator = usize::from(!name.is_empty());
        if name.chars().count() + separator + word.chars().count() > MAX_NAME_LENGTH {
            break;
        }
        if separator == 1 {
            name.push('-');
        }
        name.push_str(&word);
    }
    if name.is_empty() {
        // The task has no words, or a first word that is too long for a name.
        name = task
            .chars()
            .filter(|character| character.is_alphanumeric())
            .take(MAX_NAME_LENGTH)
            .flat_map(char::to_lowercase)
            .collect();
    }
    if name.is_empty() || is_reserved(&name) {
        name = format!("session{}{name}", if name.is_empty() { "" } else { "-" });
    }

    // Git cannot have the branch `feather` and a branch below it at the same time.
    let prefix = if taken
        .iter()
        .any(|branch| branch.eq_ignore_ascii_case("feather"))
    {
        "feather-"
    } else {
        BRANCH_PREFIX
    };
    free_name(&format!("{prefix}{name}"), |candidate| {
        taken.iter().any(|branch| collide(candidate, branch))
    })
}

/// Why Git would refuse the name of a new branch, or `None` when it is fine.
pub fn branch_problem(name: &str, taken: &[String]) -> Option<String> {
    if name.is_empty() {
        return Some("Enter a name for the branch.".into());
    }
    if let Some(character) = name
        .chars()
        .find(|character| character.is_whitespace() || " ~^:?*[\\".contains(*character))
    {
        return Some(if character.is_whitespace() {
            "A branch name cannot contain spaces.".into()
        } else {
            format!("A branch name cannot contain “{character}”.")
        });
    }
    let is_valid = !name.chars().any(char::is_control)
        && !name.contains("..")
        && !name.contains("@{")
        && !name.starts_with('-')
        && !name.ends_with('.')
        && name != "@"
        && name != "HEAD"
        && name.split('/').all(|part| {
            !part.is_empty() && !part.starts_with('.') && !part.to_lowercase().ends_with(".lock")
        });
    if !is_valid {
        return Some("Git does not accept this branch name.".into());
    }
    if name.split('/').any(is_reserved) {
        return Some("Windows keeps this name for a device. Choose another one.".into());
    }
    let taken = taken.iter().find(|branch| collide(name, branch))?;
    Some(if taken.eq_ignore_ascii_case(name) {
        format!("The branch “{taken}” exists already.")
    } else {
        format!("Git cannot have this branch beside the branch “{taken}”.")
    })
}

/// The name of the folder for a branch.
pub fn folder_for_branch(branch: &str) -> String {
    branch
        .strip_prefix(BRANCH_PREFIX)
        .unwrap_or(branch)
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || "-_.".contains(character) {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// The name itself, or the name with the first number that is free.
pub fn free_name(name: &str, is_taken: impl Fn(&str) -> bool) -> String {
    if !is_taken(name) {
        return name.to_string();
    }
    let mut number = 2_usize;
    loop {
        let candidate = format!("{name}-{number}");
        if !is_taken(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// Whether two branches cannot exist side by side. Branches are files and folders for Git, and
/// Windows does not tell `Fix` from `fix`.
fn collide(first: &str, second: &str) -> bool {
    let first = first.to_lowercase();
    let second = second.to_lowercase();
    first == second
        || first
            .strip_prefix(&second)
            .is_some_and(|rest| rest.starts_with('/'))
        || second
            .strip_prefix(&first)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_reserved(name: &str) -> bool {
    let name = name.to_lowercase();
    let stem = name.split('.').next().unwrap_or_default();
    RESERVED.contains(&stem)
        || ["com", "lpt"].iter().any(|device| {
            stem.strip_prefix(device).is_some_and(|number| {
                number.len() == 1 && number.chars().all(|digit| digit.is_ascii_digit())
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branches(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn test_branch_is_short_valid_and_unique() {
        let cases: &[(&str, &[&str], &str)] = &[
            ("Fix the login bug", &[], "feather/fix-the-login-bug"),
            (
                "Fix the login bug",
                &["feather/fix-the-login-bug", "feather/FIX-the-login-bug-2"],
                "feather/fix-the-login-bug-3",
            ),
            (
                "Make the import of very large projects faster, please, and add tests",
                &[],
                "feather/make-the-import-of-very-large-projects",
            ),
            ("  ../../etc: a~b^c ", &[], "feather/etc-a-b-c"),
            ("Füge Prüfungen hinzu", &[], "feather/füge-prüfungen-hinzu"),
            ("", &[], "feather/session"),
            ("???", &["feather/session"], "feather/session-2"),
            ("nul", &[], "feather/session-nul"),
            ("Fix it", &["feather"], "feather-fix-it"),
            ("Fix it", &["feather/fix-it/old"], "feather/fix-it-2"),
        ];
        for &(task, taken, expected) in cases {
            let taken = branches(taken);
            let branch = branch_for_task(task, &taken);
            assert_eq!(branch, expected);
            assert_eq!(branch_problem(&branch, &taken), None);
        }
        let long = branch_for_task(&"x".repeat(300), &[]);
        assert_eq!(long.len(), BRANCH_PREFIX.len() + MAX_NAME_LENGTH);
    }

    #[test]
    fn test_a_typed_branch_name_is_checked() {
        let taken = branches(&["main", "work/part"]);
        for name in [
            "",
            "a b",
            "a~b",
            "a..b",
            "/a",
            "a/",
            "a//b",
            ".a",
            "a/.b",
            "a.lock",
            "-a",
            "a.",
            "@",
            "a@{b",
            "a\\b",
            "feather/con",
            "Main",
            "work",
            "main/x",
        ] {
            assert!(branch_problem(name, &taken).is_some(), "{name:?}");
        }
        for name in ["a", "feather/a-b_c.d", "work/other", "maintain"] {
            assert_eq!(branch_problem(name, &taken), None, "{name:?}");
        }
    }

    #[test]
    fn test_folder_has_a_name_windows_accepts() {
        assert_eq!(folder_for_branch("feather/fix-it"), "fix-it");
        assert_eq!(folder_for_branch("team/a|b\"c"), "team-a-b-c");
    }

    #[test]
    fn test_title_is_the_first_line() {
        assert_eq!(title_for_task("\n  Fix it \nDetails"), "Fix it");
        assert!(title_for_task(&"long ".repeat(50)).chars().count() <= MAX_TITLE_LENGTH + 1);
    }
}
