use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use feather_http::{ScriptSource, is_inside, resolve_path};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{Ctx, Exception, Module};

use crate::host::Host;

const MAXIMUM_MODULES: usize = 500;
const MAXIMUM_LENGTH: u64 = 5 * 1024 * 1024;

/// Finds the file behind the name in an `import`. The result is the label under which QuickJS
/// knows the module, and the loader reads the file.
pub(crate) struct ModuleResolver {
    host: Rc<Host>,
    /// The label of each file by its real path, so that a file is one module however it is named.
    labels: HashMap<PathBuf, String>,
}

pub(crate) struct ModuleLoader {
    host: Rc<Host>,
}

impl ModuleResolver {
    pub fn new(host: Rc<Host>) -> Self {
        Self {
            host,
            labels: HashMap::new(),
        }
    }

    fn find(&mut self, base: &str, name: &str) -> Result<String, String> {
        let path = {
            let sources = self.host.sources.borrow();
            // A script runs together with the common scripts of the request file, and an import
            // belongs to the file it is written in.
            let written_in = sources
                .find_import(base, name)
                .map(|location| location.place.path);
            let importer = written_in
                .as_deref()
                .or_else(|| sources.path(base))
                .ok_or_else(|| format!("\"{name}\" can't be imported here."))?;
            find_file(importer, &self.host.run.project_root, name)?
        };
        // The loader reads this path, so a link that changes in between leads nowhere else.
        let real_path = std::fs::canonicalize(&path)
            .map_err(|error| format!("\"{name}\" can't be imported ({error})."))?;
        if !is_inside(&real_path, &self.host.run.project_root) {
            return Err(outside(name));
        }
        if let Some(label) = self.labels.get(&real_path) {
            return Ok(label.clone());
        }
        if self.labels.len() >= MAXIMUM_MODULES {
            return Err(format!(
                "A script can import up to {MAXIMUM_MODULES} files."
            ));
        }
        let code = read_module(&real_path, name)?;
        let (label, text) = self.host.sources.borrow_mut().add(
            &path,
            vec![ScriptSource {
                code,
                path: path.clone(),
                offset: 0,
                line: 1,
                column: 1,
            }],
        );
        self.host.modules.borrow_mut().insert(label.clone(), text);
        self.labels.insert(real_path, label.clone());
        Ok(label)
    }
}

impl Resolver for ModuleResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        self.find(base, name).map_err(|message| {
            let location = self.host.sources.borrow().find_import(base, name);
            if let Some(location) = location {
                *self.host.import_problem.borrow_mut() = Some((message.clone(), location));
            }
            Exception::throw_message(ctx, &message)
        })
    }
}

impl ModuleLoader {
    pub fn new(host: Rc<Host>) -> Self {
        Self { host }
    }
}

impl Loader for ModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        // QuickJS keeps a module, so its text is needed only once.
        let text = self.host.modules.borrow_mut().remove(name);
        match text {
            Some(text) => Module::declare(ctx.clone(), name, text),
            None => Err(Exception::throw_message(
                ctx,
                &format!("{name} could not be loaded before."),
            )),
        }
    }
}

fn outside(name: &str) -> String {
    format!("\"{name}\" lies outside the project, so a script can't import it.")
}

pub(crate) fn is_typescript(path: &Path) -> bool {
    has_extension(path, &["ts", "tsx", "mts", "cts"])
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|extension| {
        extensions
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// Looks next to the importing file, then in the project folder.
fn find_file(importer: &Path, project_root: &Path, name: &str) -> Result<PathBuf, String> {
    // An address with a scheme, a stream of an NTFS file or a Windows path to another computer,
    // where already the question whether a file is there would use the network.
    let has_scheme = name
        .char_indices()
        .any(|(index, character)| character == ':' && index != 1);
    let is_on_another_computer = ["//", "\\\\", "/\\", "\\/"]
        .iter()
        .any(|start| name.starts_with(start));
    if name.is_empty() || has_scheme || is_on_another_computer {
        return Err(format!(
            "\"{name}\" can't be imported: a script imports JavaScript files of the project only."
        ));
    }
    let mut folders = vec![importer.parent().unwrap_or(importer)];
    if !name.starts_with("./") && !name.starts_with("../") {
        folders.push(project_root);
    }

    let mut is_outside = false;
    let mut other_file = None;
    for folder in folders {
        let path = resolve_path(folder, name);
        if !is_inside(&path, project_root) {
            is_outside = true;
            continue;
        }
        let with_extension = |extension: &str| {
            let mut file_name = path.clone().into_os_string();
            file_name.push(extension);
            PathBuf::from(file_name)
        };
        let candidates = if has_extension(&path, &["js", "mjs"]) {
            vec![path.clone()]
        } else {
            vec![with_extension(".js"), with_extension(".mjs")]
        };
        if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
            return if is_inside(&found, project_root) {
                Ok(found)
            } else {
                Err(outside(name))
            };
        }
        if other_file.is_none() {
            other_file = [path.clone(), with_extension(".ts")]
                .into_iter()
                .find(|path| path.is_file());
        }
    }
    Err(match other_file {
        Some(path) if is_typescript(&path) => format!(
            "\"{name}\" is TypeScript. Feather runs JavaScript only, so a script can't import it."
        ),
        Some(_) => format!("\"{name}\" is not a JavaScript file, so a script can't import it."),
        None if is_outside => outside(name),
        None => format!("There is no file \"{name}\" for this import."),
    })
}

fn read_module(path: &Path, name: &str) -> Result<String, String> {
    let read = |error: std::io::Error| format!("\"{name}\" can't be read ({error}).");
    let length = std::fs::metadata(path).map_err(read)?.len();
    if length > MAXIMUM_LENGTH {
        return Err(format!(
            "\"{name}\" is larger than {} MB, so a script can't import it.",
            MAXIMUM_LENGTH / (1024 * 1024)
        ));
    }
    let content = std::fs::read(path).map_err(read)?;
    String::from_utf8(content).map_err(|_| format!("\"{name}\" is not a UTF-8 text."))
}
