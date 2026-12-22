use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::HttpError;
use crate::variables::VariableMap;

pub const PUBLIC_FILE: &str = "http-client.env.json";
pub const PRIVATE_FILE: &str = "http-client.private.env.json";

/// The variables of this name are part of every environment. JetBrains does not know it, other
/// clients that read the same files do.
const SHARED: &str = "$shared";
const SSL_CONFIGURATION: &str = "SSLConfiguration";
const SECRET_KEYS: &[&str] = &[
    "Client Secret",
    "Password",
    "Token",
    "ID Token",
    "Code Verifier",
];

/// The merged variables of the chosen environment.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub name: Option<String>,
    pub variables: VariableMap,
    /// Variables that the private file defines, at least in part.
    pub(crate) private_names: HashSet<String>,
    /// Values that must not reach a file of the history.
    pub(crate) secrets: Vec<String>,
    pub(crate) ssl: Option<SslConfiguration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SslConfiguration {
    pub client_certificate: Option<CertificateFile>,
    pub client_certificate_key: Option<CertificateFile>,
    pub has_passphrase: bool,
    pub verify_host: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CertificateFile {
    pub path: PathBuf,
    pub format: Option<String>,
}

impl Environment {
    pub(crate) fn sign_in(&self, id: &str) -> Option<&VariableMap> {
        self.variables
            .get("Security")?
            .get("Auth")?
            .get(id)?
            .as_object()
    }
}

struct EnvironmentFile {
    path: PathBuf,
    environments: VariableMap,
}

/// The names of the environments that a request file can use, from its own directory up to the
/// project directory.
pub fn environment_names(http_file: &Path, project_root: &Path) -> Result<Vec<String>, HttpError> {
    let mut names = Vec::new();
    for file_name in [PUBLIC_FILE, PRIVATE_FILE] {
        for file in read_files(http_file, project_root, file_name)? {
            for name in file.environments.keys() {
                if !name.starts_with('$') && !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
    }
    Ok(names)
}

pub(crate) fn load_environment(
    http_file: &Path,
    project_root: &Path,
    name: Option<&str>,
) -> Result<Environment, HttpError> {
    let public = read_files(http_file, project_root, PUBLIC_FILE)?;
    let private = read_files(http_file, project_root, PRIVATE_FILE)?;
    if let Some(name) = name
        && nearest(&public, name).is_none()
        && nearest(&private, name).is_none()
    {
        return Err(HttpError::Request(format!(
            "There is no environment \"{name}\" in the {PUBLIC_FILE} and {PRIVATE_FILE} files of this request, so nothing was sent."
        )));
    }

    let mut environment = Environment {
        name: name.map(str::to_string),
        ..Environment::default()
    };
    let layers = [Some(SHARED), name];
    for layer in layers.into_iter().flatten() {
        if let Some((_, variables)) = nearest(&public, layer) {
            collect_sign_in_secrets(variables.get("Security"), &mut environment.secrets);
            merge(&mut environment.variables, variables.clone());
        }
    }
    for layer in layers.into_iter().flatten() {
        let Some((path, variables)) = nearest(&private, layer) else {
            continue;
        };
        let mut variables = variables.clone();
        if let Some(configuration) = variables.shift_remove(SSL_CONFIGURATION) {
            environment.ssl = Some(read_ssl_configuration(path, &configuration)?);
        }
        for (name, value) in &variables {
            environment.private_names.insert(name.clone());
            if name == "Security" {
                collect_sign_in_secrets(Some(value), &mut environment.secrets);
            } else {
                collect_secrets(value, &mut environment.secrets);
            }
        }
        merge(&mut environment.variables, variables);
    }
    Ok(environment)
}

fn read_files(
    http_file: &Path,
    project_root: &Path,
    file_name: &str,
) -> Result<Vec<EnvironmentFile>, HttpError> {
    let mut files = Vec::new();
    for directory in directories(http_file, project_root) {
        let path = directory.join(file_name);
        let content = match std::fs::read(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(HttpError::file(
                    path,
                    format!("The environment file can't be read ({error})"),
                ));
            }
        };
        let text = String::from_utf8_lossy(&content);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if text.trim().is_empty() {
            continue;
        }
        let environments: VariableMap =
            serde_json_lenient::from_str(text).map_err(|error| HttpError::File {
                path: path.clone(),
                message: format!("The environment file is not valid ({error})"),
            })?;
        files.push(EnvironmentFile { path, environments });
    }
    Ok(files)
}

fn directories(http_file: &Path, project_root: &Path) -> Vec<PathBuf> {
    let Some(directory) = http_file.parent() else {
        return Vec::new();
    };
    if !directory.starts_with(project_root) {
        return vec![directory.to_path_buf()];
    }
    directory
        .ancestors()
        .take_while(|directory| directory.starts_with(project_root))
        .map(Path::to_path_buf)
        .collect()
}

fn nearest<'a>(files: &'a [EnvironmentFile], name: &str) -> Option<(&'a Path, &'a VariableMap)> {
    files.iter().find_map(|file| {
        let variables = file.environments.get(name)?.as_object()?;
        Some((file.path.as_path(), variables))
    })
}

fn merge(target: &mut VariableMap, source: VariableMap) {
    for (name, value) in source {
        match target.get_mut(&name) {
            Some(existing) => merge_value(existing, value),
            None => {
                target.insert(name, value);
            }
        }
    }
}

fn merge_value(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => merge(target, source),
        (target, source) => *target = source,
    }
}

