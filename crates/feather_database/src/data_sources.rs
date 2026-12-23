//! The data sources of a project, in the files that JetBrains IDEs keep in `.idea`. The formats are
//! not documented, so Feather changes only the elements it knows and leaves everything else as it
//! was, byte for byte.

use crate::{
    ConnectionSettings, Engine, JdbcUrl, Location, Password, SshSettings, TlsMode, TlsSettings,
};
use anyhow::{Context as _, Result, bail, ensure};
use feather_idea::{
    ElementPath, IdeaDocument, NEW_FOLDER_GITIGNORE, NewElement, TextForm,
    document::{element_children, element_text, find_component},
    paths::{PathMacros, project_directory_of},
    roxmltree::Node,
};
use parking_lot::Mutex;
use std::{
    io::Write as _,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const SHARED_FILE: &str = "dataSources.xml";
const LOCAL_FILE: &str = "dataSources.local.xml";
const SSH_FILE: &str = "sshConfigs.xml";
const DIALECTS_FILE: &str = "sqldialects.xml";
const SHARED_COMPONENT: &str = "DataSourceManagerImpl";
const LOCAL_COMPONENT: &str = "dataSourceStorageLocal";
const SSH_COMPONENT: &str = "SshConfigs";
const DIALECTS_COMPONENT: &str = "SqlDialectMappings";
const WHOLE_PROJECT: &str = "PROJECT";
const PROJECT_FILE_DIRECTORY: &str = "$ProjectFileDir$";
const WRITE_ATTEMPTS: usize = 3;

/// Drivers with a URL of PostgreSQL or MySQL for a database that is something else.
const OTHER_DRIVERS: &[(&str, &str)] = &[
    ("cockroach", "CockroachDB"),
    ("greenplum", "Greenplum"),
    ("redshift", "Amazon Redshift"),
    ("yugabyte", "YugabyteDB"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataSource {
    /// The `uuid` in the file. Passwords are stored under it.
    pub id: String,
    pub name: String,
    pub support: Support,
    /// A password that somebody wrote into the URL. The credential store comes first.
    pub url_password: Option<Password>,
    /// The URL as the file has it. Its `Debug` form hides what is secret.
    pub url: Option<JdbcUrl>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    Supported(ConnectionSettings),
    /// Listed with the reason as a sentence, and never changed.
    Unsupported(String),
}

/// Which SQL a file is written in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialectMapping {
    /// `file://$PROJECT_DIR$/db`, or `PROJECT` for everything else.
    pub url: String,
    /// The name JetBrains gives it, such as `PostgreSQL`, also for one that Feather does not know.
    pub dialect: String,
}

/// The documents behind the data sources. Text in, text out, for a caller with open buffers; see
/// [`DataSourceStore`] for the files on this computer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataSourceDocuments {
    pub shared: Option<IdeaDocument>,
    pub local: Option<IdeaDocument>,
    pub ssh: Option<IdeaDocument>,
    pub macros: PathMacros,
}

impl DataSourceDocuments {
    pub fn data_sources(&self) -> Result<Vec<DataSource>> {
        let Some(shared) = &self.shared else {
            return Ok(Vec::new());
        };
        let shared = shared.tree()?;
        let Some(component) = find_component(shared.root_element(), SHARED_COMPONENT) else {
            return Ok(Vec::new());
        };
        let local = self.local.as_ref().map(IdeaDocument::tree).transpose()?;
        let ssh = self.ssh.as_ref().map(IdeaDocument::tree).transpose()?;
        let local = local
            .as_ref()
            .and_then(|tree| find_component(tree.root_element(), LOCAL_COMPONENT));
        let ssh = ssh
            .as_ref()
            .and_then(|tree| find_component(tree.root_element(), SSH_COMPONENT));
        Ok(sources_in(component)
            .map(|source| {
                let id = source.attribute("uuid").unwrap_or("");
                let local = local.and_then(|component| {
                    sources_in(component).find(|local| local.attribute("uuid") == Some(id))
                });
                self.data_source(source, local, ssh)
            })
            .collect())
    }

    fn data_source(&self, source: Node, local: Option<Node>, ssh: Option<Node>) -> DataSource {
        let url = child_text(source, "jdbc-url").map(|url| JdbcUrl::parse(&url));
        let driver = child_text(source, "driver-ref").unwrap_or_default();
        let other = OTHER_DRIVERS
            .iter()
            .find(|(prefix, _)| driver.starts_with(prefix));
        let id = source.attribute("uuid").unwrap_or("");
        let mut url_password = None;
        let stored_url = url.as_ref().and_then(|url| url.clone().ok());
        let support = match (url, other) {
            (_, Some((_, name))) => {
                Support::Unsupported(format!("Feather does not support {name} databases yet."))
            }
            (Some(Err(error)), None) => Support::Unsupported(error.to_string()),
            (None, None) => Support::Unsupported("This data source has no JDBC URL.".to_string()),
            (Some(Ok(_)), None) if id.is_empty() => {
                Support::Unsupported("This data source has no id in the file.".to_string())
            }
            (Some(Ok(url)), None) => {
                url_password = url.password();
                Support::Supported(self.settings(&url, source, local, ssh))
            }
        };
        DataSource {
            id: id.to_string(),
            name: source.attribute("name").unwrap_or("").to_string(),
            support,
            url_password,
            url: stored_url,
        }
    }

    fn settings(
        &self,
        url: &JdbcUrl,
        source: Node,
        local: Option<Node>,
        ssh: Option<Node>,
    ) -> ConnectionSettings {
        let location = match url.location() {
            Location::File(path) => Location::File(self.expand(&path.to_string_lossy())),
            location => location.clone(),
        };
        let opens_read_only =
            url.engine() == Engine::Sqlite && url.parameter("mode").as_deref() == Some("ro");
        ConnectionSettings {
            user: local
                .and_then(|local| child_text(local, "user-name"))
                .filter(|user| !user.is_empty())
                .or_else(|| url.user()),
            tls: self.tls_settings(url, local),
            ssh: local.and_then(|local| self.ssh_settings(local, ssh)),
            read_only: opens_read_only || source.attribute("read-only") == Some("true"),
            time_zone: child_text(source, "time-zone").filter(|zone| !zone.is_empty()),
            search_path: search_path(url),
            ..ConnectionSettings::new(url.engine(), location)
        }
    }

    fn tls_settings(&self, url: &JdbcUrl, local: Option<Node>) -> TlsSettings {
        let config = local.and_then(|local| child(local, "ssl-config"));
        let is_enabled = config
            .and_then(|config| child_text(config, "enabled"))
            .is_some_and(|enabled| enabled == "true");
        let mode = if is_enabled {
            match config
                .and_then(|config| child_text(config, "mode"))
                .as_deref()
            {
                Some("REQUIRE") => TlsMode::Require,
                Some("VERIFY_CA") => TlsMode::VerifyAuthority,
                // The strictest one for a mode that is missing or new: it fails with a message,
                // and the others would let something through.
                _ => TlsMode::VerifyFull,
            }
        } else {
            url.tls_mode().unwrap_or(TlsMode::Prefer)
        };
        let file = |element: &str, parameter: &str| {
            config
                .filter(|_| is_enabled)
                .and_then(|config| child_text(config, element))
                .or_else(|| {
                    // The names of PostgreSQL's driver. MySQL's has key stores of Java.
                    (url.engine() == Engine::PostgreSql)
                        .then(|| url.parameter(parameter))
                        .flatten()
                })
                .filter(|path| !path.is_empty())
                .map(|path| self.expand(&path))
        };
        TlsSettings {
            mode,
            authority_file: file("ca-cert", "sslrootcert"),
            client_certificate_file: file("client-cert", "sslcert"),
            client_key_file: file("client-key", "sslkey"),
        }
    }

    fn ssh_settings(&self, local: Node, ssh: Option<Node>) -> Option<SshSettings> {
        let properties = child(local, "ssh-properties")?;
        if child_text(properties, "enabled").as_deref() != Some("true") {
            return None;
        }
        let Some(id) = child_text(properties, "ssh-config-id").filter(|id| !id.is_empty()) else {
            return Some(SshSettings {
                config_id: None,
                host: child_text(properties, "proxy-host").unwrap_or_default(),
                port: child_text(properties, "proxy-port").and_then(|port| port.parse().ok()),
                user: child_text(properties, "user").filter(|user| !user.is_empty()),
                key_file: child_text(properties, "private-key-path")
                    .filter(|path| !path.is_empty())
                    .map(|path| self.expand(&path)),
            });
        };
        let config = ssh.and_then(|component| ssh_config(component, &id));
        let attribute = |name: &str| {
            config
                .and_then(|config| config.attribute(name))
                .filter(|value| !value.is_empty())
        };
        Some(SshSettings {
            host: attribute("host").unwrap_or("").to_string(),
            port: attribute("port").and_then(|port| port.parse().ok()),
            user: attribute("username").map(str::to_string),
            key_file: attribute("keyPath").map(|path| self.expand(path)),
            config_id: Some(id),
        })
    }

    fn expand(&self, path: &str) -> PathBuf {
        let path = path.replace(PROJECT_FILE_DIRECTORY, "$PROJECT_DIR$");
        let path = PathBuf::from(self.macros.expand(&path));
        match &self.macros.project_directory {
            Some(directory) if path.is_relative() && !path.starts_with("~") => {
                Path::new(directory).join(path)
            }
            _ => path,
        }
    }

    fn collapse(&self, path: &Path) -> String {
        self.macros.collapse(&path.to_string_lossy())
    }

    /// Adds a data source, or changes the one with this id. Returns the id.
    pub fn save(
        &mut self,
        id: Option<&str>,
        name: &str,
        settings: &ConnectionSettings,
    ) -> Result<String> {
        ensure!(!name.trim().is_empty(), "A data source needs a name.");
        let id = match id {
            Some(id) => id.to_string(),
            None => self.add(name, settings)?,
        };
        let previous = self
            .data_sources()?
            .into_iter()
            .find(|source| source.id == id)
            .context("This data source is no longer in the project.")?;
        let previous_settings = match &previous.support {
            Support::Supported(settings) => settings,
            Support::Unsupported(reason) => bail!("{reason}"),
        };
        ensure!(
            previous_settings.engine == settings.engine,
            "The database system of a data source cannot be changed. Make a new one."
        );
        self.save_shared(&id, name, &previous, previous_settings, settings)?;
        self.save_local(&id, name, &previous, previous_settings, settings)?;
        Ok(id)
    }

    /// Writes a URL that the user edited, with the parameters that the settings do not hold.
    /// A password in it is left out.
    pub fn set_url(&mut self, id: &str, url: &JdbcUrl) -> Result<()> {
        let mut url = url.without_password();
        let location = self.stored_location(url.location());
        url.set_location(location);
        let shared = document(&mut self.shared)?;
        let source = source_path(shared, SHARED_COMPONENT, id)?
            .context("This data source is no longer in the project.")?;
        set_child_text(shared, &source, "jdbc-url", Some(&url.to_text()))
    }

    /// Adds the elements that every data source of a JetBrains IDE has.
    fn add(&mut self, name: &str, settings: &ConnectionSettings) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let (driver, class) = match settings.engine {
            Engine::PostgreSql => ("postgresql", "org.postgresql.Driver"),
            Engine::MySql => ("mysql.8", "com.mysql.cj.jdbc.Driver"),
            Engine::MariaDb => ("mariadb", "org.mariadb.jdbc.Driver"),
            Engine::Sqlite => ("sqlite.xerial", "org.sqlite.JDBC"),
        };
        let url = JdbcUrl::new(settings.engine, self.stored_location(&settings.location));
        let text = |name: &str, text: &str| NewElement::new(name).text(text, TextForm::Escaped);
        let shared = document(&mut self.shared)?;
        let is_new = shared.component(SHARED_COMPONENT)?.is_none();
        let component = shared.find_or_create_component(SHARED_COMPONENT)?;
        if is_new {
            shared.set_attribute(&component, "format", "xml")?;
            shared.set_attribute(&component, "multifile-model", "true")?;
        }
        shared.add_element(
            &component,
            &NewElement::new("data-source")
                .attribute("source", "LOCAL")
                .attribute("name", name)
                .attribute("uuid", &id)
                .child(text("driver-ref", driver))
                .child(text("synchronize", "true"))
                .child(text("jdbc-driver", class))
                .child(text("jdbc-url", &url.to_text()))
                .child(text("working-dir", PROJECT_FILE_DIRECTORY)),
        )?;
        Ok(id)
    }

    fn stored_location(&self, location: &Location) -> Location {
        match location {
            Location::File(path) => Location::File(PathBuf::from(self.collapse(path))),
            location => location.clone(),
        }
    }

    fn save_shared(
        &mut self,
        id: &str,
        name: &str,
        previous: &DataSource,
        old: &ConnectionSettings,
        new: &ConnectionSettings,
    ) -> Result<()> {
        let location = self.stored_location(&new.location);
        let shared = document(&mut self.shared)?;
        let source = source_path(shared, SHARED_COMPONENT, id)?
            .context("This data source is no longer in the project.")?;
        if previous.name != name {
            shared.set_attribute(&source, "name", name)?;
        }

        let text = {
            let tree = shared.tree()?;
            node_at(tree.root_element(), &source)
                .and_then(|source| child_text(source, "jdbc-url"))
                .context("This data source has no JDBC URL.")?
        };
        let mut url = JdbcUrl::parse(&text)?;
        if old.location != new.location {
            url.set_location(location);
        }
        if old.tls.mode != new.tls.mode {
            let is_in_local_file = !matches!(new.tls.mode, TlsMode::Disable | TlsMode::Prefer);
            // Keep a mode that is in the URL in step with the one that counts.
            let in_url = url.tls_mode();
            if in_url.is_some() || !is_in_local_file && new.tls.mode != TlsMode::Prefer {
                url.set_tls_mode(new.tls.mode);
            }
        }
        if old.search_path != new.search_path {
            url.set_parameter(
                "currentSchema",
                Some(new.search_path.join(","))
                    .filter(|schemas| !schemas.is_empty())
                    .as_deref(),
            );
        }
        if old.read_only != new.read_only {
            if new.read_only {
                shared.set_attribute(&source, "read-only", "true")?;
            } else {
                shared.remove_attribute(&source, "read-only")?;
                if new.engine == Engine::Sqlite {
                    url.set_parameter("mode", None);
                }
            }
        }
        if url.to_text() != text {
            set_child_text(shared, &source, "jdbc-url", Some(&url.to_text()))?;
        }
        if old.time_zone != new.time_zone {
            set_child_text(shared, &source, "time-zone", new.time_zone.as_deref())?;
        }
        Ok(())
    }

    fn save_local(
        &mut self,
        id: &str,
        name: &str,
        previous: &DataSource,
        old: &ConnectionSettings,
        new: &ConnectionSettings,
    ) -> Result<()> {
        let has_entry = match &self.local {
            Some(local) => source_path(local, LOCAL_COMPONENT, id)?.is_some(),
            None => false,
        };
        if (previous.name == name || !has_entry)
            && old.user == new.user
            && old.tls == new.tls
            && old.ssh == new.ssh
        {
            return Ok(());
        }
        let ssh_id = match &new.ssh {
            Some(ssh) if new.ssh != old.ssh => Some(self.save_ssh_config(ssh)?),
            _ => None,
        };
        let files = [
            ("ca-cert", &new.tls.authority_file),
            ("client-cert", &new.tls.client_certificate_file),
            ("client-key", &new.tls.client_key_file),
        ]
        .map(|(element, file)| (element, file.as_ref().map(|file| self.collapse(file))));

        let local = document(&mut self.local)?;
        let source = match source_path(local, LOCAL_COMPONENT, id)? {
            Some(source) => {
                local.set_attribute(&source, "name", name)?;
                source
            }
            None => {
                let component = local.find_or_create_component(LOCAL_COMPONENT)?;
                local.add_element(
                    &component,
                    &NewElement::new("data-source")
                        .attribute("name", name)
                        .attribute("uuid", id)
                        .child(
                            NewElement::new("secret-storage").text("master_key", TextForm::Escaped),
                        ),
                )?
            }
        };
        if old.user != new.user || !has_entry {
            set_child_text(local, &source, "user-name", new.user.as_deref())?;
        }
        if old.tls != new.tls {
            let mode = match new.tls.mode {
                TlsMode::Disable | TlsMode::Prefer => None,
                TlsMode::Require => Some("REQUIRE"),
                TlsMode::VerifyAuthority => Some("VERIFY_CA"),
                TlsMode::VerifyFull => Some("VERIFY_FULL"),
            };
            let config = child_path(local, &source, "ssl-config")?;
            if mode.is_some() || config.is_some() {
                let config = match config {
                    Some(config) => config,
                    None => local.add_element(&source, &NewElement::new("ssl-config"))?,
                };
                for (element, file) in &files {
                    set_child_text(local, &config, element, file.as_deref())?;
                }
                let enabled = if mode.is_some() { "true" } else { "false" };
                set_child_text(local, &config, "enabled", Some(enabled))?;
                if mode.is_some() {
                    set_child_text(local, &config, "mode", mode)?;
                }
            }
        }
        if let Some(ssh_id) = &ssh_id {
            let properties = match child_path(local, &source, "ssh-properties")? {
                Some(properties) => properties,
                None => local.add_element(&source, &NewElement::new("ssh-properties"))?,
            };
            set_child_text(local, &properties, "enabled", Some("true"))?;
            set_child_text(local, &properties, "ssh-config-id", Some(ssh_id))?;
        } else if new.ssh.is_none()
            && let Some(properties) = child_path(local, &source, "ssh-properties")?
        {
            set_child_text(local, &properties, "enabled", Some("false"))?;
        }
        Ok(())
    }

    /// Writes the tunnel into `sshConfigs.xml` of the project. Returns its id.
    fn save_ssh_config(&mut self, settings: &SshSettings) -> Result<String> {
        let key_path = settings
            .key_file
            .as_ref()
            .map(|file| self.collapse(file))
            .unwrap_or_default();
        let port = settings.port.unwrap_or(22).to_string();
        let ssh = document(&mut self.ssh)?;
        let known = match &settings.config_id {
            Some(id) => {
                let tree = ssh.tree()?;
                find_component(tree.root_element(), SSH_COMPONENT)
                    .and_then(|component| ssh_config(component, id))
                    .map(|config| (id.clone(), ElementPath::of(config)))
            }
            None => None,
        };
        // A configuration of the IDE cannot be changed from here, so it gets a copy with its own id.
        let (id, config) = match known {
            Some(known) => known,
            None => {
                let id = Uuid::new_v4().to_string();
                let component = ssh.find_or_create_component(SSH_COMPONENT)?;
                let configs = match child_path(ssh, &component, "configs")? {
                    Some(configs) => configs,
                    None => ssh.add_element(&component, &NewElement::new("configs"))?,
                };
                let config = ssh.add_element(
                    &configs,
                    &NewElement::new("sshConfig")
                        .attribute("id", &id)
                        .attribute("nameFormat", "DESCRIPTIVE")
                        .attribute("useOpenSSHConfig", "true"),
                )?;
                (id, config)
            }
        };
        let authentication = if key_path.is_empty() {
            "OPEN_SSH"
        } else {
            "KEY_PAIR"
        };
        for (name, value) in [
            ("authType", authentication),
            ("host", settings.host.as_str()),
            ("port", port.as_str()),
            ("username", settings.user.as_deref().unwrap_or("")),
            ("keyPath", key_path.as_str()),
        ] {
            if value.is_empty() {
                ssh.remove_attribute(&config, name)?;
            } else {
                ssh.set_attribute(&config, name, value)?;
            }
        }
        Ok(id)
    }

    /// Removes a data source, also one that Feather does not support. An SSH configuration stays,
    /// because others may use it.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        for (document, component) in [
            (&mut self.shared, SHARED_COMPONENT),
            (&mut self.local, LOCAL_COMPONENT),
        ] {
            if let Some(document) = document
                && let Some(source) = source_path(document, component, id)?
            {
                document.remove_element(&source)?;
            }
        }
        Ok(())
    }
}

