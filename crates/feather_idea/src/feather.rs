//! `.idea/feather.xml`: Feather's own project data, as JSON text inside components.

use crate::document::{IdeaDocument, TextForm, element_text, find_component};
use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatherComponent {
    Settings,
    Tasks,
    Debug,
}

impl FeatherComponent {
    pub fn name(self) -> &'static str {
        match self {
            Self::Settings => "FeatherSettings",
            Self::Tasks => "FeatherTasks",
            Self::Debug => "FeatherDebug",
        }
    }
}

/// The JSON text without the white space around it, or `None` when there is none.
pub fn json(document: &IdeaDocument, component: FeatherComponent) -> Result<Option<String>> {
    let tree = document.tree()?;
    Ok(find_component(tree.root_element(), component.name())
        .map(|element| element_text(element).trim().to_string())
        .filter(|text| !text.is_empty()))
}

/// For a project without `feather.xml`, start from [`IdeaDocument::new_project`].
pub fn set_json(
    document: &mut IdeaDocument,
    component: FeatherComponent,
    text: &str,
) -> Result<()> {
    let text = text.trim().replace("\r\n", "\n");
    if json(document, component)?.unwrap_or_default() == text {
        return Ok(());
    }
    let path = document.find_or_create_component(component.name())?;
    document.set_text(&path, &text, TextForm::CharacterData)
}

/// Where a position of the text that [`json`] gives is in the file.
pub fn json_position(
    document: &IdeaDocument,
    component: FeatherComponent,
    offset: usize,
) -> Result<Option<usize>> {
    document
        .component(component.name())?
        .map(|path| document.text_position(&path, offset))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::test_support::assert_edit;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="FeatherSettings"><![CDATA[{
  "tab_size": 2
}]]></component>
  <component name="FeatherTasks">[&quot;a&quot;]</component>
</project>"#;

    #[test]
    fn json_is_read_from_either_form() -> Result<()> {
        let document = IdeaDocument::parse(SAMPLE.replace('\n', "\r\n"))?;
        assert_eq!(
            json(&document, FeatherComponent::Settings)?.as_deref(),
            Some("{\n  \"tab_size\": 2\n}")
        );
        assert_eq!(
            json(&document, FeatherComponent::Tasks)?.as_deref(),
            Some("[\"a\"]")
        );
        assert_eq!(json(&document, FeatherComponent::Debug)?, None);
        Ok(())
    }

    #[test]
    fn json_is_written_in_the_form_it_had() {
        assert_edit(SAMPLE, &[], |document| {
            set_json(
                document,
                FeatherComponent::Settings,
                "{\r\n  \"tab_size\": 2\r\n}\r\n",
            )?;
            set_json(document, FeatherComponent::Tasks, "[\"a\"]")?;
            set_json(document, FeatherComponent::Debug, "")
        });
        assert_edit(
            SAMPLE,
            &[("\"tab_size\": 2", "\"tab_size\": 8,\n  \"é\": \"<&>\"")],
            |document| {
                set_json(
                    document,
                    FeatherComponent::Settings,
                    "{\n  \"tab_size\": 8,\n  \"é\": \"<&>\"\n}",
                )
            },
        );
        assert_edit(
            SAMPLE,
            &[("[&quot;a&quot;]", "[&quot;&lt;&quot;]")],
            |document| set_json(document, FeatherComponent::Tasks, "[\"<\"]"),
        );
        assert_edit(
            SAMPLE,
            &[(
                "  <component name=\"FeatherSettings\">",
                "  <component name=\"FeatherDebug\"><![CDATA[[]]]></component>\n  \
                 <component name=\"FeatherSettings\">",
            )],
            |document| set_json(document, FeatherComponent::Debug, "[]"),
        );
    }

    #[test]
    fn the_end_of_a_section_inside_json_is_split() -> Result<()> {
        let value = r#"["a]]>b","]]]>",[["]]>]]>"]]]"#;
        let mut document = IdeaDocument::new_project()?;
        set_json(&mut document, FeatherComponent::Settings, value)?;
        assert!(document.text().contains(
            r#"<![CDATA[["a]]]]><![CDATA[>b","]]]]]><![CDATA[>",[["]]]]><![CDATA[>]]]]><![CDATA[>"]]]]]>"#
        ));
        assert_eq!(
            json(&document, FeatherComponent::Settings)?.as_deref(),
            Some(value)
        );

        let written = document.text().to_string();
        set_json(&mut document, FeatherComponent::Settings, value)?;
        assert_eq!(document.text(), written);
        set_json(&mut document, FeatherComponent::Settings, "[]")?;
        assert!(document.text().contains("<![CDATA[[]]]>"));
        Ok(())
    }

    #[test]
    fn a_position_of_the_json_is_found_in_the_file() -> Result<()> {
        let samples = [
            SAMPLE.to_string(),
            SAMPLE.replace('\n', "\r\n"),
            SAMPLE.replace("<![CDATA[{", "\n    <![CDATA[ \n{"),
        ];
        for sample in samples {
            let document = IdeaDocument::parse(sample)?;
            for (component, target, expected) in [
                (FeatherComponent::Settings, "{", "{"),
                (FeatherComponent::Settings, "2", "2"),
                (FeatherComponent::Tasks, "a", "a&quot;]"),
            ] {
                let text = json(&document, component)?.unwrap_or_default();
                let offset = text.find(target).unwrap();
                let position = json_position(&document, component, offset)?.unwrap();
                let rest = document.text().get(position..).unwrap();
                assert!(rest.starts_with(expected), "{target}: {rest}");
            }
        }

        let mut document = IdeaDocument::parse(SAMPLE)?;
        assert_eq!(json_position(&document, FeatherComponent::Debug, 0)?, None);
        let value = r#"["]]>", "b"]"#;
        set_json(&mut document, FeatherComponent::Debug, value)?;
        let offset = value.find('b').unwrap();
        let position = json_position(&document, FeatherComponent::Debug, offset)?.unwrap();
        let rest = document.text().get(position..).unwrap();
        assert!(rest.starts_with(r#"b"]"#), "{rest}");
        Ok(())
    }

    #[test]
    fn json_goes_into_a_new_file() -> Result<()> {
        let mut document = IdeaDocument::new_project()?;
        set_json(&mut document, FeatherComponent::Settings, "{}\n")?;
        assert_eq!(
            document.text(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="FeatherSettings"><![CDATA[{}]]></component>
</project>"#
        );
        Ok(())
    }
}
