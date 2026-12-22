//! Turning a template and a typed name into a file of a project.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result, anyhow, bail};
use chrono::NaiveDateTime;
use fs::{CreateOptions, RemoveOptions};
use gpui::{App, Entity, Task};
use language::{LineEnding, language_settings::AllLanguageSettings};
use project::{
    Project, ProjectPath, WorktreeId,
    idea::{FolderKind, IdeaModel, IdeaModels},
};
use settings::{LineEndingSetting, Settings as _, SettingsLocation};
use util::{ResultExt as _, rel_path::RelPath};
use worktree::CreatedEntry;

use crate::{
    store::Template,
    template_language::{self, Script},
};

const MAX_COMPONENT_LENGTH: usize = 255;

/// The variables that have a value without asking.
const PREDEFINED: &[&str] = &[
    "NAME",
    "DATE",
    "TIME",
    "YEAR",
    "MONTH",
    "MONTH_NAME_SHORT",
    "MONTH_NAME_FULL",
    "DAY",
    "DAY_NAME_SHORT",
    "DAY_NAME_FULL",
    "HOUR",
    "MINUTE",
    "SECOND",
    "USER",
    "PRODUCT_NAME",
    "PROJECT_NAME",
    "FILE_NAME",
    "FILE_PATH",
    "DIR_PATH",
    "PACKAGE_NAME",
    "DS",
];

/// Refuses what Windows cannot have as the name of one file or folder.
pub fn check_file_component(component: &str) -> Result<(), String> {
    if component.is_empty() {
        return Err("A part of the name is empty".to_string());
    }
    if component == "." || component == ".." {
        return Err(format!("“{component}” cannot be used in a name"));
    }
    if let Some(character) = component.chars().find(|character| {
        character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            )
    }) {
        return Err(format!(
            "“{}” cannot be used in a file name",
            character.escape_debug()
        ));
    }
    if component.ends_with('.') || component.ends_with(' ') {
        return Err("A name cannot end in a dot or a space".to_string());
    }
    if component.encode_utf16().count() > MAX_COMPONENT_LENGTH {
        return Err("The name is too long".to_string());
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|number| {
            let mut characters = number.chars();
            matches!(characters.next(), Some('0'..='9' | '¹' | '²' | '³'))
                && characters.next().is_none()
        });
    if numbered_device
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        return Err(format!("“{stem}” is a name that Windows reserves"));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct TargetName {
    /// The folders written in front of the name, outermost first.
    pub directories: Vec<String>,
    pub file_name: String,
    /// The file name without the template's extension.
    pub name: String,
}

/// Reads `folder/folder/name`, adding the template's extension unless the name ends with it.
pub fn target_name(input: &str, extension: &str) -> Result<TargetName, String> {
    let input = input.trim().replace('\\', "/");
    let input = input.trim_start_matches('/');
    if input.is_empty() {
        return Err("Enter a name".to_string());
    }
    let mut directories = input.split('/').map(str::to_string).collect::<Vec<_>>();
    let last = directories.pop().unwrap_or_default();
    if last.is_empty() {
        return Err("The name ends in a folder".to_string());
    }
    for directory in &directories {
        check_file_component(directory)?;
    }
    check_file_component(&last)?;
    let (name, file_name) = if extension.is_empty() {
        (last.clone(), last)
    } else {
        let suffix = format!(".{extension}");
        let stem = last
            .len()
            .checked_sub(suffix.len())
            .filter(|&length| length > 0)
            .and_then(|length| Some((last.get(..length)?, last.get(length..)?)))
            .filter(|(_, end)| end.eq_ignore_ascii_case(&suffix))
            .map(|(stem, _)| stem.to_string());
        match stem {
            Some(stem) => (stem, last),
            None => (last.clone(), format!("{last}{suffix}")),
        }
    };
    check_file_component(&file_name)?;
    Ok(TargetName {
        directories,
        file_name,
        name,
    })
}

/// What the predefined variables are read from.
#[derive(Clone, Debug)]
pub struct Surroundings {
    pub project_name: String,
    /// The folder the file was asked for in, relative to the project's root, with `/`.
    pub directory: Arc<RelPath>,
    pub worktree_root: PathBuf,
    pub model: Option<Arc<IdeaModel>>,
    pub user: String,
    pub now: NaiveDateTime,
}