/// The mappings of `sqldialects.xml`.
pub fn dialect_mappings(document: &IdeaDocument) -> Result<Vec<DialectMapping>> {
    let tree = document.tree()?;
    Ok(find_component(tree.root_element(), DIALECTS_COMPONENT)
        .into_iter()
        .flat_map(element_children)
        .filter(|child| child.has_tag_name("file"))
        .filter_map(|child| {
            Some(DialectMapping {
                url: child.attribute("url")?.to_string(),
                dialect: child.attribute("dialect")?.to_string(),
            })
        })
        .collect())
}

/// The dialect of a file: that of the file itself, else that of the closest directory, else that of
/// the project.
pub fn dialect_of_file<'a>(
    mappings: &'a [DialectMapping],
    macros: &PathMacros,
    path: &str,
) -> Option<&'a str> {
    let path = path.replace('\\', "/");
    mappings
        .iter()
        .filter_map(|mapping| {
            let length = if mapping.url == WHOLE_PROJECT {
                0
            } else {
                let directory = macros.expand_url(&mapping.url)?;
                let directory = directory.trim_end_matches('/');
                let rest = path.strip_prefix(directory)?;
                (rest.is_empty() || rest.starts_with('/')).then_some(directory.len())?
            };
            Some((length, mapping.dialect.as_str()))
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, dialect)| dialect)
}

