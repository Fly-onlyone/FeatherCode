const PROJECT_DIRECTORY_MACRO: &str = "$PROJECT_DIR$";
const MODULE_DIRECTORY_MACRO: &str = "$MODULE_DIR$";
const USER_HOME_MACRO: &str = "$USER_HOME$";
const FILE_SCHEME: &str = "file://";

/// The directories that JetBrains' path macros stand for in one file. A module file (`.iml`) sets
/// `module_directory`; the other files do not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathMacros {
    pub project_directory: Option<String>,
    pub module_directory: Option<String>,
    pub user_home: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiderSolution {
    pub name: String,
    pub solution_directory: String,
}

impl PathMacros {
    /// Text with a macro of unknown value is left as it is, so that saving it again loses nothing.
    pub fn expand(&self, text: &str) -> String {
        let mut expanded = text.to_string();
        for (name, directory) in [
            (PROJECT_DIRECTORY_MACRO, &self.project_directory),
            (MODULE_DIRECTORY_MACRO, &self.module_directory),
            (USER_HOME_MACRO, &self.user_home),
        ] {
            if let Some(directory) = directory {
                let directory = forward_slashes(directory);
                expanded = expanded.replace(name, directory.trim_end_matches('/'));
            }
        }
        if expanded == text {
            expanded
        } else {
            resolve_dots(&forward_slashes(&expanded))
        }
    }

    /// For text that is not a path but can hold one, such as program parameters: only the macros
    /// change, so backslashes and quotes in the rest stay.
    pub fn expand_in_text(&self, text: &str) -> String {
        [
            (PROJECT_DIRECTORY_MACRO, &self.project_directory),
            (MODULE_DIRECTORY_MACRO, &self.module_directory),
            (USER_HOME_MACRO, &self.user_home),
        ]
        .into_iter()
        .fold(
            text.to_string(),
            |text, (name, directory)| match directory {
                Some(directory) => {
                    text.replace(name, forward_slashes(directory).trim_end_matches('/'))
                }
                None => text,
            },
        )
    }

    pub fn collapse(&self, path: &str) -> String {
        let path = forward_slashes(path);
        // A module file is shared by every project that holds the module, so it never names the
        // project directory.
        let base = match &self.module_directory {
            Some(directory) => Some((MODULE_DIRECTORY_MACRO, directory)),
            None => self
                .project_directory
                .as_ref()
                .map(|directory| (PROJECT_DIRECTORY_MACRO, directory)),
        };
        let home = self
            .user_home
            .as_ref()
            .map(|directory| (USER_HOME_MACRO, directory));
        for (name, directory) in base.into_iter().chain(home) {
            let directory = forward_slashes(directory);
            if let Some(rest) = strip_directory(&path, directory.trim_end_matches('/')) {
                return format!("{name}{rest}");
            }
        }
        path
    }

    /// The path of a `file://` URL. Other URLs, such as `jar://`, give `None`.
    pub fn expand_url(&self, url: &str) -> Option<String> {
        url.strip_prefix(FILE_SCHEME).map(|path| self.expand(path))
    }

    pub fn collapse_url(&self, path: &str) -> String {
        format!("{FILE_SCHEME}{}", self.collapse(path))
    }
}

/// What `$MODULE_DIR$` means for this module file: its directory, or the parent of `.idea` when the
/// file is inside `.idea`.
pub fn module_directory_of(module_file: &str) -> Option<String> {
    let module_file = forward_slashes(module_file);
    let (directory, _) = module_file.rsplit_once('/')?;
    match directory.rsplit_once('/') {
        Some((parent, name)) if name.eq_ignore_ascii_case(".idea") => Some(parent.to_string()),
        _ => Some(directory.to_string()),
    }
}

/// What `$PROJECT_DIR$` means for this `.idea` directory. In Rider's nested layout that is the
/// `.idea.<solution>` directory, from which Rider writes paths such as `$PROJECT_DIR$/../..`.
pub fn project_directory_of(idea_directory: &str) -> Option<String> {
    let idea_directory = forward_slashes(idea_directory);
    let (parent, _) = idea_directory.trim_end_matches('/').rsplit_once('/')?;
    Some(parent.to_string())
}

/// Recognises Rider's `<solution directory>/.idea/.idea.<solution>/.idea`.
pub fn rider_solution(idea_directory: &str) -> Option<RiderSolution> {
    let idea_directory = forward_slashes(idea_directory);
    let (nested, inner) = idea_directory.trim_end_matches('/').rsplit_once('/')?;
    let (outer, solution) = nested.rsplit_once('/')?;
    let (solution_directory, outer_name) = outer.rsplit_once('/')?;
    let name = solution.strip_prefix(".idea.")?;
    (inner == ".idea" && outer_name == ".idea" && !name.is_empty()).then(|| RiderSolution {
        name: name.to_string(),
        solution_directory: solution_directory.to_string(),
    })
}

fn forward_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