/// The dotted package of a folder inside a source root that a module names, and nothing elsewhere.
fn package_name(model: Option<&IdeaModel>, directory: &RelPath) -> String {
    let Some(model) = model else {
        return String::new();
    };
    directory
        .ancestors()
        .find(|ancestor| {
            matches!(
                model.folders.kind(ancestor),
                Some(FolderKind::Source | FolderKind::Test)
            )
        })
        .and_then(|root| directory.strip_prefix(root).ok())
        .map(|package| package.components().collect::<Vec<_>>().join("."))
        .unwrap_or_default()
}

fn predefined_variables(
    surroundings: &Surroundings,
    directory: &RelPath,
    name: &str,
    file_name: &str,
) -> BTreeMap<String, String> {
    let now = surroundings.now;
    let format = |pattern: &str| now.format(pattern).to_string();
    let file_path = surroundings
        .worktree_root
        .join(directory.as_std_path())
        .join(file_name);
    [
        ("NAME", name.to_string()),
        ("DATE", format("%Y-%m-%d")),
        ("TIME", format("%H:%M")),
        ("YEAR", format("%Y")),
        ("MONTH", format("%m")),
        ("MONTH_NAME_SHORT", format("%b")),
        ("MONTH_NAME_FULL", format("%B")),
        ("DAY", format("%d")),
        ("DAY_NAME_SHORT", format("%a")),
        ("DAY_NAME_FULL", format("%A")),
        ("HOUR", format("%H")),
        ("MINUTE", format("%M")),
        ("SECOND", format("%S")),
        ("USER", surroundings.user.clone()),
        ("PRODUCT_NAME", "Feather".to_string()),
        ("PROJECT_NAME", surroundings.project_name.clone()),
        ("FILE_NAME", file_name.to_string()),
        ("FILE_PATH", file_path.to_string_lossy().replace('\\', "/")),
        ("DIR_PATH", directory.as_unix_str().to_string()),
        (
            "PACKAGE_NAME",
            package_name(surroundings.model.as_deref(), directory),
        ),
        ("DS", "$".to_string()),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect()
}

/// A template that was read and found to be usable.
#[derive(Debug)]
pub struct ParsedTemplate {
    text: Script,
    /// The template of the file name, for templates that have one.
    file_name: Option<Script>,
    extension: String,
}

impl ParsedTemplate {
    pub fn new(template: &Template) -> Result<Self> {
        let text = template
            .text
            .as_ref()
            .map_err(|problem| anyhow!("The template “{}” {problem}", template.key.file_name()))?;
        if template.has_more_files {
            bail!(
                "The template “{}” creates several files, which Feather cannot do",
                template.key.name
            );
        }
        let parse = |source: &str, what: &str| {
            template_language::parse(source)
                .map_err(|error| anyhow!("{what} “{}”, {error}", template.key.file_name()))
        };
        Ok(Self {
            text: parse(text, "Template")?,
            file_name: template
                .file_name
                .as_deref()
                .map(|source| parse(source, "File name of template"))
                .transpose()?,
            extension: template.key.extension.clone(),
        })
    }

    /// The variables to ask for, besides the name.
    pub fn asked_variables(&self) -> Vec<String> {
        let mut asked: Vec<String> = Vec::new();
        let scripts = self.file_name.iter().chain([&self.text]);
        for variable in scripts.flat_map(Script::variables) {
            if !PREDEFINED.contains(&variable.as_str()) && !asked.contains(variable) {
                asked.push(variable.clone());
            }
        }
        asked
    }

    /// The path below the chosen folder, the content with `\n` line breaks, and the cursor.
    pub fn prepare(
        &self,
        name_input: &str,
        answers: &BTreeMap<String, String>,
        surroundings: &Surroundings,
    ) -> Result<PreparedFile> {
        let mut target =
            target_name(name_input, &self.extension).map_err(|error| anyhow!(error))?;
        let directory_of = |folders: &[String]| -> Result<Arc<RelPath>> {
            let mut directory = surroundings.directory.clone();
            for folder in folders {
                directory = directory.join(RelPath::from_unix_str(folder)?).into();
            }
            Ok(directory)
        };
        let variables = |target: &TargetName, directory: &RelPath| {
            let mut variables =
                predefined_variables(surroundings, directory, &target.name, &target.file_name);
            for (name, value) in answers {
                variables
                    .entry(name.clone())
                    .or_insert_with(|| value.clone());
            }
            variables
        };
        if let Some(file_name) = &self.file_name {
            let directory = directory_of(&target.directories)?;
            let rendered = file_name.render(&variables(&target, &directory)).text;
            let renamed = target_name(rendered.trim(), &self.extension)
                .map_err(|error| anyhow!("The template's file name gives “{rendered}”. {error}"))?;
            target.directories.extend(renamed.directories);
            target.file_name = renamed.file_name;
        }
        let directory = directory_of(&target.directories)?;
        let rendered = self.text.render(&variables(&target, &directory));
        Ok(PreparedFile {
            path: directory
                .join(RelPath::from_unix_str(&target.file_name)?)
                .into(),
            content: rendered.text,
            cursor: rendered.cursor,
        })
    }
}

#[derive(Debug)]
pub struct PreparedFile {
    /// Relative to the project's root.
    pub path: Arc<RelPath>,
    pub content: String,
    pub cursor: Option<usize>,
}

/// Gives the text the line breaks and the final newline that the settings ask for.
pub fn apply_text_rules(
    mut content: String,
    line_ending: LineEndingSetting,
    ensure_final_newline: bool,
) -> String {
    if ensure_final_newline && !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    let line_ending = match line_ending {
        // A script with `\r` after its shebang does not start, so only a setting may ask for that.
        LineEndingSetting::Detect if content.starts_with("#!") => LineEnding::Unix,
        LineEndingSetting::Detect => LineEnding::default(),
        LineEndingSetting::PreferLf | LineEndingSetting::EnforceLf => LineEnding::Unix,
        LineEndingSetting::PreferCrlf | LineEndingSetting::EnforceCrlf => LineEnding::Windows,
    };
    match line_ending {
        LineEnding::Unix => content,
        LineEnding::Windows => content.replace('\n', "\r\n"),
    }
}

pub fn user_name() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

#[derive(Debug)]
pub struct CreatedFile {
    pub project_path: ProjectPath,
    /// Set when the project hides the file, so that it has to be opened by its path.
    pub excluded_path: Option<PathBuf>,
    pub cursor: Option<usize>,
}

/// Creates the file of a template in `directory`. An existing file is never written to.
pub fn create_from_template(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    directory: Arc<RelPath>,
    template: Arc<ParsedTemplate>,
    name: String,
    answers: BTreeMap<String, String>,
    cx: &mut App,
) -> Task<Result<CreatedFile>> {
    if !project.read(cx).is_local() {
        return Task::ready(Err(anyhow!(
            "Templates can only be used in projects on this computer"
        )));
    }
    let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
        return Task::ready(Err(anyhow!("The folder is no longer part of the project")));
    };
    let fs = project.read(cx).fs().clone();
    let languages = project.read(cx).languages().clone();
    let worktree_root = worktree.read(cx).abs_path().to_path_buf();
    let root_name = worktree.read(cx).root_name_str().to_string();
    let model = IdeaModels::model(worktree_id, cx);

    cx.spawn(async move |cx| {
        let name_file = worktree_root.join(".idea").join(".name");
        let project_name = if fs.is_file(&name_file).await {
            fs.load(&name_file)
                .await
                .log_err()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
        } else {
            None
        };
        let surroundings = Surroundings {
            project_name: project_name.unwrap_or(root_name),
            directory,
            worktree_root,
            model,
            user: user_name(),
            now: chrono::Local::now().naive_local(),
        };
        let prepared = template.prepare(&name, &answers, &surroundings)?;
        let abs_path = worktree.read_with(cx, |worktree, _| worktree.absolutize(&prepared.path));

        // Files of a language that is not installed yet have the settings of no language.
        let language = languages
            .load_language_for_file_path(&abs_path)
            .await
            .ok()
            .map(|language| language.name());
        let (line_ending, ensure_final_newline) = cx.update(|cx| {
            let location = SettingsLocation {
                worktree_id,
                path: &prepared.path,
            };
            let settings = AllLanguageSettings::get(Some(location), cx).language(
                Some(location),
                language.as_ref(),
                cx,
            );
            (settings.line_ending, settings.ensure_final_newline_on_save)
        });
        let content = apply_text_rules(prepared.content, line_ending, ensure_final_newline);

        let shown = prepared.path.as_unix_str().to_string();
        if fs.metadata(&abs_path).await?.is_some() {
            bail!("“{shown}” already exists");
        }
        if let Some(parent) = abs_path.parent() {
            fs.create_dir(parent)
                .await
                .with_context(|| format!("Failed to create the folder of “{shown}”"))?;
        }
        // Takes the name first, so that nothing that appears in the meantime is overwritten.
        fs.create_file(&abs_path, CreateOptions::default())
            .await
            .with_context(|| format!("Failed to create “{shown}”"))?;
        let written = worktree
            .update(cx, |worktree, cx| {
                worktree.create_entry(prepared.path.clone(), false, Some(content.into_bytes()), cx)
            })
            .await;
        let entry = match written {
            Ok(entry) => entry,
            Err(error) => {
                fs.remove_file(&abs_path, RemoveOptions::default())
                    .await
                    .log_err();
                return Err(error.context(format!("Failed to write “{shown}”")));
            }
        };
        Ok(CreatedFile {
            project_path: ProjectPath {
                worktree_id,
                path: prepared.path,
            },
            excluded_path: match entry {
                CreatedEntry::Included(_) => None,
                CreatedEntry::Excluded { abs_path } => Some(abs_path),
            },
            cursor: prepared.cursor,
        })
    })
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;
    use crate::store::{Origin, TemplateKey};

    fn template(file: &str, text: &str, file_name: Option<&str>) -> Template {
        Template {
            key: TemplateKey::from_file_name(file),
            origin: Origin::User,
            text: Ok(text.to_string()),
            file_name: file_name.map(str::to_string),
            has_more_files: false,
        }
    }

    fn surroundings(directory: &str) -> Surroundings {
        Surroundings {
            project_name: "orchard".to_string(),
            directory: RelPath::from_unix_str(directory)
                .expect("a relative path")
                .into(),
            worktree_root: PathBuf::from("root"),
            model: None,
            user: "gardener".to_string(),
            now: NaiveDate::from_ymd_opt(2030, 3, 7)
                .and_then(|date| date.and_hms_opt(9, 5, 2))
                .expect("a date"),
        }
    }

    fn prepare(
        template: &Template,
        directory: &str,
        name: &str,
        answers: &[(&str, &str)],
    ) -> Result<PreparedFile> {
        let answers = answers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        ParsedTemplate::new(template)?.prepare(name, &answers, &surroundings(directory))
    }

    #[test]
    fn test_names_with_folders_and_extensions() {
        let target = |input| target_name(input, "rs").expect("a usable name");
        assert_eq!(
            target("a/b/name"),
            TargetName {
                directories: vec!["a".into(), "b".into()],
                file_name: "name.rs".into(),
                name: "name".into(),
            }
        );
        assert_eq!(target(r"a\name.rs").directories, ["a"]);
        assert_eq!(target("name.RS").name, "name");
        assert_eq!(target("name.test").file_name, "name.test.rs");
        assert_eq!(target(".rs").file_name, ".rs.rs");
        assert_eq!(target("/lead").directories, Vec::<String>::new());
        assert_eq!(
            target_name("Dockerfile", "").map(|target| target.file_name),
            Ok("Dockerfile".to_string())
        );
    }

    #[test]
    fn test_unusable_names_are_refused() {
        for input in [
            "", "  ", "/", "a/", "a//b", "../a", "a/../b", "./a", "a<b", "a>b", "a:b", "a\"b",
            "a|b", "a?b", "a*b", "a\tb", "name.", "a./b", "a /b", "CON", "con.txt", "dir/nul",
            "PRN/a", "aux ", "COM1", "lpt9.log", "C:/a",
        ] {
            assert!(target_name(input, "rs").is_err(), "{input:?}");
        }
        assert!(target_name("console", "rs").is_ok());
        assert!(target_name("COM10", "rs").is_ok());
        assert!(target_name(&"a".repeat(253), "rs").is_err());
    }

    #[test]
    fn test_predefined_variables() {
        let template = template(
            "All.txt",
            "${NAME} ${FILE_NAME} ${DIR_PATH} ${PROJECT_NAME} ${USER}\n\
             ${DATE} ${TIME} ${YEAR}/${MONTH}/${DAY} ${HOUR}:${MINUTE} [${PACKAGE_NAME}] ${DS}{x}",
            None,
        );
        let prepared = prepare(&template, "src", "deep/note", &[]).expect("prepared");
        assert_eq!(prepared.path.as_unix_str(), "src/deep/note.txt");
        assert_eq!(
            prepared.content,
            "note note.txt src/deep orchard gardener\n2030-03-07 09:05 2030/03/07 09:05 [] ${x}"
        );
        assert!(
            ParsedTemplate::new(&template)
                .expect("parsed")
                .asked_variables()
                .is_empty()
        );
    }

    #[test]
    fn test_own_variables_are_asked_for_and_predefined_ones_are_not_replaced() {
        let template = template(
            "Type.rs",
            "#set($Kind = \"struct\")\n$Kind ${Owner} ${NAME} $Owner $Note",
            None,
        );
        assert_eq!(
            ParsedTemplate::new(&template)
                .expect("parsed")
                .asked_variables(),
            ["Owner", "Note"]
        );
        let prepared = prepare(
            &template,
            "",
            "thing",
            &[("Owner", "me"), ("Note", ""), ("NAME", "other")],
        )
        .expect("prepared");
        assert_eq!(prepared.content, "struct me thing me ");
        assert_eq!(prepared.path.as_unix_str(), "thing.rs");
    }

    #[test]
    fn test_file_name_of_a_template() {
        let with_file_name = template("Test.rs", "// ${FILE_NAME}", Some("${NAME}_${Suffix}"));
        assert_eq!(
            ParsedTemplate::new(&with_file_name)
                .expect("parsed")
                .asked_variables(),
            ["Suffix"]
        );
        let prepared =
            prepare(&with_file_name, "", "a/parser", &[("Suffix", "test")]).expect("prepared");
        assert_eq!(prepared.path.as_unix_str(), "a/parser_test.rs");
        assert_eq!(prepared.content, "// parser_test.rs");

        let error = prepare(&with_file_name, "", "parser", &[("Suffix", "a:b")])
            .expect_err("the file name is unusable");
        assert!(error.to_string().contains("parser_a:b"), "{error}");
    }

    #[test]
    fn test_unusable_templates_say_why() {
        let broken = template("Broken.rs", "a\n#foreach($x in $y)\n#end", None);
        let error = ParsedTemplate::new(&broken).expect_err("refused");
        assert_eq!(
            error.to_string(),
            "Template “Broken.rs”, line 2: “#foreach” is not supported"
        );

        let mut unreadable = template("Binary.rs", "", None);
        unreadable.text = Err("is not UTF-8 text".to_string());
        let error = ParsedTemplate::new(&unreadable).expect_err("refused");
        assert!(error.to_string().contains("Binary.rs” is not UTF-8"));

        let mut several = template("Several.rs", "", None);
        several.has_more_files = true;
        assert!(ParsedTemplate::new(&several).is_err());
    }

    #[test]
    fn test_line_endings_and_final_newline() {
        let apply = |content: &str, line_ending, newline| {
            apply_text_rules(content.to_string(), line_ending, newline)
        };
        assert_eq!(apply("a\nb", LineEndingSetting::EnforceLf, true), "a\nb\n");
        assert_eq!(
            apply("a\nb\n", LineEndingSetting::PreferCrlf, true),
            "a\r\nb\r\n"
        );
        assert_eq!(
            apply("a\nb", LineEndingSetting::EnforceCrlf, false),
            "a\r\nb"
        );
        assert_eq!(apply("", LineEndingSetting::EnforceCrlf, true), "");
        assert_eq!(
            apply("#!/bin/sh\n", LineEndingSetting::Detect, true),
            "#!/bin/sh\n"
        );
        assert_eq!(
            apply("a\n", LineEndingSetting::Detect, true),
            format!("a{}", LineEnding::default().as_str())
        );
    }
}