/// Sets the dialect of a `file://` URL or of `PROJECT`. `None` removes the mapping.
pub fn set_dialect(document: &mut IdeaDocument, url: &str, dialect: Option<&str>) -> Result<()> {
    let known = {
        let tree = document.tree()?;
        find_component(tree.root_element(), DIALECTS_COMPONENT)
            .into_iter()
            .flat_map(element_children)
            .find(|child| child.has_tag_name("file") && child.attribute("url") == Some(url))
            .map(ElementPath::of)
    };
    match (known, dialect) {
        (Some(known), Some(dialect)) => document.set_attribute(&known, "dialect", dialect),
        (Some(known), None) => document.remove_element(&known),
        (None, None) => Ok(()),
        (None, Some(dialect)) => {
            let component = document.find_or_create_component(DIALECTS_COMPONENT)?;
            document.add_element(
                &component,
                &NewElement::new("file")
                    .attribute("url", url)
                    .attribute("dialect", dialect),
            )?;
            Ok(())
        }
    }
}

/// The files of one `.idea` directory on this computer. Its functions block.
#[derive(Clone, Debug)]
pub struct DataSourceStore {
    directory: PathBuf,
    macros: PathMacros,
}

/// One writer at a time, so that two windows of Feather do not undo each other's change.
static WRITER: Mutex<()> = Mutex::new(());

