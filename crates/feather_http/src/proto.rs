use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use prost_reflect::{DescriptorPool, MethodDescriptor, ServiceDescriptor};
use prost_types::{FileDescriptorProto, ServiceDescriptorProto};
use protox::file::{File, FileResolver, GoogleFileResolver};

/// A project with more files than this is not searched to its end.
const MAXIMUM_FILES: usize = 200_000;
const MAXIMUM_PROTO_FILES: usize = 10_000;
const MAXIMUM_PROTO_LENGTH: u64 = 8 * 1024 * 1024;

/// A gRPC service, for completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrpcService {
    /// With its package.
    pub name: String,
    pub methods: Vec<GrpcMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrpcMethod {
    pub name: String,
    /// The type of the messages to the server, as far as the description names it.
    pub input: String,
    pub output: String,
    pub is_client_streaming: bool,
    pub is_server_streaming: bool,
}

impl GrpcService {
    pub(crate) fn from_descriptor(service: &ServiceDescriptor) -> Self {
        let methods = service
            .methods()
            .map(|method| GrpcMethod {
                name: method.name().to_string(),
                input: method.input().full_name().to_string(),
                output: method.output().full_name().to_string(),
                is_client_streaming: method.is_client_streaming(),
                is_server_streaming: method.is_server_streaming(),
            })
            .collect();
        Self {
            name: service.full_name().to_string(),
            methods,
        }
    }

    /// From a file whose imports were not read, so its type names can lack the package.
    fn from_file(package: &str, service: &ServiceDescriptorProto) -> Self {
        let type_name = |name: &str| name.trim_start_matches('.').to_string();
        let methods = service
            .method
            .iter()
            .map(|method| GrpcMethod {
                name: method.name().to_string(),
                input: type_name(method.input_type()),
                output: type_name(method.output_type()),
                is_client_streaming: method.client_streaming(),
                is_server_streaming: method.server_streaming(),
            })
            .collect();
        Self {
            name: full_name(package, service.name()),
            methods,
        }
    }
}

fn full_name(package: &str, name: &str) -> String {
    if package.is_empty() {
        name.to_string()
    } else {
        format!("{package}.{name}")
    }
}

/// The method of a service, or a sentence with the methods that exist.
pub(crate) fn find_method(
    service: &ServiceDescriptor,
    name: &str,
) -> Result<MethodDescriptor, String> {
    if let Some(method) = service.methods().find(|method| method.name() == name) {
        return Ok(method);
    }
    let known: Vec<_> = service
        .methods()
        .map(|method| method.name().to_string())
        .collect();
    let known = if known.is_empty() {
        "It has none.".to_string()
    } else {
        format!("It has {}.", known.join(", "))
    };
    Err(format!(
        "The service {} has no method \"{name}\". {known}",
        service.full_name()
    ))
}

/// The `.proto` files of a project. Reading them blocks.
pub(crate) struct ProtoFiles {
    root: PathBuf,
    /// Those near the request file first.
    paths: Vec<PathBuf>,
}

impl ProtoFiles {
    /// Files that Git ignores and hidden folders are left out.
    pub fn find(root: &Path, request_file: &Path) -> Self {
        let mut paths = Vec::new();
        let walk = ignore::WalkBuilder::new(root).require_git(false).build();
        for entry in walk.take(MAXIMUM_FILES) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    log::debug!("skipped while looking for .proto files: {error}");
                    continue;
                }
            };
            let is_proto = entry
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("proto"));
            if is_proto && entry.file_type().is_some_and(|kind| kind.is_file()) {
                paths.push(entry.into_path());
                if paths.len() >= MAXIMUM_PROTO_FILES {
                    break;
                }
            }
        }
        let shared = |path: &Path| {
            path.components()
                .zip(request_file.components())
                .take_while(|(left, right)| left == right)
                .count()
        };
        paths.sort_by_cached_key(|path| {
            (
                Reverse(shared(path)),
                path.components().count(),
                path.clone(),
            )
        });
        Self {
            root: root.to_path_buf(),
            paths,
        }
    }

    /// The services of all files. A file with a mistake is skipped.
    pub fn services(&self) -> Vec<GrpcService> {
        let mut services: Vec<GrpcService> = Vec::new();
        for path in &self.paths {
            let Some(text) = read(path) else {
                continue;
            };
            if !text.contains("service") {
                continue;
            }
            match self.parse(path, &text) {
                Ok(file) => {
                    for service in &file.service {
                        let service = GrpcService::from_file(file.package(), service);
                        if !services.iter().any(|known| known.name == service.name) {
                            services.push(service);
                        }
                    }
                }
                Err(message) => log::debug!("skipped a .proto file: {message}"),
            }
        }
        services
    }

    /// Reads the file that defines the service, and the files it imports. The error names what
    /// is wrong with the file.
    pub fn find_service(&self, name: &str) -> Result<Option<ServiceDescriptor>, String> {
        let short_name = name.rsplit('.').next().unwrap_or(name);
        let mut first_error = None;
        for path in &self.paths {
            let Some(text) = read(path) else {
                continue;
            };
            if !text.contains(short_name) {
                continue;
            }
            let found = self.parse(path, &text).and_then(|file| {
                let is_here = file
                    .service
                    .iter()
                    .any(|service| full_name(file.package(), service.name()) == name);
                if is_here {
                    self.compile(path)
                        .map(|pool| pool.get_service_by_name(name))
                } else {
                    Ok(None)
                }
            });
            match found {
                Ok(Some(service)) => return Ok(Some(service)),
                Ok(None) => {}
                Err(message) => first_error = first_error.or(Some(message)),
            }
        }
        match first_error {
            Some(message) => Err(message),
            None => Ok(None),
        }
    }

    /// The path in the project, as an import would name it.
    fn name(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_string_lossy()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    fn parse(&self, path: &Path, text: &str) -> Result<FileDescriptorProto, String> {
        File::from_source(&self.name(path), text)
            .map(FileDescriptorProto::from)
            .map_err(describe)
    }

    fn compile(&self, path: &Path) -> Result<DescriptorPool, String> {
        let name = self.name(path);
        let mut compiler = protox::Compiler::with_file_resolver(ProjectResolver {
            root: self.root.clone(),
            name: name.clone(),
            path: path.to_path_buf(),
            others: self.paths.clone(),
        });
        compiler.open_file(&name).map_err(describe)?;
        Ok(compiler.descriptor_pool())
    }
}

