//! Feather: the live templates that come with the program, and what the settings make of them.
//! A template of the user with the same abbreviation stands in place of a bundled one.
//!
//! The leading tabs of a body stand for one level of indentation.

use std::sync::Arc;

use gpui::{App, Global};
use settings::{RegisterSetting, Settings, SettingsStore};

use crate::Snippet;

/// The languages of one group of templates, the first of which names the group.
pub const BUNDLED_GROUPS: &[(&str, &[&str])] = &[
    ("rust", &["rust"]),
    ("python", &["python"]),
    ("javascript", &["javascript", "typescript", "tsx"]),
    ("go", &["go"]),
    ("html", &["html"]),
];

/// Group, abbreviation, description, body.
const TEMPLATES: &[(&str, &str, &str, &str)] = &[
    ("rust", "main", "The entry point", "fn main() {\n\t$0\n}"),
    ("rust", "p", "Print a line", "println!(\"$1\");$0"),
    (
        "rust",
        "pd",
        "Print a value for debugging",
        "println!(\"{:?}\", $1);$0",
    ),
    (
        "rust",
        "tfn",
        "A test",
        "#[test]\nfn ${1:name}() {\n\t$0\n}",
    ),
    (
        "rust",
        "tmod",
        "A module of tests",
        "#[cfg(test)]\nmod tests {\n\tuse super::*;\n\n\t#[test]\n\tfn ${1:name}() {\n\t\t$0\n\t}\n}",
    ),
    (
        "rust",
        "for",
        "Loop over items",
        "for ${1:item} in ${2:items} {\n\t$0\n}",
    ),
    (
        "rust",
        "fori",
        "Loop over numbers",
        "for ${1:index} in 0..${2:count} {\n\t$0\n}",
    ),
    (
        "rust",
        "while",
        "Loop while true",
        "while ${1:condition} {\n\t$0\n}",
    ),
    ("rust", "if", "A condition", "if ${1:condition} {\n\t$0\n}"),
    (
        "rust",
        "match",
        "Match a value",
        "match ${1:value} {\n\t${2:pattern} => $0,\n}",
    ),
    ("rust", "st", "A struct", "struct ${1:Name} {\n\t$0\n}"),
    (
        "rust",
        "impl",
        "An implementation",
        "impl ${1:Name} {\n\t$0\n}",
    ),
    (
        "python",
        "main",
        "Run when the file is started",
        "if __name__ == \"__main__\":\n\t${0:main()}",
    ),
    ("python", "p", "Print a line", "print($1)$0"),
    (
        "python",
        "for",
        "Loop over items",
        "for ${1:item} in ${2:items}:\n\t$0",
    ),
    (
        "python",
        "fori",
        "Loop over numbers",
        "for ${1:index} in range(${2:count}):\n\t$0",
    ),
    (
        "python",
        "while",
        "Loop while true",
        "while ${1:condition}:\n\t$0",
    ),
    ("python", "if", "A condition", "if ${1:condition}:\n\t$0"),
    ("python", "def", "A function", "def ${1:name}($2):\n\t$0"),
    (
        "python",
        "class",
        "A class",
        "class ${1:Name}:\n\tdef __init__(self$2):\n\t\t$0",
    ),
    (
        "python",
        "try",
        "Handle an error",
        "try:\n\t$1\nexcept ${2:Exception} as ${3:error}:\n\t${0:raise}",
    ),
    ("python", "test", "A test", "def test_${1:name}():\n\t$0"),
    (
        "javascript",
        "log",
        "Print to the console",
        "console.log($1);$0",
    ),
    (
        "javascript",
        "fori",
        "Loop over numbers",
        "for (let ${1:index} = 0; $1 < ${2:count}; $1++) {\n\t$0\n}",
    ),
    (
        "javascript",
        "forof",
        "Loop over items",
        "for (const ${1:item} of ${2:items}) {\n\t$0\n}",
    ),
    (
        "javascript",
        "forin",
        "Loop over keys",
        "for (const ${1:key} in ${2:object}) {\n\t$0\n}",
    ),
    (
        "javascript",
        "while",
        "Loop while true",
        "while (${1:condition}) {\n\t$0\n}",
    ),
    (
        "javascript",
        "if",
        "A condition",
        "if (${1:condition}) {\n\t$0\n}",
    ),
    (
        "javascript",
        "fun",
        "A function",
        "function ${1:name}($2) {\n\t$0\n}",
    ),
    (
        "javascript",
        "afn",
        "An arrow function",
        "($1) => {\n\t$0\n}",
    ),
    (
        "javascript",
        "try",
        "Handle an error",
        "try {\n\t$1\n} catch (${2:error}) {\n\t$0\n}",
    ),
    (
        "javascript",
        "test",
        "A test",
        "test('${1:name}', () => {\n\t$0\n});",
    ),
    ("go", "main", "The entry point", "func main() {\n\t$0\n}"),
    ("go", "p", "Print a line", "fmt.Println($1)$0"),
    (
        "go",
        "pf",
        "Print with a format",
        "fmt.Printf(\"${1:%v}\\\\n\", $2)$0",
    ),
    (
        "go",
        "for",
        "Loop while true",
        "for ${1:condition} {\n\t$0\n}",
    ),
    (
        "go",
        "fori",
        "Loop over numbers",
        "for ${1:index} := 0; $1 < ${2:count}; $1++ {\n\t$0\n}",
    ),
    (
        "go",
        "forr",
        "Loop over items",
        "for ${1:_}, ${2:value} := range ${3:items} {\n\t$0\n}",
    ),
    (
        "go",
        "err",
        "Return an error",
        "if err != nil {\n\t${0:return err}\n}",
    ),
    (
        "go",
        "test",
        "A test",
        "func Test${1:Name}(t *testing.T) {\n\t$0\n}",
    ),
    (
        "html",
        "html5",
        "A page",
        "<!DOCTYPE html>\n<html lang=\"${1:en}\">\n<head>\n\t<meta charset=\"utf-8\">\n\t<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\t<title>${2:Title}</title>\n</head>\n<body>\n\t$0\n</body>\n</html>",
    ),
    ("html", "a", "A link", "<a href=\"$1\">$0</a>"),
    ("html", "img", "A picture", "<img src=\"$1\" alt=\"$2\">$0"),
    ("html", "ul", "A list", "<ul>\n\t<li>$1</li>$0\n</ul>"),
    (
        "html",
        "table",
        "A table",
        "<table>\n\t<tr>\n\t\t<td>$1</td>\n\t</tr>$0\n</table>",
    ),
    (
        "html",
        "script",
        "A script",
        "<script src=\"$1\"></script>$0",
    ),
    (
        "html",
        "link",
        "A style sheet",
        "<link rel=\"stylesheet\" href=\"$1\">$0",
    ),
];