impl DataSourceStore {
    pub fn new(idea_directory: impl Into<PathBuf>, user_home: Option<&Path>) -> Self {
        let directory = idea_directory.into();
        let macros = PathMacros {
            project_directory: project_directory_of(&directory.to_string_lossy()),
            module_directory: None,
            user_home: user_home.map(|home| home.to_string_lossy().into_owned()),
        };
        Self { directory, macros }
    }

    pub fn load(&self) -> Result<Vec<DataSource>> {
        self.read()?.data_sources()
    }

    /// See [`DataSourceDocuments::save`].
    pub fn save(
        &self,
        id: Option<&str>,
        name: &str,
        settings: &ConnectionSettings,
    ) -> Result<String> {
        self.change(|documents| documents.save(id, name, settings))
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        self.change(|documents| documents.remove(id))
    }

    /// See [`DataSourceDocuments::set_url`].
    pub fn set_url(&self, id: &str, url: &JdbcUrl) -> Result<()> {
        self.change(|documents| documents.set_url(id, url))
    }

    pub fn dialect_mappings(&self) -> Result<Vec<DialectMapping>> {
        match self.read_document(DIALECTS_FILE)? {
            Some(document) => dialect_mappings(&document),
            None => Ok(Vec::new()),
        }
    }

    pub fn set_dialect(&self, url: &str, dialect: Option<&str>) -> Result<()> {
        let _writer = WRITER.lock();
        for _ in 0..WRITE_ATTEMPTS {
            let before = self.read_document(DIALECTS_FILE)?;
            let mut after = match &before {
                Some(document) => document.clone(),
                None => IdeaDocument::new_project()?,
            };
            set_dialect(&mut after, url, dialect)?;
            if self.write_document(DIALECTS_FILE, before.as_ref(), Some(&after))? {
                return Ok(());
            }
        }
        bail!("{DIALECTS_FILE} is being changed by another program. Try again.")
    }