/// The debug format of these errors has the file and the line.
fn describe(error: protox::Error) -> String {
    format!("{error:?}")
}

fn read(path: &Path) -> Option<String> {
    let is_small =
        std::fs::metadata(path).is_ok_and(|metadata| metadata.len() <= MAXIMUM_PROTO_LENGTH);
    if !is_small {
        log::debug!("skipped {}, which is too large", path.display());
        return None;
    }
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) => {
            log::debug!("can't read {}: {error}", path.display());
            None
        }
    }
}

/// Finds imported files. The folders that `protoc` gets with `-I` are not known here, so the
/// folders above the importing file are tried, then every file whose path ends like the import.
struct ProjectResolver {
    root: PathBuf,
    name: String,
    path: PathBuf,
    others: Vec<PathBuf>,
}

impl FileResolver for ProjectResolver {
    fn open_file(&self, name: &str) -> Result<File, protox::Error> {
        if name == self.name {
            return File::open(name, &self.path);
        }
        match GoogleFileResolver::new().open_file(name) {
            Err(error) if error.is_file_not_found() => {}
            found => return found,
        }
        let import = Path::new(name);
        // An import must not lead out of the project.
        if !import
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(protox::Error::file_not_found(name));
        }
        let above = self
            .path
            .ancestors()
            .skip(1)
            .take_while(|folder| folder.starts_with(&self.root))
            .map(|folder| folder.join(import))
            .find(|path| path.is_file());
        let path = above.or_else(|| {
            self.others
                .iter()
                .find(|path| path.ends_with(import))
                .cloned()
        });
        match path {
            Some(path) => File::open(name, &path),
            None => Err(protox::Error::file_not_found(name)),
        }
    }
}

/// Puts the files that a server describes together. Files of Google that the server leaves out
/// are known here.
#[derive(Default)]
pub(crate) struct ReflectedFiles {
    files: HashMap<String, FileDescriptorProto>,
    asked: HashSet<String>,
}

impl ReflectedFiles {
    /// Adds a file and returns the names of the imports that have to be asked for.
    pub fn add(&mut self, file: FileDescriptorProto) -> Vec<String> {
        let missing = file
            .dependency
            .iter()
            .filter(|name| !self.files.contains_key(*name))
            .cloned()
            .collect();
        self.files.insert(file.name().to_string(), file);
        missing
    }

    /// Whether the file is still missing and was not asked for before.
    pub fn needs(&mut self, name: &str) -> bool {
        !self.files.contains_key(name) && self.asked.insert(name.to_string())
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Takes the file from the library, for a server that does not know it.
    pub fn add_known(&mut self, name: &str) -> bool {
        match GoogleFileResolver::new().open_file(name) {
            Ok(file) => {
                let imports = self.add(FileDescriptorProto::from(file));
                for import in imports {
                    if self.needs(&import) {
                        self.add_known(&import);
                    }
                }
                true
            }
            Err(_) => false,
        }
    }

    pub fn into_pool(self) -> Result<DescriptorPool, String> {
        let mut pool = DescriptorPool::new();
        pool.add_file_descriptor_protos(self.files.into_values())
            .map_err(|error| format!("{error:?}"))?;
        Ok(pool)
    }
}