#[derive(Clone, Debug, RegisterSetting)]
pub struct LiveTemplateSettings {
    pub bundled: bool,
    pub disabled: Vec<String>,
    pub postfix_completion: bool,
}

impl Settings for LiveTemplateSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let templates = content.live_templates.clone().unwrap_or_default();
        Self {
            bundled: templates.bundled.unwrap_or(true),
            disabled: templates.disabled.unwrap_or_default(),
            postfix_completion: templates.postfix_completion.unwrap_or(true),
        }
    }
}

struct Bundled;

impl Global for Bundled {}

/// Offers the bundled templates. Tests that count snippets do without them.
pub fn init(cx: &mut App) {
    cx.set_global(Bundled);
}

/// How the settings name a bundled template.
pub fn template_id(group: &str, abbreviation: &str) -> String {
    format!("{group}/{abbreviation}")
}

/// The bundled templates of a group, whatever the settings say.
pub fn bundled_templates(group: &str) -> Vec<Snippet> {
    TEMPLATES
        .iter()
        .filter(|(template_group, ..)| *template_group == group)
        .map(|(_, abbreviation, description, body)| Snippet {
            prefix: vec![abbreviation.to_string()],
            body: body.to_string(),
            description: Some(description.to_string()),
            name: description.to_string(),
        })
        .collect()
}

/// The bundled templates to offer for a language, besides the ones in `own`.
pub(crate) fn offered(language: Option<&str>, own: &[Arc<Snippet>], cx: &App) -> Vec<Arc<Snippet>> {
    let Some(language) = language else {
        return Vec::new();
    };
    if !cx.has_global::<Bundled>() || !cx.has_global::<SettingsStore>() {
        return Vec::new();
    }
    let settings = LiveTemplateSettings::get_global(cx);
    if !settings.bundled {
        return Vec::new();
    }
    let Some((group, _)) = BUNDLED_GROUPS
        .iter()
        .find(|(_, languages)| languages.contains(&language))
    else {
        return Vec::new();
    };
    bundled_templates(group)
        .into_iter()
        .filter(|template| {
            template.prefix.iter().all(|abbreviation| {
                !settings
                    .disabled
                    .contains(&template_id(group, abbreviation))
                    && !own
                        .iter()
                        .any(|snippet| snippet.prefix.contains(abbreviation))
            })
        })
        .map(Arc::new)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_body_is_a_snippet() {
        let mut count = 0;
        for (group, _) in BUNDLED_GROUPS {
            for template in bundled_templates(group) {
                snippet::Snippet::parse(&template.body).expect("a snippet");
                count += 1;
            }
        }
        assert_eq!(count, TEMPLATES.len());
    }

    #[test]
    fn leading_tabs_become_the_indentation_of_the_language() {
        let template = Snippet {
            prefix: vec!["x".into()],
            body: "a {\n\t\tb\t$0\n}".into(),
            description: None,
            name: "x".into(),
        };
        assert_eq!(template.indented_body(false, 2), "a {\n    b\t$0\n}");
        assert_eq!(template.indented_body(true, 2), "a {\n\t\tb\t$0\n}");
    }
}