    pub fn path_macros(&self) -> &PathMacros {
        &self.macros
    }

    /// Reads the newest files, changes them and writes what is different.
    fn change<T>(
        &self,
        mut change: impl FnMut(&mut DataSourceDocuments) -> Result<T>,
    ) -> Result<T> {
        let _writer = WRITER.lock();
        for _ in 0..WRITE_ATTEMPTS {
            let before = self.read()?;
            let mut after = before.clone();
            let result = change(&mut after)?;
            // The shared file comes last, because it is the one that makes a data source appear.
            if self.write_document(SSH_FILE, before.ssh.as_ref(), after.ssh.as_ref())?
                && self.write_document(LOCAL_FILE, before.local.as_ref(), after.local.as_ref())?
                && self.write_document(
                    SHARED_FILE,
                    before.shared.as_ref(),
                    after.shared.as_ref(),
                )?
            {
                return Ok(result);
            }
        }
        bail!("The data sources are being changed by another program. Try again.")
    }

    fn read(&self) -> Result<DataSourceDocuments> {
        Ok(DataSourceDocuments {
            shared: self.read_document(SHARED_FILE)?,
            local: self.read_document(LOCAL_FILE)?,
            ssh: self.read_document(SSH_FILE)?,
            macros: self.macros.clone(),
        })
    }