fn read_ssl_configuration(
    environment_file: &Path,
    configuration: &Value,
) -> Result<SslConfiguration, HttpError> {
    let invalid = |name: &str| {
        HttpError::file(
            environment_file,
            format!("\"{name}\" in SSLConfiguration is not valid"),
        )
    };
    let directory = environment_file.parent().unwrap_or(environment_file);
    let file = |name: &str| -> Result<Option<CertificateFile>, HttpError> {
        let Some(value) = configuration.get(name) else {
            return Ok(None);
        };
        let path = value
            .as_str()
            .or_else(|| value.get("path")?.as_str())
            .ok_or_else(|| invalid(name))?;
        Ok(Some(CertificateFile {
            path: directory.join(path),
            format: value
                .get("format")
                .and_then(Value::as_str)
                .map(str::to_ascii_uppercase),
        }))
    };
    let flag = |name: &str, default: bool| match configuration.get(name) {
        Some(value) => value.as_bool().ok_or_else(|| invalid(name)),
        None => Ok(default),
    };
    Ok(SslConfiguration {
        client_certificate: file("clientCertificate")?,
        client_certificate_key: file("clientCertificateKey")?,
        has_passphrase: flag("hasCertificatePassphrase", false)?,
        verify_host: flag("verifyHostCertificate", true)?,
    })
}

fn collect_secrets(value: &Value, secrets: &mut Vec<String>) {
    match value {
        Value::String(text) => add_secret(text, 4, secrets),
        // A short number is a port or a count far more often than a secret.
        Value::Number(number) => add_secret(&number.to_string(), 6, secrets),
        Value::Array(values) => {
            for value in values {
                collect_secrets(value, secrets);
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                collect_secrets(value, secrets);
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
}

/// In a sign-in configuration only some values are secret. The others, such as "OAuth2" or
/// "Password" as a grant type, are ordinary words.
fn collect_sign_in_secrets(security: Option<&Value>, secrets: &mut Vec<String>) {
    match security {
        Some(Value::Object(values)) => {
            for (name, value) in values {
                match value {
                    Value::String(text) if SECRET_KEYS.contains(&name.as_str()) => {
                        add_secret(text, 4, secrets);
                    }
                    _ => collect_sign_in_secrets(Some(value), secrets),
                }
            }
        }
        Some(Value::Array(values)) => {
            for value in values {
                collect_sign_in_secrets(Some(value), secrets);
            }
        }
        _ => {}
    }
}

fn add_secret(text: &str, minimum_length: usize, secrets: &mut Vec<String>) {
    if text.chars().count() >= minimum_length
        && !text.contains("{{")
        && !secrets.iter().any(|secret| secret == text)
    {
        secrets.push(text.to_string());
    }
}

/// A file with the variables that it has for one environment.
pub(crate) struct VariableFile {
    pub path: PathBuf,
    pub environment: String,
    pub names: Vec<String>,
}

/// The files behind an environment. The first one with a name has the value of the variable.
pub(crate) fn variable_files(
    http_file: &Path,
    project_root: &Path,
    environment: Option<&str>,
) -> Result<Vec<VariableFile>, HttpError> {
    let mut found = Vec::new();
    for file_name in [PRIVATE_FILE, PUBLIC_FILE] {
        let files = read_files(http_file, project_root, file_name)?;
        for layer in [environment, Some(SHARED)].into_iter().flatten() {
            if let Some((path, variables)) = nearest(&files, layer) {
                found.push(VariableFile {
                    path: path.to_path_buf(),
                    environment: layer.to_string(),
                    names: variables.keys().cloned().collect(),
                });
            }
        }
    }
    Ok(found)
}

/// Where the text of an environment file names a variable. The quotation marks are part of the
/// range. Comments are fine, and a mistake behind the variable does not matter.
pub fn environment_key_range(
    text: &str,
    environment: &str,
    variable: &str,
) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let mut path: Vec<Option<String>> = Vec::new();
    let mut last_string: Option<(String, Range<usize>)> = None;
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'"' => {
                let start = index;
                index += 1;
                while let Some(byte) = bytes.get(index)
                    && *byte != b'"'
                {
                    index += if *byte == b'\\' { 2 } else { 1 };
                }
                let range = start..(index + 1).min(bytes.len());
                let value = serde_json::from_str(text.get(range.clone())?).ok()?;
                last_string = Some((value, range));
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while bytes.get(index).is_some_and(|byte| *byte != b'\n') {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2 + text.get(index + 2..)?.find("*/")? + 1;
            }
            b':' => {
                if let Some((name, range)) = last_string.take()
                    && let Some(key) = path.last_mut()
                {
                    let is_wanted = name == variable;
                    *key = Some(name);
                    if is_wanted
                        && let [Some(outer), Some(_)] = path.as_slice()
                        && outer == environment
                    {
                        return Some(range);
                    }
                }
            }
            b'{' | b'[' => path.push(None),
            b'}' | b']' => {
                path.pop();
            }
            _ => {}
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_key_of_a_variable() {
        let text = r#"{
            // "dev": {"host": "comment"}
            "prod": {"host": "a", "nested": {"key": 1}},
            /* "dev" */ "dev": {
                "list": ["host", {"host": 1}], "a\"b": "dev",
                "host": "x"
            }
        }"#;
        let range = environment_key_range(text, "dev", "host").unwrap();
        assert_eq!(&text[range.clone()], "\"host\"");
        assert!(text[range.end..].starts_with(": \"x\""));
        let escaped = environment_key_range(text, "dev", "a\"b").unwrap();
        assert_eq!(&text[escaped], r#""a\"b""#);
        assert_eq!(environment_key_range(text, "dev", "key"), None);
        assert_eq!(environment_key_range(text, "prod", "key"), None);
        assert_eq!(environment_key_range(text, "prod", "dev"), None);
        assert_eq!(
            environment_key_range("{\"dev\": {\"a\": \"", "dev", "b"),
            None
        );
    }
}