fn is_drive(segment: &str) -> bool {
    matches!(segment.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// The part of `path` below `directory`, starting with `/`, or empty when both are the same.
fn strip_directory<'a>(path: &'a str, directory: &str) -> Option<&'a str> {
    if directory.is_empty() {
        return None;
    }
    let head = path.get(..directory.len())?;
    let rest = path.get(directory.len()..)?;
    let same = match (head.split_at_checked(2), directory.split_at_checked(2)) {
        (Some((drive, tail)), Some((other_drive, other_tail)))
            if is_drive(drive) && is_drive(other_drive) =>
        {
            drive.eq_ignore_ascii_case(other_drive) && tail == other_tail
        }
        _ => head == directory,
    };
    (same && (rest.is_empty() || rest.starts_with('/'))).then_some(rest)
}

fn resolve_dots(path: &str) -> String {
    let (scheme, path) = match path.find("://") {
        Some(position) => path.split_at_checked(position + 3).unwrap_or(("", path)),
        None => ("", path),
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "." => {}
            ".." => match segments.last() {
                Some(&last) if !last.is_empty() && last != ".." && !is_drive(last) => {
                    segments.pop();
                }
                _ => segments.push(segment),
            },
            _ => segments.push(segment),
        }
    }
    let mut resolved = segments.join("/");
    if is_drive(&resolved) || (resolved.is_empty() && path.starts_with('/')) {
        resolved.push('/');
    }
    format!("{scheme}{resolved}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_macros() -> PathMacros {
        PathMacros {
            project_directory: Some(r"D:\work\app".into()),
            module_directory: None,
            user_home: Some("C:/Users/someone/".into()),
        }
    }

    #[test]
    fn macros_expand_with_both_separators() {
        let macros = project_macros();
        assert_eq!(macros.expand("$PROJECT_DIR$/src"), "D:/work/app/src");
        assert_eq!(
            macros.expand(r"$PROJECT_DIR$\src\main"),
            "D:/work/app/src/main"
        );
        assert_eq!(macros.expand("$PROJECT_DIR$/../lib"), "D:/work/lib");
        assert_eq!(macros.expand("$PROJECT_DIR$/../.."), "D:/");
        assert_eq!(
            macros.expand("$USER_HOME$/.jdks/17"),
            "C:/Users/someone/.jdks/17"
        );
        assert_eq!(
            macros.expand_url("file://$PROJECT_DIR$/a b/é").as_deref(),
            Some("D:/work/app/a b/é")
        );
        assert_eq!(macros.expand_url("jar://$PROJECT_DIR$/a.jar!/"), None);
        assert_eq!(
            macros.expand("jar://$PROJECT_DIR$/a.jar!/"),
            "jar://D:/work/app/a.jar!/"
        );
    }

    #[test]
    fn text_around_a_macro_is_kept() {
        assert_eq!(
            project_macros()
                .expand_in_text(r#"--x "a\"b" C:\d\..\e --root=$PROJECT_DIR$/../x $HOME"#),
            r#"--x "a\"b" C:\d\..\e --root=D:/work/app/../x $HOME"#
        );
    }

    #[test]
    fn what_cannot_expand_is_kept() {
        let macros = project_macros();
        for text in ["$MODULE_DIR$/src", "$OTHER$/x", r"..\x", ""] {
            assert_eq!(macros.expand(text), text);
        }
    }

    #[test]
    fn paths_collapse_to_the_closest_macro() {
        let mut macros = project_macros();
        assert_eq!(macros.collapse(r"d:\work\app\src"), "$PROJECT_DIR$/src");
        assert_eq!(macros.collapse("D:/work/app"), "$PROJECT_DIR$");
        assert_eq!(
            macros.collapse("D:/work/application"),
            "D:/work/application"
        );
        assert_eq!(macros.collapse("D:/work/App/src"), "D:/work/App/src");
        assert_eq!(macros.collapse("c:/Users/someone/sdk"), "$USER_HOME$/sdk");
        assert_eq!(
            macros.collapse_url("D:/work/app/src"),
            "file://$PROJECT_DIR$/src"
        );

        macros.module_directory = Some("D:/work/app/module".into());
        assert_eq!(macros.collapse("D:/work/app/module/a"), "$MODULE_DIR$/a");
        assert_eq!(macros.collapse("D:/work/app/other"), "D:/work/app/other");
    }

    #[test]
    fn module_and_project_directories() {
        assert_eq!(
            module_directory_of(r"D:\work\app\.idea\app.iml").as_deref(),
            Some("D:/work/app")
        );
        assert_eq!(
            module_directory_of("D:/work/app/tool/tool.iml").as_deref(),
            Some("D:/work/app/tool")
        );
        assert_eq!(
            project_directory_of(r"D:\work\app\.idea").as_deref(),
            Some("D:/work/app")
        );
    }

    #[test]
    fn the_rider_layout_is_recognised() {
        assert_eq!(
            rider_solution(r"D:\work\app\.idea\.idea.App\.idea"),
            Some(RiderSolution {
                name: "App".into(),
                solution_directory: "D:/work/app".into(),
            })
        );
        assert_eq!(rider_solution("D:/work/app/.idea"), None);
        assert_eq!(rider_solution("D:/work/app/.idea/inspectionProfiles"), None);
    }
}