    fn read_text(&self, name: &str) -> Result<Option<String>> {
        match std::fs::read_to_string(self.directory.join(name)) {
            Ok(text) if text.trim().is_empty() => Ok(None),
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("{name} cannot be read")),
        }
    }

    fn read_document(&self, name: &str) -> Result<Option<IdeaDocument>> {
        self.read_text(name)?
            .map(|text| IdeaDocument::parse(text).with_context(|| format!("{name} cannot be read")))
            .transpose()
    }

    /// Returns false, without writing, when the file is no longer as it was read.
    fn write_document(
        &self,
        name: &str,
        before: Option<&IdeaDocument>,
        after: Option<&IdeaDocument>,
    ) -> Result<bool> {
        let Some(after) = after.filter(|after| Some(*after) != before) else {
            return Ok(true);
        };
        if self.read_text(name)?.as_deref() != before.map(IdeaDocument::text) {
            return Ok(false);
        }
        self.create_directory()?;
        let mut file = tempfile::Builder::new()
            .prefix(".feather-")
            .tempfile_in(&self.directory)
            .with_context(|| format!("{name} cannot be written"))?;
        file.write_all(after.text().as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(self.directory.join(name))
            .with_context(|| format!("{name} cannot be written"))?;
        Ok(true)
    }

    fn create_directory(&self) -> Result<()> {
        if self.directory.is_dir() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.directory).context("The .idea folder cannot be made")?;
        // Keeps the user names in `dataSources.local.xml` out of the repository.
        std::fs::write(self.directory.join(".gitignore"), NEW_FOLDER_GITIGNORE)
            .context(".idea/.gitignore cannot be written")
    }
}

fn document(document: &mut Option<IdeaDocument>) -> Result<&mut IdeaDocument> {
    if document.is_none() {
        *document = Some(IdeaDocument::new_project()?);
    }
    document.as_mut().context("the document is missing")
}

fn search_path(url: &JdbcUrl) -> Vec<String> {
    if url.engine() != Engine::PostgreSql {
        return Vec::new();
    }
    url.parameter("currentSchema")
        .iter()
        .flat_map(|schemas| schemas.split(','))
        .map(|schema| schema.trim().trim_matches('"').to_string())
        .filter(|schema| !schema.is_empty())
        .collect()
}

fn sources_in<'a, 'input>(component: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    element_children(component).filter(|child| child.has_tag_name("data-source"))
}

fn child<'a, 'input>(parent: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    element_children(parent).find(|child| child.has_tag_name(name))
}

fn child_text(parent: Node, name: &str) -> Option<String> {
    child(parent, name).map(|child| element_text(child).trim().to_string())
}

fn ssh_config<'a, 'input>(component: Node<'a, 'input>, id: &str) -> Option<Node<'a, 'input>> {
    element_children(child(component, "configs")?)
        .find(|config| config.has_tag_name("sshConfig") && config.attribute("id") == Some(id))
}

fn source_path(document: &IdeaDocument, component: &str, id: &str) -> Result<Option<ElementPath>> {
    let tree = document.tree()?;
    Ok(
        find_component(tree.root_element(), component).and_then(|component| {
            sources_in(component)
                .find(|source| source.attribute("uuid") == Some(id))
                .map(ElementPath::of)
        }),
    )
}

fn node_at<'a, 'input>(root: Node<'a, 'input>, path: &ElementPath) -> Option<Node<'a, 'input>> {
    root.descendants()
        .filter(Node::is_element)
        .find(|node| ElementPath::of(*node) == *path)
}

fn child_path(
    document: &IdeaDocument,
    parent: &ElementPath,
    name: &str,
) -> Result<Option<ElementPath>> {
    let tree = document.tree()?;
    Ok(node_at(tree.root_element(), parent)
        .and_then(|parent| child(parent, name))
        .map(ElementPath::of))
}

