//! `codeStyles/codeStyleConfig.xml` and the scheme in `codeStyles/Project.xml`. Read only.
//!
//! JetBrains writes only what differs from its defaults, and it does not fill the gaps of one set of
//! indent options from another: a language with a code style of its own uses `indentOptions` of its
//! `codeStyleSettings` over that language's defaults. Only other files use the options of their file
//! type (`ADDITIONAL_INDENT_OPTIONS`), and after those the scheme's `OTHER_INDENT_OPTIONS`.

use crate::document::{IdeaDocument, element_children};
use anyhow::Result;
use roxmltree::Node;
use std::str::FromStr;

/// A value that JetBrains wrote, kept as text when it is not of the expected kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting<T> {
    Known(T),
    Unknown(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndentOptions {
    pub indent_size: Option<Setting<u32>>,
    pub continuation_indent_size: Option<Setting<u32>>,
    pub tab_size: Option<Setting<u32>>,
    pub use_tab_character: Option<Setting<bool>>,
    pub smart_tabs: Option<Setting<bool>>,
    pub other_options: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanguageCodeStyle {
    pub language: String,
    /// The scheme's right margin applies when there is none here.
    pub right_margin: Option<Setting<u32>>,
    pub indent_options: Option<IndentOptions>,
    pub other_options: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeScheme {
    pub name: Option<String>,
    pub right_margin: Option<Setting<u32>>,
    /// `OTHER_INDENT_OPTIONS`.
    pub indent_options: Option<IndentOptions>,
    /// By file extension, from `ADDITIONAL_INDENT_OPTIONS`.
    pub file_type_indent_options: Vec<(String, IndentOptions)>,
    pub languages: Vec<LanguageCodeStyle>,
    pub other_options: Vec<(String, String)>,
    /// Names of the child elements that this reader does not interpret.
    pub unknown_elements: Vec<String>,
}

pub fn use_per_project_settings(document: &IdeaDocument) -> Result<Option<Setting<bool>>> {
    let tree = document.tree()?;
    Ok(tree
        .root_element()
        .descendants()
        .find(|node| {
            node.has_tag_name("option")
                && node.attribute("name") == Some("USE_PER_PROJECT_SETTINGS")
        })
        .map(|option| setting(option.attribute("value").unwrap_or(""))))
}

pub fn code_scheme(document: &IdeaDocument) -> Result<Option<CodeScheme>> {
    let tree = document.tree()?;
    let Some(element) = tree
        .root_element()
        .descendants()
        .find(|node| node.has_tag_name("code_scheme"))
    else {
        return Ok(None);
    };
    let mut scheme = CodeScheme {
        name: element.attribute("name").map(str::to_string),
        ..CodeScheme::default()
    };
    for child in element_children(element) {
        match (child.tag_name().name(), child.attribute("name")) {
            ("option", Some("RIGHT_MARGIN")) => {
                scheme.right_margin = Some(setting(child.attribute("value").unwrap_or("")));
            }
            ("option", Some("OTHER_INDENT_OPTIONS")) => {
                scheme.indent_options = element_children(child)
                    .find(|value| value.has_tag_name("value"))
                    .map(indent_options);
            }
            ("option", _) => scheme.other_options.push(name_and_value(child)),
            ("ADDITIONAL_INDENT_OPTIONS", _) => scheme.file_type_indent_options.push((
                child.attribute("fileType").unwrap_or("").to_string(),
                indent_options(child),
            )),
            ("codeStyleSettings", _) => scheme.languages.push(language_code_style(child)),
            (other, _) => scheme.unknown_elements.push(other.to_string()),
        }
    }
    Ok(Some(scheme))
}

fn language_code_style(element: Node) -> LanguageCodeStyle {
    let mut style = LanguageCodeStyle {
        language: element.attribute("language").unwrap_or("").to_string(),
        ..LanguageCodeStyle::default()
    };
    for child in element_children(element) {
        match (child.tag_name().name(), child.attribute("name")) {
            ("option", Some("RIGHT_MARGIN")) => {
                style.right_margin = Some(setting(child.attribute("value").unwrap_or("")));
            }
            ("indentOptions", _) => style.indent_options = Some(indent_options(child)),
            _ => style.other_options.push(name_and_value(child)),
        }
    }
    style
}

fn indent_options(element: Node) -> IndentOptions {
    let mut options = IndentOptions::default();
    for child in element_children(element) {
        let value = child.attribute("value").unwrap_or("");
        match child.attribute("name") {
            Some("INDENT_SIZE") => options.indent_size = Some(setting(value)),
            Some("CONTINUATION_INDENT_SIZE") => {
                options.continuation_indent_size = Some(setting(value))
            }
            Some("TAB_SIZE") => options.tab_size = Some(setting(value)),
            Some("USE_TAB_CHARACTER") => options.use_tab_character = Some(setting(value)),
            Some("SMART_TABS") => options.smart_tabs = Some(setting(value)),
            _ => options.other_options.push(name_and_value(child)),
        }
    }
    options
}

fn setting<T: FromStr>(value: &str) -> Setting<T> {
    match value.parse() {
        Ok(parsed) => Setting::Known(parsed),
        Err(_) => Setting::Unknown(value.to_string()),
    }
}

/// An element without a `name` attribute is listed under its tag.
fn name_and_value(element: Node) -> (String, String) {
    (
        element
            .attribute("name")
            .unwrap_or_else(|| element.tag_name().name())
            .to_string(),
        element.attribute("value").unwrap_or("").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    #[test]
    fn the_switch_for_project_settings_is_read() -> Result<()> {
        let document = IdeaDocument::parse(
            r#"<component name="ProjectCodeStyleConfiguration">
  <state>
    <option name="USE_PER_PROJECT_SETTINGS" value="true" />
  </state>
</component>"#,
        )?;
        assert_eq!(
            use_per_project_settings(&document)?,
            Some(Setting::Known(true))
        );
        assert_eq!(code_scheme(&document)?, None);
        Ok(())
    }

    #[test]
    fn a_scheme_is_read_with_what_is_unknown() -> Result<()> {
        let document = IdeaDocument::parse(
            r#"<component name="ProjectCodeStyleConfiguration">
  <code_scheme name="Project" version="173">
    <option name="RIGHT_MARGIN" value="100" />
    <option name="FUTURE" value="1" />
    <option name="OTHER_INDENT_OPTIONS">
      <value>
        <option name="INDENT_SIZE" value="3" />
      </value>
    </option>
    <JavaCodeStyleSettings />
    <indentOptions />
    <ADDITIONAL_INDENT_OPTIONS fileType="scala">
      <option name="INDENT_SIZE" value="6" />
    </ADDITIONAL_INDENT_OPTIONS>
    <codeStyleSettings language="JAVA">
      <option name="RIGHT_MARGIN" value="wide" />
      <option name="KEEP_LINE_BREAKS" value="false" />
      <indentOptions>
        <option name="INDENT_SIZE" value="2" />
        <option name="CONTINUATION_INDENT_SIZE" value="4" />
        <option name="TAB_SIZE" value="8" />
        <option name="USE_TAB_CHARACTER" value="true" />
        <option name="SMART_TABS" value="true" />
        <option name="LABEL_INDENT_SIZE" value="1" />
      </indentOptions>
    </codeStyleSettings>
  </code_scheme>
</component>"#,
        )?;
        let scheme = code_scheme(&document)?.context("no scheme")?;
        assert_eq!(scheme.name.as_deref(), Some("Project"));
        assert_eq!(scheme.right_margin, Some(Setting::Known(100)));
        assert_eq!(scheme.other_options, [("FUTURE".into(), "1".into())]);
        assert_eq!(
            scheme.unknown_elements,
            ["JavaCodeStyleSettings", "indentOptions"]
        );
        let scala = scheme
            .file_type_indent_options
            .first()
            .context("no file type")?;
        assert_eq!(scala.0, "scala");
        assert_eq!(scala.1.indent_size, Some(Setting::Known(6)));
        assert_eq!(
            scheme
                .indent_options
                .and_then(|options| options.indent_size),
            Some(Setting::Known(3))
        );
        let java = scheme.languages.first().context("no language")?;
        assert_eq!(java.language, "JAVA");
        assert_eq!(java.right_margin, Some(Setting::Unknown("wide".into())));
        assert_eq!(
            java.indent_options,
            Some(IndentOptions {
                indent_size: Some(Setting::Known(2)),
                continuation_indent_size: Some(Setting::Known(4)),
                tab_size: Some(Setting::Known(8)),
                use_tab_character: Some(Setting::Known(true)),
                smart_tabs: Some(Setting::Known(true)),
                other_options: vec![("LABEL_INDENT_SIZE".into(), "1".into())],
            })
        );
        Ok(())
    }
}
