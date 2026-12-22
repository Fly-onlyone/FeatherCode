//! `modules.xml`, module files (`.iml`), `misc.xml`, `vcs.xml` and JetBrains' `jdk.table.xml`.
//! URLs and paths are returned as written, macros included; see [`crate::paths`].

use crate::document::{ElementPath, IdeaDocument, NewElement, element_children, find_component};
use anyhow::{Context as _, Result};
use roxmltree::Node;

const MODULE_ROOT_MANAGER: &str = "NewModuleRootManager";
const PROJECT_ROOT_MANAGER: &str = "ProjectRootManager";
const VCS_MAPPINGS: &str = "VcsDirectoryMappings";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleReference {
    pub file_url: Option<String>,
    pub file_path: Option<String>,
    pub group: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    pub module_type: Option<String>,
    pub content_roots: Vec<ContentRoot>,
    pub sdk: Option<ModuleSdk>,
    /// The types of the order entries that are neither the SDK nor the module's own sources.
    pub other_order_entries: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentRoot {
    pub url: String,
    pub source_folders: Vec<SourceFolder>,
    pub excluded_folders: Vec<String>,
    pub excluded_patterns: Vec<String>,
    pub unknown_elements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFolder {
    pub url: String,
    pub kind: SourceFolderKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceFolderKind {
    Source,
    Test,
    Resource,
    TestResource,
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleSdk {
    Inherited,
    Named {
        name: String,
        sdk_type: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSdk {
    pub name: Option<String>,
    pub sdk_type: Option<String>,
    pub language_level: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VcsMapping {
    /// Empty stands for the whole project.
    pub directory: String,
    pub vcs: Vcs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Vcs {
    None,
    Git,
    Mercurial,
    Subversion,
    Perforce,
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jdk {
    pub name: Option<String>,
    pub sdk_type: Option<String>,
    pub version: Option<String>,
    pub home_path: Option<String>,
}

impl Vcs {
    pub fn from_name(name: &str) -> Self {
        match name {
            "" => Self::None,
            "Git" => Self::Git,
            "hg4idea" => Self::Mercurial,
            "svn" => Self::Subversion,
            "Perforce" => Self::Perforce,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::None => "",
            Self::Git => "Git",
            Self::Mercurial => "hg4idea",
            Self::Subversion => "svn",
            Self::Perforce => "Perforce",
            Self::Unknown(name) => name,
        }
    }
}

pub fn modules(document: &IdeaDocument) -> Result<Vec<ModuleReference>> {
    let tree = document.tree()?;
    let Some(manager) = find_component(tree.root_element(), "ProjectModuleManager") else {
        return Ok(Vec::new());
    };
    Ok(element_children(manager)
        .filter(|child| child.has_tag_name("modules"))
        .flat_map(element_children)
        .filter(|child| child.has_tag_name("module"))
        .map(|module| ModuleReference {
            file_url: owned_attribute(module, "fileurl"),
            file_path: owned_attribute(module, "filepath"),
            group: owned_attribute(module, "group"),
        })
        .collect())
}

pub fn module(document: &IdeaDocument) -> Result<Module> {
    let tree = document.tree()?;
    let root = tree.root_element();
    let mut module = Module {
        module_type: owned_attribute(root, "type"),
        ..Module::default()
    };
    let Some(manager) = find_component(root, MODULE_ROOT_MANAGER) else {
        return Ok(module);
    };
    for child in element_children(manager) {
        if child.has_tag_name("content") {
            module.content_roots.push(content_root(child));
        } else if child.has_tag_name("orderEntry") {
            match child.attribute("type").unwrap_or("") {
                "inheritedJdk" => module.sdk = Some(ModuleSdk::Inherited),
                "jdk" => {
                    module.sdk = Some(ModuleSdk::Named {
                        name: child.attribute("jdkName").unwrap_or("").to_string(),
                        sdk_type: owned_attribute(child, "jdkType"),
                    });
                }
                "sourceFolder" => {}
                other => module.other_order_entries.push(other.to_string()),
            }
        }
    }
    Ok(module)
}

pub fn add_content_root(document: &mut IdeaDocument, url: &str) -> Result<()> {
    let manager = module_root_manager(document)?;
    let index = {
        let tree = document.tree()?;
        let manager_node = find_component(tree.root_element(), MODULE_ROOT_MANAGER)
            .context("the module has no root manager")?;
        if find_content_root(manager_node, url).is_some() {
            return Ok(());
        }
        // JetBrains writes the content roots sorted by URL, ahead of the order entries.
        element_children(manager_node)
            .position(|child| {
                child.has_tag_name("orderEntry")
                    || child.has_tag_name("content")
                        && child.attribute("url").is_some_and(|other| other > url)
            })
            .unwrap_or(usize::MAX)
    };
    document.insert_element(
        &manager,
        index,
        &NewElement::new("content").attribute("url", url),
    )?;
    Ok(())
}

pub fn remove_content_root(document: &mut IdeaDocument, url: &str) -> Result<()> {
    let Some(_) = document.component(MODULE_ROOT_MANAGER)? else {
        return Ok(());
    };
    let path = {
        let tree = document.tree()?;
        find_component(tree.root_element(), MODULE_ROOT_MANAGER)
            .and_then(|manager| find_content_root(manager, url))
            .map(ElementPath::of)
    };
    match path {
        Some(path) => document.remove_element(&path),
        None => Ok(()),
    }
}

/// Adds the content root too when the module does not have it yet.
pub fn add_excluded_folder(
    document: &mut IdeaDocument,
    content_url: &str,
    folder_url: &str,
) -> Result<()> {
    add_content_root(document, content_url)?;
    let (content, index) = {
        let tree = document.tree()?;
        let content = find_component(tree.root_element(), MODULE_ROOT_MANAGER)
            .and_then(|manager| find_content_root(manager, content_url))
            .context("the content root is missing")?;
        if content_root(content)
            .excluded_folders
            .iter()
            .any(|url| url == folder_url)
        {
            return Ok(());
        }
        let index = element_children(content)
            .position(|child| child.has_tag_name("excludePattern"))
            .unwrap_or(usize::MAX);
        (ElementPath::of(content), index)
    };
    document.insert_element(
        &content,
        index,
        &NewElement::new("excludeFolder").attribute("url", folder_url),
    )?;
    Ok(())
}

pub fn remove_excluded_folder(document: &mut IdeaDocument, folder_url: &str) -> Result<()> {
    let Some(_) = document.component(MODULE_ROOT_MANAGER)? else {
        return Ok(());
    };
    let paths: Vec<ElementPath> = {
        let tree = document.tree()?;
        find_component(tree.root_element(), MODULE_ROOT_MANAGER)
            .into_iter()
            .flat_map(element_children)
            .filter(|child| child.has_tag_name("content"))
            .flat_map(element_children)
            .filter(|child| {
                child.has_tag_name("excludeFolder") && child.attribute("url") == Some(folder_url)
            })
            .map(ElementPath::of)
            .collect()
    };
    document.remove_elements(&paths)
}

pub fn project_sdk(document: &IdeaDocument) -> Result<Option<ProjectSdk>> {
    let tree = document.tree()?;
    Ok(
        find_component(tree.root_element(), PROJECT_ROOT_MANAGER).map(|manager| ProjectSdk {
            name: owned_attribute(manager, "project-jdk-name"),
            sdk_type: owned_attribute(manager, "project-jdk-type"),
            language_level: owned_attribute(manager, "languageLevel"),
        }),
    )
}

/// `sdk` is the name and the type, as in `jdk.table.xml`.
pub fn set_project_sdk(document: &mut IdeaDocument, sdk: Option<(&str, &str)>) -> Result<()> {
    let existing = document.component(PROJECT_ROOT_MANAGER)?;
    match (sdk, existing) {
        (Some((name, sdk_type)), existing) => {
            let manager = match existing {
                Some(manager) => manager,
                None => {
                    let manager = document.find_or_create_component(PROJECT_ROOT_MANAGER)?;
                    document.set_attribute(&manager, "version", "2")?;
                    manager
                }
            };
            document.set_attribute(&manager, "project-jdk-name", name)?;
            document.set_attribute(&manager, "project-jdk-type", sdk_type)
        }
        (None, Some(manager)) => {
            document.remove_attribute(&manager, "project-jdk-name")?;
            document.remove_attribute(&manager, "project-jdk-type")
        }
        (None, None) => Ok(()),
    }
}

pub fn vcs_mappings(document: &IdeaDocument) -> Result<Vec<VcsMapping>> {
    let tree = document.tree()?;
    let Some(component) = find_component(tree.root_element(), VCS_MAPPINGS) else {
        return Ok(Vec::new());
    };
    Ok(mapping_elements(component)
        .map(|mapping| VcsMapping {
            directory: mapping.attribute("directory").unwrap_or("").to_string(),
            vcs: Vcs::from_name(mapping.attribute("vcs").unwrap_or("")),
        })
        .collect())
}

/// Elements of directories that stay are kept, with whatever settings JetBrains put inside them.
pub fn set_vcs_mappings(document: &mut IdeaDocument, mappings: &[VcsMapping]) -> Result<()> {
    let component = match document.component(VCS_MAPPINGS)? {
        Some(component) => component,
        None if mappings.is_empty() => return Ok(()),
        None => document.find_or_create_component(VCS_MAPPINGS)?,
    };

    let mut wanted: Vec<&VcsMapping> = mappings.iter().collect();
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    {
        let tree = document.tree()?;
        let component_node = find_component(tree.root_element(), VCS_MAPPINGS)
            .context("the version control mappings are missing")?;
        for element in mapping_elements(component_node) {
            let directory = element.attribute("directory").unwrap_or("");
            let vcs = element.attribute("vcs").unwrap_or("");
            let index = wanted
                .iter()
                .position(|mapping| mapping.directory == directory && mapping.vcs.name() == vcs)
                .or_else(|| {
                    wanted
                        .iter()
                        .position(|mapping| mapping.directory == directory)
                });
            match index {
                Some(index) => {
                    let mapping = wanted.remove(index);
                    if mapping.vcs.name() != vcs {
                        changed.push((ElementPath::of(element), mapping.vcs.name()));
                    }
                }
                None => removed.push(ElementPath::of(element)),
            }
        }
    }

    // Attribute changes move no element, so the paths to remove stay right.
    for (path, vcs) in changed {
        document.set_attribute(&path, "vcs", vcs)?;
    }
    document.remove_elements(&removed)?;
    for mapping in wanted {
        document.add_element(
            &component,
            &NewElement::new("mapping")
                .attribute("directory", mapping.directory.as_str())
                .attribute("vcs", mapping.vcs.name()),
        )?;
    }
    Ok(())
}

/// The SDKs that a JetBrains IDE knows, from its `jdk.table.xml`.
pub fn jdks(document: &IdeaDocument) -> Result<Vec<Jdk>> {
    let tree = document.tree()?;
    let Some(table) = find_component(tree.root_element(), "ProjectJdkTable") else {
        return Ok(Vec::new());
    };
    Ok(element_children(table)
        .filter(|child| child.has_tag_name("jdk"))
        .map(|jdk| {
            let value = |name: &str| {
                element_children(jdk)
                    .find(|child| child.tag_name().name() == name)
                    .and_then(|child| owned_attribute(child, "value"))
            };
            Jdk {
                name: value("name"),
                sdk_type: value("type"),
                version: value("version"),
                home_path: value("homePath"),
            }
        })
        .collect())
}

fn owned_attribute(node: Node, name: &str) -> Option<String> {
    node.attribute(name).map(str::to_string)
}

fn content_root(content: Node) -> ContentRoot {
    let mut root = ContentRoot {
        url: content.attribute("url").unwrap_or("").to_string(),
        ..ContentRoot::default()
    };
    for child in element_children(content) {
        let url = child.attribute("url").unwrap_or("").to_string();
        match child.tag_name().name() {
            "sourceFolder" => root.source_folders.push(SourceFolder {
                url,
                kind: source_folder_kind(child),
            }),
            "excludeFolder" => root.excluded_folders.push(url),
            "excludePattern" => root
                .excluded_patterns
                .push(child.attribute("pattern").unwrap_or("").to_string()),
            other => root.unknown_elements.push(other.to_string()),
        }
    }
    root
}

/// JetBrains leaves `type` out for Java sources and tests, which `isTestSource` then tells apart.
fn source_folder_kind(folder: Node) -> SourceFolderKind {
    match (folder.attribute("type"), folder.attribute("isTestSource")) {
        (Some("java-source" | "kotlin-source"), _) => SourceFolderKind::Source,
        (Some("java-test" | "kotlin-test"), _) => SourceFolderKind::Test,
        (Some("java-resource" | "kotlin-resource"), _) => SourceFolderKind::Resource,
        (Some("java-test-resource" | "kotlin-test-resource"), _) => SourceFolderKind::TestResource,
        (Some(other), _) => SourceFolderKind::Unknown(other.to_string()),
        (None, Some(is_test)) if is_test.eq_ignore_ascii_case("true") => SourceFolderKind::Test,
        (None, _) => SourceFolderKind::Source,
    }
}

fn find_content_root<'a, 'input>(manager: Node<'a, 'input>, url: &str) -> Option<Node<'a, 'input>> {
    element_children(manager)
        .find(|child| child.has_tag_name("content") && child.attribute("url") == Some(url))
}

/// A new root manager gets the two order entries that every JetBrains module has.
fn module_root_manager(document: &mut IdeaDocument) -> Result<ElementPath> {
    if let Some(manager) = document.component(MODULE_ROOT_MANAGER)? {
        return Ok(manager);
    }
    let manager = document.find_or_create_component(MODULE_ROOT_MANAGER)?;
    document.add_element(
        &manager,
        &NewElement::new("orderEntry").attribute("type", "inheritedJdk"),
    )?;
    document.add_element(
        &manager,
        &NewElement::new("orderEntry")
            .attribute("type", "sourceFolder")
            .attribute("forTests", "false"),
    )?;
    Ok(manager)
}

fn mapping_elements<'a, 'input>(
    component: Node<'a, 'input>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    element_children(component).filter(|child| child.has_tag_name("mapping"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::test_support::assert_edit;

    const MODULE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<module type="PYTHON_MODULE" version="4">
  <component name="NewModuleRootManager">
    <content url="file://$MODULE_DIR$">
      <sourceFolder url="file://$MODULE_DIR$/src" isTestSource="false" />
      <sourceFolder url="file://$MODULE_DIR$/tests" isTestSource="true" />
      <sourceFolder url="file://$MODULE_DIR$/assets" type="java-resource" />
      <sourceFolder url="file://$MODULE_DIR$/fixtures" type="java-test-resource" />
      <sourceFolder url="file://$MODULE_DIR$/new" type="future-root" />
      <excludeFolder url="file://$MODULE_DIR$/.venv" />
      <excludePattern pattern="*.log" />
      <futureElement />
    </content>
    <orderEntry type="jdk" jdkName="Python 3.12" jdkType="Python SDK" />
    <orderEntry type="sourceFolder" forTests="false" />
    <orderEntry type="library" name="requests" level="project" />
  </component>
</module>"#;

    const VCS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="VcsDirectoryMappings">
    <mapping directory="" vcs="Git" />
    <!-- vendored -->
    <mapping directory="$PROJECT_DIR$/vendor" vcs="hg4idea">
      <rootSettings class="Kept" />
    </mapping>
    <mapping directory="$PROJECT_DIR$/old" vcs="Fossil" />
  </component>
</project>"#;

    const MISC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="Black">
    <option name="sdkName" value="Python 3.12" />
  </component>
  <component name="ProjectRootManager" version="2" languageLevel="JDK_21" project-jdk-name="21" project-jdk-type="JavaSDK">
    <output url="file://$PROJECT_DIR$/out" />
  </component>
</project>"#;

    fn mapping(directory: &str, vcs: Vcs) -> VcsMapping {
        VcsMapping {
            directory: directory.to_string(),
            vcs,
        }
    }

    #[test]
    fn the_module_list_is_read() -> Result<()> {
        let document = IdeaDocument::parse(
            r#"<project version="4">
  <component name="ProjectModuleManager">
    <modules>
      <module fileurl="file://$PROJECT_DIR$/.idea/a.iml" filepath="$PROJECT_DIR$/.idea/a.iml" />
      <module fileurl="file://$PROJECT_DIR$/b/b.iml" filepath="$PROJECT_DIR$/b/b.iml" group="tools" />
    </modules>
  </component>
</project>"#,
        )?;
        let modules = modules(&document)?;
        assert_eq!(modules.len(), 2);
        assert_eq!(
            modules.get(1).and_then(|module| module.group.as_deref()),
            Some("tools")
        );
        Ok(())
    }

    #[test]
    fn a_module_is_read_with_what_is_unknown() -> Result<()> {
        let module = module(&IdeaDocument::parse(MODULE)?)?;
        assert_eq!(module.module_type.as_deref(), Some("PYTHON_MODULE"));
        assert_eq!(
            module.sdk,
            Some(ModuleSdk::Named {
                name: "Python 3.12".into(),
                sdk_type: Some("Python SDK".into()),
            })
        );
        assert_eq!(module.other_order_entries, ["library"]);
        let root = module.content_roots.first().context("no content root")?;
        assert_eq!(
            root.source_folders
                .iter()
                .map(|folder| folder.kind.clone())
                .collect::<Vec<_>>(),
            [
                SourceFolderKind::Source,
                SourceFolderKind::Test,
                SourceFolderKind::Resource,
                SourceFolderKind::TestResource,
                SourceFolderKind::Unknown("future-root".into()),
            ]
        );
        assert_eq!(root.excluded_folders, ["file://$MODULE_DIR$/.venv"]);
        assert_eq!(root.excluded_patterns, ["*.log"]);
        assert_eq!(root.unknown_elements, ["futureElement"]);
        Ok(())
    }

    #[test]
    fn source_folder_types_are_read_as_jetbrains_reads_them() -> Result<()> {
        for (attributes, kind) in [
            ("", SourceFolderKind::Source),
            (r#"isTestSource="TRUE""#, SourceFolderKind::Test),
            (r#"isTestSource="other""#, SourceFolderKind::Source),
            (r#"type="java-source""#, SourceFolderKind::Source),
            (r#"type="java-test""#, SourceFolderKind::Test),
            (r#"type="java-resource""#, SourceFolderKind::Resource),
            (
                r#"type="java-test-resource""#,
                SourceFolderKind::TestResource,
            ),
            (r#"type="kotlin-source""#, SourceFolderKind::Source),
            (r#"type="kotlin-test""#, SourceFolderKind::Test),
            (r#"type="kotlin-resource""#, SourceFolderKind::Resource),
            (
                r#"type="kotlin-test-resource""#,
                SourceFolderKind::TestResource,
            ),
        ] {
            let document = IdeaDocument::parse(format!(
                r#"<module><component name="NewModuleRootManager"><content url="file://a">
<sourceFolder url="file://a/b" {attributes} />
</content></component></module>"#
            ))?;
            let module = module(&document)?;
            let folder = module
                .content_roots
                .first()
                .and_then(|root| root.source_folders.first())
                .context("no source folder")?;
            assert_eq!(folder.kind, kind, "{attributes}");
        }
        Ok(())
    }

    #[test]
    fn excluded_folders_are_added_and_removed() {
        assert_edit(
            MODULE,
            &[(
                "      <excludePattern",
                "      <excludeFolder url=\"file://$MODULE_DIR$/target\" />\n      <excludePattern",
            )],
            |document| {
                add_excluded_folder(
                    document,
                    "file://$MODULE_DIR$",
                    "file://$MODULE_DIR$/target",
                )
            },
        );
        assert_edit(
            MODULE,
            &[(
                "      <excludeFolder url=\"file://$MODULE_DIR$/.venv\" />\n",
                "",
            )],
            |document| remove_excluded_folder(document, "file://$MODULE_DIR$/.venv"),
        );
        assert_edit(MODULE, &[], |document| {
            add_excluded_folder(document, "file://$MODULE_DIR$", "file://$MODULE_DIR$/.venv")?;
            remove_excluded_folder(document, "file://$MODULE_DIR$/none")?;
            add_content_root(document, "file://$MODULE_DIR$")?;
            remove_content_root(document, "file://$MODULE_DIR$/none")
        });
    }

    #[test]
    fn content_roots_are_added_and_removed() {
        assert_edit(
            MODULE,
            &[(
                "    <orderEntry type=\"jdk\"",
                "    <content url=\"file://$MODULE_DIR$/../shared\" />\n    <orderEntry type=\"jdk\"",
            )],
            |document| add_content_root(document, "file://$MODULE_DIR$/../shared"),
        );
        assert_edit(
            MODULE,
            &[(
                "    <content url=\"file://$MODULE_DIR$\">",
                "    <content url=\"file://$APPLICATION$\" />\n    <content url=\"file://$MODULE_DIR$\">",
            )],
            |document| add_content_root(document, "file://$APPLICATION$"),
        );
        assert_edit(
            "<module version=\"4\">\n  <component name=\"NewModuleRootManager\">\n    \
             <content url=\"file://a\">\n      <excludeFolder url=\"file://a/b\" />\n    \
             </content>\n  </component>\n</module>",
            &[(
                "    <content url=\"file://a\">\n      <excludeFolder url=\"file://a/b\" />\n    </content>\n",
                "",
            )],
            |document| remove_content_root(document, "file://a"),
        );
    }

    #[test]
    fn a_module_without_a_root_manager_gets_one() -> Result<()> {
        let mut document = IdeaDocument::create(
            &NewElement::new("module")
                .attribute("type", "WEB_MODULE")
                .attribute("version", "4"),
        )?;
        add_excluded_folder(
            &mut document,
            "file://$MODULE_DIR$",
            "file://$MODULE_DIR$/dist",
        )?;
        assert_eq!(
            document.text(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<module type="WEB_MODULE" version="4">
  <component name="NewModuleRootManager">
    <content url="file://$MODULE_DIR$">
      <excludeFolder url="file://$MODULE_DIR$/dist" />
    </content>
    <orderEntry type="inheritedJdk" />
    <orderEntry type="sourceFolder" forTests="false" />
  </component>
</module>"#
        );
        assert_eq!(module(&document)?.sdk, Some(ModuleSdk::Inherited));
        Ok(())
    }

    #[test]
    fn the_project_sdk_is_read_and_set() -> Result<()> {
        assert_eq!(
            project_sdk(&IdeaDocument::parse(MISC)?)?,
            Some(ProjectSdk {
                name: Some("21".into()),
                sdk_type: Some("JavaSDK".into()),
                language_level: Some("JDK_21".into()),
            })
        );
        assert_edit(
            MISC,
            &[(
                "project-jdk-name=\"21\" project-jdk-type=\"JavaSDK\"",
                "project-jdk-name=\"Python &quot;3&quot;\" project-jdk-type=\"Python SDK\"",
            )],
            |document| set_project_sdk(document, Some(("Python \"3\"", "Python SDK"))),
        );
        assert_edit(MISC, &[], |document| {
            set_project_sdk(document, Some(("21", "JavaSDK")))
        });
        assert_edit(
            MISC,
            &[(" project-jdk-name=\"21\" project-jdk-type=\"JavaSDK\"", "")],
            |document| set_project_sdk(document, None),
        );
        assert_edit(
            "<project version=\"4\">\n  <component name=\"Black\" />\n</project>",
            &[(
                "<component name=\"Black\" />",
                "<component name=\"Black\" />\n  <component name=\"ProjectRootManager\" \
                 version=\"2\" project-jdk-name=\"21\" project-jdk-type=\"JavaSDK\" />",
            )],
            |document| set_project_sdk(document, Some(("21", "JavaSDK"))),
        );
        Ok(())
    }

    #[test]
    fn version_control_mappings_are_read() -> Result<()> {
        assert_eq!(
            vcs_mappings(&IdeaDocument::parse(VCS)?)?,
            [
                mapping("", Vcs::Git),
                mapping("$PROJECT_DIR$/vendor", Vcs::Mercurial),
                mapping("$PROJECT_DIR$/old", Vcs::Unknown("Fossil".into())),
            ]
        );
        Ok(())
    }

    #[test]
    fn version_control_mappings_are_changed_one_by_one() {
        assert_edit(VCS, &[], |document| {
            let mappings = vcs_mappings(document)?;
            set_vcs_mappings(document, &mappings)
        });
        assert_edit(
            VCS,
            &[
                ("vcs=\"hg4idea\"", "vcs=\"Git\""),
                (
                    "    <mapping directory=\"$PROJECT_DIR$/old\" vcs=\"Fossil\" />\n",
                    "    <mapping directory=\"$PROJECT_DIR$/a&amp;b\" vcs=\"Git\" />\n",
                ),
            ],
            |document| {
                set_vcs_mappings(
                    document,
                    &[
                        mapping("", Vcs::Git),
                        mapping("$PROJECT_DIR$/vendor", Vcs::Git),
                        mapping("$PROJECT_DIR$/a&b", Vcs::Git),
                    ],
                )
            },
        );
    }

    #[test]
    fn version_control_mappings_go_into_a_new_file() -> Result<()> {
        let mut document = IdeaDocument::new_project()?;
        set_vcs_mappings(&mut document, &[])?;
        assert_eq!(document, IdeaDocument::new_project()?);
        set_vcs_mappings(&mut document, &[mapping("", Vcs::Git)])?;
        assert_eq!(
            document.text(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="VcsDirectoryMappings">
    <mapping directory="" vcs="Git" />
  </component>
</project>"#
        );
        Ok(())
    }

    #[test]
    fn the_sdk_table_is_read() -> Result<()> {
        let document = IdeaDocument::parse(
            r#"<application>
  <component name="ProjectJdkTable">
    <jdk version="2">
      <name value="Python 3.12" />
      <type value="Python SDK" />
      <version value="Python 3.12.1" />
      <homePath value="$USER_HOME$/venv/Scripts/python.exe" />
      <roots />
    </jdk>
    <jdk version="2">
      <name value="incomplete" />
    </jdk>
  </component>
</application>"#,
        )?;
        let jdks = jdks(&document)?;
        assert_eq!(
            jdks.first(),
            Some(&Jdk {
                name: Some("Python 3.12".into()),
                sdk_type: Some("Python SDK".into()),
                version: Some("Python 3.12.1".into()),
                home_path: Some("$USER_HOME$/venv/Scripts/python.exe".into()),
            })
        );
        assert_eq!(jdks.len(), 2);
        Ok(())
    }
}
