//! The modules of a JetBrains project, by which the Commit window can group changed files.

use anyhow::Result;
use feather_idea::{
    IdeaDocument,
    paths::{PathMacros, module_directory_of},
    project::{module, modules},
};
use fs::Fs;
use std::path::Path;
use util::ResultExt as _;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    /// Absolute paths with forward slashes and without one at the end.
    pub folders: Vec<String>,
}

pub async fn read(fs: &dyn Fs, project_root: &Path, macros: &PathMacros) -> Result<Vec<Module>> {
    let file = project_root.join(".idea/modules.xml");
    if !fs.is_file(&file).await {
        return Ok(Vec::new());
    }
    let references = modules(&IdeaDocument::parse(fs.load(&file).await?)?)?;
    let mut result = Vec::new();
    for reference in references {
        let Some(path) = reference.file_path.map(|path| macros.expand(&path)) else {
            continue;
        };
        // One module file that cannot be read does not take the others away.
        if let Some(module) = read_module(fs, &path, macros).await.log_err() {
            result.push(module);
        }
    }
    result.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(result)
}

async fn read_module(fs: &dyn Fs, path: &str, macros: &PathMacros) -> Result<Module> {
    let document = IdeaDocument::parse(fs.load(Path::new(path)).await?)?;
    let macros = PathMacros {
        module_directory: module_directory_of(path),
        ..macros.clone()
    };
    let file_name = path.rsplit('/').next().unwrap_or(path);
    Ok(Module {
        name: file_name
            .strip_suffix(".iml")
            .unwrap_or(file_name)
            .to_string(),
        folders: module(&document)?
            .content_roots
            .into_iter()
            .filter_map(|root| macros.expand_url(&root.url))
            .map(|folder| folder.trim_end_matches('/').to_string())
            .collect(),
    })
}

/// The module with the innermost folder around the file, and that folder.
pub fn module_of<'a>(modules: &'a [Module], path: &str) -> Option<(&'a Module, &'a str)> {
    modules
        .iter()
        .flat_map(|module| {
            module
                .folders
                .iter()
                .map(move |folder| (module, folder.as_str()))
        })
        .filter(|(_, folder)| {
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|(_, folder)| folder.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use util::path;

    #[gpui::test]
    async fn modules_are_read_with_their_folders(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/work"),
            json!({
                ".idea": {
                    "modules.xml": r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="ProjectModuleManager">
    <modules>
      <module fileurl="file://$PROJECT_DIR$/server/server.iml" filepath="$PROJECT_DIR$/server/server.iml" />
      <module fileurl="file://$PROJECT_DIR$/.idea/work.iml" filepath="$PROJECT_DIR$/.idea/work.iml" />
      <module fileurl="file://$PROJECT_DIR$/gone.iml" filepath="$PROJECT_DIR$/gone.iml" />
    </modules>
  </component>
</project>"#,
                    "work.iml": r#"<module><component name="NewModuleRootManager"><content url="file://$MODULE_DIR$" /></component></module>"#,
                },
                "server": {
                    "server.iml": r#"<module><component name="NewModuleRootManager"><content url="file://$MODULE_DIR$" /></component></module>"#,
                },
            }),
        )
        .await;
        let root = Path::new(path!("/work"));
        let macros = PathMacros {
            project_directory: Some(path!("/work").to_string()),
            module_directory: None,
            user_home: None,
        };
        let modules = read(fs.as_ref(), root, &macros).await.unwrap();
        assert_eq!(
            modules
                .iter()
                .map(|module| module.name.as_str())
                .collect::<Vec<_>>(),
            ["server", "work"]
        );
        let folder = path!("/work").replace('\\', "/");
        let name_of = |path: &str| {
            module_of(&modules, &format!("{folder}/{path}")).map(|(module, _)| module.name.as_str())
        };
        assert_eq!(name_of("server/src/a.rs"), Some("server"));
        assert_eq!(name_of("serverless/a.rs"), Some("work"));
        assert_eq!(module_of(&modules, "/elsewhere/a.rs"), None);
    }
}