fn set_child_text(
    document: &mut IdeaDocument,
    parent: &ElementPath,
    name: &str,
    text: Option<&str>,
) -> Result<()> {
    match (child_path(document, parent, name)?, text) {
        (Some(child), Some(text)) => document.set_text(&child, text, TextForm::Escaped),
        (Some(child), None) => document.remove_element(&child),
        (None, None) => Ok(()),
        (None, Some(text)) => {
            document.add_element(parent, &NewElement::new(name).text(text, TextForm::Escaped))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HostAddress;

    const SHARED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="DataSourceManagerImpl" format="xml" multifile-model="true">
    <data-source source="LOCAL" name="shop" read-only="true" uuid="id-1">
      <driver-ref>postgresql</driver-ref>
      <synchronize>true</synchronize>
      <!-- keep me -->
      <jdbc-driver>org.postgresql.Driver</jdbc-driver>
      <jdbc-url>jdbc:postgresql://db.example.com:5433/shop?ApplicationName=x&amp;currentSchema=a,b</jdbc-url>
      <time-zone>UTC</time-zone>
      <unknown><inner a='1'/></unknown>
    </data-source>
    <data-source source="LOCAL" name="files" uuid="id-2">
      <driver-ref>sqlite.xerial</driver-ref>
      <jdbc-url>jdbc:sqlite:$PROJECT_DIR$/data/shop.db</jdbc-url>
    </data-source>
    <data-source source="LOCAL" name="other" uuid="id-3">
      <driver-ref>oracle</driver-ref>
      <jdbc-url>jdbc:oracle:thin:@h:1521:x</jdbc-url>
    </data-source>
    <data-source source="LOCAL" name="roach" uuid="id-4">
      <driver-ref>cockroach</driver-ref>
      <jdbc-url>jdbc:postgresql://h/d</jdbc-url>
    </data-source>
  </component>
</project>"#;

    const LOCAL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="dataSourceStorageLocal" created-in="IU-1">
    <data-source name="shop" uuid="id-1">
      <database-info product="x" />
      <secret-storage>master_key</secret-storage>
      <user-name>anna</user-name>
      <schema-mapping />
      <ssh-properties>
        <enabled>true</enabled>
        <ssh-config-id>ssh-1</ssh-config-id>
      </ssh-properties>
      <ssl-config use-system-store="true">
        <ca-cert>$PROJECT_DIR$/ca.pem</ca-cert>
        <enabled>true</enabled>
        <mode>VERIFY_CA</mode>
      </ssl-config>
    </data-source>
  </component>
</project>"#;

    const SSH: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="SshConfigs">
    <configs>
      <sshConfig authType="KEY_PAIR" host="jump.example.com" id="ssh-1" keyPath="$USER_HOME$/.ssh/id" port="2222" nameFormat="DESCRIPTIVE" username="bob" />
    </configs>
  </component>
</project>"#;

    fn documents() -> DataSourceDocuments {
        DataSourceDocuments {
            shared: Some(IdeaDocument::parse(SHARED).unwrap()),
            local: Some(IdeaDocument::parse(LOCAL).unwrap()),
            ssh: Some(IdeaDocument::parse(SSH).unwrap()),
            macros: PathMacros {
                project_directory: Some("/work/app".into()),
                module_directory: None,
                user_home: Some("/home/anna".into()),
            },
        }
    }

    fn settings(documents: &DataSourceDocuments, id: &str) -> ConnectionSettings {
        let source = documents
            .data_sources()
            .unwrap()
            .into_iter()
            .find(|source| source.id == id)
            .unwrap();
        match source.support {
            Support::Supported(settings) => settings,
            Support::Unsupported(reason) => panic!("{reason}"),
        }
    }

    fn text(document: &Option<IdeaDocument>) -> &str {
        document.as_ref().unwrap().text()
    }

    #[test]
    fn data_sources_are_put_together_from_their_files() {
        let documents = documents();
        let shop = settings(&documents, "id-1");
        assert_eq!(shop.engine, Engine::PostgreSql);
        assert_eq!(
            shop.location,
            Location::Server {
                hosts: vec![HostAddress::new("db.example.com", Some(5433))],
                database: Some("shop".into()),
            }
        );
        assert_eq!(shop.user.as_deref(), Some("anna"));
        assert!(shop.read_only);
        assert_eq!(shop.time_zone.as_deref(), Some("UTC"));
        assert_eq!(shop.search_path, ["a", "b"]);
        assert_eq!(shop.tls.mode, TlsMode::VerifyAuthority);
        assert_eq!(shop.tls.authority_file, Some("/work/app/ca.pem".into()));
        assert_eq!(
            shop.ssh,
            Some(SshSettings {
                config_id: Some("ssh-1".into()),
                host: "jump.example.com".into(),
                port: Some(2222),
                user: Some("bob".into()),
                key_file: Some("/home/anna/.ssh/id".into()),
            })
        );
        assert_eq!(
            settings(&documents, "id-2").location,
            Location::File("/work/app/data/shop.db".into())
        );
    }

    #[test]
    fn other_databases_are_listed_and_never_changed() {
        let mut documents = documents();
        for (id, name) in [("id-3", "oracle"), ("id-4", "CockroachDB")] {
            let sources = documents.data_sources().unwrap();
            let source = sources.iter().find(|source| source.id == id).unwrap();
            let Support::Unsupported(reason) = &source.support else {
                panic!("{id} is supported");
            };
            assert!(reason.contains(name), "{reason}");
            let new = ConnectionSettings::new(Engine::PostgreSql, Location::Memory);
            assert!(documents.save(Some(id), "x", &new).is_err());
        }
        assert_eq!(text(&documents.shared), SHARED);
    }

    #[test]
    fn saving_without_a_change_changes_no_byte() {
        let mut documents = documents();
        let shop = settings(&documents, "id-1");
        documents.save(Some("id-1"), "shop", &shop).unwrap();
        assert_eq!(text(&documents.shared), SHARED);
        assert_eq!(text(&documents.local), LOCAL);
        assert_eq!(text(&documents.ssh), SSH);
    }

    #[test]
    fn a_change_touches_only_its_own_elements() {
        let mut documents = documents();
        let mut shop = settings(&documents, "id-1");
        shop.location = Location::Server {
            hosts: vec![HostAddress::new("new.example.com", None)],
            database: Some("shop".into()),
        };
        shop.user = Some("eve".into());
        shop.read_only = false;
        shop.time_zone = None;
        shop.tls.mode = TlsMode::VerifyFull;
        documents.save(Some("id-1"), "shop & co", &shop).unwrap();
        assert_eq!(settings(&documents, "id-1"), shop);
        assert_eq!(
            text(&documents.shared),
            SHARED
                .replace("name=\"shop\" read-only=\"true\"", "name=\"shop &amp; co\"")
                .replace("db.example.com:5433", "new.example.com")
                .replace("      <time-zone>UTC</time-zone>\n", "")
        );
        assert_eq!(
            text(&documents.local),
            LOCAL
                .replace("name=\"shop\"", "name=\"shop &amp; co\"")
                .replace(">anna<", ">eve<")
                .replace("VERIFY_CA", "VERIFY_FULL")
        );
        assert_eq!(text(&documents.ssh), SSH);
    }

    #[test]
    fn a_new_data_source_can_be_read_again() {
        let mut documents = DataSourceDocuments {
            macros: documents().macros,
            ..DataSourceDocuments::default()
        };
        assert_eq!(documents.data_sources().unwrap(), []);
        let mut new = ConnectionSettings::new(
            Engine::MySql,
            Location::Server {
                hosts: vec![HostAddress::new("db.example.com", Some(3307))],
                database: Some("shop".into()),
            },
        );
        new.user = Some("anna".into());
        new.read_only = true;
        new.tls.client_certificate_file = Some("/work/app/client.pem".into());
        new.tls.client_key_file = Some("/work/app/client.key".into());
        new.ssh = Some(SshSettings {
            config_id: None,
            host: "jump".into(),
            port: Some(22),
            user: None,
            key_file: None,
        });
        let id = documents.save(None, "shop", &new).unwrap();
        let read = settings(&documents, &id);
        let ssh = read.ssh.clone().unwrap();
        assert!(ssh.config_id.is_some());
        assert_eq!(ssh.host, "jump");
        assert_eq!(
            read,
            ConnectionSettings {
                ssh: Some(ssh),
                ..new
            }
        );
        assert!(text(&documents.shared).contains("jdbc:mysql://db.example.com:3307/shop"));
        assert!(text(&documents.local).contains("$PROJECT_DIR$/client.pem"));

        for mode in TlsMode::ALL {
            let mut changed = read.clone();
            changed.tls.mode = mode;
            documents.save(Some(&id), "shop", &changed).unwrap();
            assert_eq!(settings(&documents, &id).tls.mode, mode);
        }

        documents.remove(&id).unwrap();
        assert_eq!(documents.data_sources().unwrap(), []);
    }

    #[test]
    fn sqlite_paths_stay_relative_to_the_project() {
        let mut documents = documents();
        let mut files = settings(&documents, "id-2");
        files.location = Location::File("/work/app/data/other.db".into());
        documents.save(Some("id-2"), "files", &files).unwrap();
        assert_eq!(
            text(&documents.shared),
            SHARED.replace("data/shop.db", "data/other.db")
        );
    }

    #[test]
    fn dialects_of_files() {
        let mut document = IdeaDocument::new_project().unwrap();
        set_dialect(&mut document, "PROJECT", Some("MySQL")).unwrap();
        set_dialect(&mut document, "file://$PROJECT_DIR$/db", Some("PostgreSQL")).unwrap();
        set_dialect(
            &mut document,
            "file://$PROJECT_DIR$/db/a.sql",
            Some("Oracle"),
        )
        .unwrap();
        let mappings = dialect_mappings(&document).unwrap();
        let macros = documents().macros;
        let of = |path| dialect_of_file(&mappings, &macros, path);
        assert_eq!(of("/work/app/x.sql"), Some("MySQL"));
        assert_eq!(of("/work/app/db/x.sql"), Some("PostgreSQL"));
        assert_eq!(of("/work/app/db/a.sql"), Some("Oracle"));
        assert_eq!(of("/work/app/db2/a.sql"), Some("MySQL"));
        assert_eq!(Engine::from_dialect_name("Oracle"), None);

        set_dialect(&mut document, "PROJECT", None).unwrap();
        let mappings = dialect_mappings(&document).unwrap();
        assert_eq!(dialect_of_file(&mappings, &macros, "/work/app/x.sql"), None);
    }

    #[test]
    fn the_store_works_on_the_newest_files() {
        let project = tempfile::tempdir().unwrap();
        let directory = project.path().join(".idea");
        let store = DataSourceStore::new(&directory, None);
        assert_eq!(store.load().unwrap(), []);
        let new =
            ConnectionSettings::new(Engine::Sqlite, Location::File(project.path().join("a.db")));
        let first = store.save(None, "first", &new).unwrap();
        let second = store.save(None, "second", &new).unwrap();
        assert!(
            std::fs::read_to_string(directory.join(".gitignore"))
                .unwrap()
                .contains("dataSources.local.xml")
        );

        let shared = std::fs::read_to_string(directory.join("dataSources.xml")).unwrap();
        assert!(shared.contains("jdbc:sqlite:$PROJECT_DIR$/a.db"));
        // Somebody else changes the file between two changes of Feather.
        std::fs::write(
            directory.join("dataSources.xml"),
            shared.replace("name=\"second\"", "name=\"renamed\""),
        )
        .unwrap();
        store.remove(&first).unwrap();
        let sources = store.load().unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources
                .first()
                .map(|source| (source.id.as_str(), source.name.as_str())),
            Some((second.as_str(), "renamed"))
        );

        std::fs::write(directory.join("dataSources.xml"), "<project>").unwrap();
        assert!(store.save(None, "third", &new).is_err());
        assert_eq!(
            std::fs::read_to_string(directory.join("dataSources.xml")).unwrap(),
            "<project>"
        );
        let leftovers = std::fs::read_dir(&directory)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".feather-")
            })
            .count();
        assert_eq!(leftovers, 0);
    }
}
