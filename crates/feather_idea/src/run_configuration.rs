//! The run configurations of `.idea/workspace.xml`, `.idea/runConfigurations` and `.run`. The
//! formats are those of `RunnerAndConfigurationSettingsImpl` and of the plugins of each type.

use crate::document::{ElementPath, IdeaDocument, NewElement, element_children, resolve};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use roxmltree::Node;
use std::{collections::BTreeMap, fmt};

/// The root of a file with run configurations. It takes the place of `project` there.
const PROJECT_FILE_COMPONENT: &str = "ProjectRunConfigurationManager";
const WORKSPACE_COMPONENT: &str = "RunManager";
const FILE_SCHEME: &str = "file://";
const PYTHON_PARENT_ENVIRONMENT: &str = "PARENT_ENVS";
const CONFIGURATION_STEP: &str = "RunConfigurationTask";
/// A step of Feather's own. JetBrains IDEs keep steps that they do not know.
const TASK_STEP: &str = "FeatherTask";
const TASK_LABEL: &str = "task";
const SHOW_TOOL_WINDOW: &str = "activateToolWindowBeforeRun";
const FOCUS_TOOL_WINDOW: &str = "focusToolWindowBeforeRun";
/// The elements that JetBrains writes after the fields.
const TRAILING_ELEMENTS: &[&str] = &["envs", "EXTENSION", "toRun", "method"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RunConfigurationKind {
    Cargo,
    Python,
    Node,
    Npm,
    Shell,
    GoBuild,
    GoTest,
    Compound,
}

/// Where a value is inside the `configuration` element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldPlace {
    Attribute,
    /// `<option name="field" value="…" />`
    Option,
    /// `<field value="…" />`
    Element,
    /// `<field><item value="…" /></field>`, joined like program parameters.
    Items(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldFormat {
    Text,
    Path,
    /// A path that the file stores as a `file://` URL.
    FileUrl,
    Toggle,
    /// Each stored value with its label.
    Choice(&'static [(&'static str, &'static str)]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    /// Empty for a value that Feather reads and does not offer to change.
    pub label: &'static str,
    pub place: FieldPlace,
    pub format: FieldFormat,
    /// What JetBrains uses when the file does not hold the field.
    pub default: &'static str,
}

const fn field(
    name: &'static str,
    label: &'static str,
    place: FieldPlace,
    format: FieldFormat,
    default: &'static str,
) -> Field {
    Field {
        name,
        label,
        place,
        format,
        default,
    }
}

const fn hidden(name: &'static str, place: FieldPlace, default: &'static str) -> Field {
    field(name, "", place, FieldFormat::Text, default)
}

use FieldFormat::{Choice, FileUrl, Path, Text, Toggle};
use FieldPlace::{Attribute, Element, Items, Option as OptionElement};

const CARGO_FIELDS: &[Field] = &[
    field("command", "Command", OptionElement, Text, "run"),
    field(
        "workingDirectory",
        "Working Directory",
        OptionElement,
        FileUrl,
        "",
    ),
    field(
        "channel",
        "Channel",
        OptionElement,
        Choice(&[
            ("DEFAULT", "Default"),
            ("STABLE", "Stable"),
            ("BETA", "Beta"),
            ("NIGHTLY", "Nightly"),
            ("DEV", "Dev"),
        ]),
        "DEFAULT",
    ),
    field(
        "allFeatures",
        "Use All Features in Tests and Benchmarks",
        OptionElement,
        Toggle,
        "false",
    ),
    field(
        "backtrace",
        "Backtrace",
        OptionElement,
        Choice(&[("NO", "No"), ("SHORT", "Short"), ("FULL", "Full")]),
        "SHORT",
    ),
    hidden("buildProfileId", OptionElement, ""),
    hidden("withSudo", OptionElement, "false"),
    hidden("isRedirectInput", OptionElement, "false"),
    hidden("redirectInputPath", OptionElement, ""),
];

const PYTHON_FIELDS: &[Field] = &[
    field("SCRIPT_NAME", "Script or Module", OptionElement, Path, ""),
    field(
        "MODULE_MODE",
        "Run a Module Instead of a Script",
        OptionElement,
        Toggle,
        "false",
    ),
    field("PARAMETERS", "Parameters", OptionElement, Text, ""),
    field(
        "SDK_HOME",
        "Interpreter (Empty: That of the Project)",
        OptionElement,
        Path,
        "",
    ),
    field(
        "INTERPRETER_OPTIONS",
        "Interpreter Options",
        OptionElement,
        Text,
        "",
    ),
    field(
        "WORKING_DIRECTORY",
        "Working Directory",
        OptionElement,
        Path,
        "",
    ),
    field(
        "ADD_CONTENT_ROOTS",
        "Add Content Roots to PYTHONPATH",
        OptionElement,
        Toggle,
        "true",
    ),
    field(
        "ADD_SOURCE_ROOTS",
        "Add Source Roots to PYTHONPATH",
        OptionElement,
        Toggle,
        "true",
    ),
    hidden("IS_MODULE_SDK", OptionElement, "false"),
    hidden("ENV_FILES", OptionElement, ""),
    hidden("REDIRECT_INPUT", OptionElement, "false"),
    hidden("INPUT_FILE", OptionElement, ""),
];

const NODE_FIELDS: &[Field] = &[
    field("path-to-js-file", "File", Attribute, Path, ""),
    field(
        "application-parameters",
        "Application Parameters",
        Attribute,
        Text,
        "",
    ),
    field("node-parameters", "Node Parameters", Attribute, Text, ""),
    field(
        "path-to-node",
        "Node Interpreter (“project”: from PATH)",
        Attribute,
        Path,
        "project",
    ),
    field("working-dir", "Working Directory", Attribute, Path, ""),
];

const NPM_FIELDS: &[Field] = &[
    field("package-json", "package.json", Element, Path, ""),
    field("command", "Command", Element, Text, "run"),
    field("scripts", "Scripts", Items("script"), Text, ""),
    field("arguments", "Arguments", Element, Text, ""),
    field("node-options", "Node Options", Element, Text, ""),
    field(
        "package-manager",
        "Package Manager (Empty: npm)",
        Element,
        Text,
        "",
    ),
    hidden("node-interpreter", Element, "project"),
];

const SHELL_FIELDS: &[Field] = &[
    field(
        "EXECUTE_SCRIPT_FILE",
        "Run a File Instead of the Script Text",
        OptionElement,
        Toggle,
        "true",
    ),
    field("SCRIPT_PATH", "Script File", OptionElement, Path, ""),
    field("SCRIPT_OPTIONS", "Script Options", OptionElement, Text, ""),
    field("SCRIPT_TEXT", "Script Text", OptionElement, Text, ""),
    field(
        "SCRIPT_WORKING_DIRECTORY",
        "Working Directory",
        OptionElement,
        Path,
        "",
    ),
    field("INTERPRETER_PATH", "Interpreter", OptionElement, Path, ""),
    field(
        "INTERPRETER_OPTIONS",
        "Interpreter Options",
        OptionElement,
        Text,
        "",
    ),
    hidden("SCRIPT_TEXT_SHELL", OptionElement, ""),
];

const GO_KINDS: FieldFormat = Choice(&[
    ("PACKAGE", "Package"),
    ("DIRECTORY", "Directory"),
    ("FILE", "File"),
]);

const GO_BUILD_FIELDS: &[Field] = &[
    field("kind", "Run Kind", Element, GO_KINDS, "PACKAGE"),
    field("package", "Package Path", Element, Text, ""),
    field("directory", "Directory", Element, Path, ""),
    field("filePath", "File", Element, Path, ""),
    field("working_directory", "Working Directory", Element, Path, ""),
    field("go_parameters", "Go Tool Arguments", Element, Text, ""),
    field("parameters", "Program Arguments", Element, Text, ""),
    hidden("sudo", Element, "false"),
];

const GO_TEST_FIELDS: &[Field] = &[
    field(
        "framework",
        "Test Framework",
        Element,
        Choice(&[
            ("gotest", "Tests"),
            ("gobench", "Benchmarks"),
            ("go test -fuzz", "Fuzzing"),
        ]),
        "gotest",
    ),
    field("kind", "Test Kind", Element, GO_KINDS, "PACKAGE"),
    field("package", "Package Path", Element, Text, ""),
    field("directory", "Directory", Element, Path, ""),
    field("filePath", "File", Element, Path, ""),
    field("pattern", "Pattern", Element, Text, ""),
    field("working_directory", "Working Directory", Element, Path, ""),
    field("go_parameters", "Go Tool Arguments", Element, Text, ""),
    field("parameters", "Program Arguments", Element, Text, ""),
    hidden("sudo", Element, "false"),
];

impl RunConfigurationKind {
    pub const ALL: [Self; 8] = [
        Self::Cargo,
        Self::Python,
        Self::Node,
        Self::Npm,
        Self::Shell,
        Self::GoBuild,
        Self::GoTest,
        Self::Compound,
    ];

    pub fn type_id(self) -> &'static str {
        match self {
            Self::Cargo => "CargoCommandRunConfiguration",
            Self::Python => "PythonConfigurationType",
            Self::Node => "NodeJSConfigurationType",
            Self::Npm => "js.build_tools.npm",
            Self::Shell => "ShConfigurationType",
            Self::GoBuild => "GoApplicationRunConfiguration",
            Self::GoTest => "GoTestRunConfiguration",
            Self::Compound => "CompoundRunConfigurationType",
        }
    }

    fn factory_name(self) -> Option<&'static str> {
        match self {
            Self::Cargo => Some("Cargo Command"),
            Self::Python => Some("Python"),
            Self::GoBuild => Some("Go Application"),
            Self::GoTest => Some("Go Test"),
            Self::Node | Self::Npm | Self::Shell | Self::Compound => None,
        }
    }

    /// JetBrains' name of the type, which is also the first part of the ids in `RunManager`.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cargo => "Cargo",
            Self::Python => "Python",
            Self::Node => "Node.js",
            Self::Npm => "npm",
            Self::Shell => "Shell Script",
            Self::GoBuild => "Go Build",
            Self::GoTest => "Go Test",
            Self::Compound => "Compound",
        }
    }

    /// The type of a `configuration` element. A type can have factories that Feather does not know,
    /// which are other kinds of configurations.
    pub fn from_type(type_id: &str, factory_name: Option<&str>) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| {
            kind.type_id() == type_id
                && (factory_name.is_none()
                    || kind.factory_name().is_none()
                    || factory_name == kind.factory_name())
        })
    }

    pub fn fields(self) -> &'static [Field] {
        match self {
            Self::Cargo => CARGO_FIELDS,
            Self::Python => PYTHON_FIELDS,
            Self::Node => NODE_FIELDS,
            Self::Npm => NPM_FIELDS,
            Self::Shell => SHELL_FIELDS,
            Self::GoBuild => GO_BUILD_FIELDS,
            Self::GoTest => GO_TEST_FIELDS,
            Self::Compound => &[],
        }
    }

    fn field(self, name: &str) -> Option<&'static Field> {
        self.fields().iter().find(|field| field.name == name)
    }
}

/// How one configuration names another one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConfigurationReference {
    pub type_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeforeLaunchStep {
    RunConfiguration(ConfigurationReference),
    /// A task of the project or of the user, by its label.
    Task(String),
    /// The tool that the configuration starts does this itself.
    DoneByTool,
    /// A step that Feather cannot do.
    Unknown(UnknownStep),
}

#[derive(Clone, PartialEq, Eq)]
pub struct UnknownStep {
    /// The name to show.
    pub name: String,
    /// All that the step's element holds, written in one way whatever the layout of its file is.
    /// Two steps with the same name are not the same step, and the user must lose only the one that
    /// was removed.
    content: String,
}

/// What a step holds can be a secret, so it stays out of every log.
impl fmt::Debug for UnknownStep {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("UnknownStep")
            .field(&self.name)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Environment {
    /// In the order of the file.
    pub variables: Vec<(String, String)>,
    pub inherits: bool,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            variables: Vec::new(),
            inherits: true,
        }
    }
}

/// The values can be secrets, so they stay out of every log.
impl fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self
            .variables
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        formatter
            .debug_struct("Environment")
            .field("names", &names)
            .field("inherits", &self.inherits)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunConfiguration {
    pub name: String,
    pub type_id: String,
    /// `None` for a type that Feather cannot run.
    pub kind: Option<RunConfigurationKind>,
    pub folder: Option<String>,
    pub is_temporary: bool,
    pub allows_parallel_runs: bool,
    pub shows_tool_window: bool,
    pub focuses_tool_window: bool,
    /// Only what the file holds.
    values: BTreeMap<&'static str, String>,
    pub environment: Environment,
    /// What a compound starts.
    pub members: Vec<ConfigurationReference>,
    pub before_launch: Vec<BeforeLaunchStep>,
    /// Why Feather cannot run this configuration although it knows the type.
    pub obstacle: Option<&'static str>,
}

impl RunConfiguration {
    pub fn new(kind: RunConfigurationKind, name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            type_id: kind.type_id().to_string(),
            kind: Some(kind),
            folder: None,
            is_temporary: false,
            allows_parallel_runs: false,
            shows_tool_window: true,
            focuses_tool_window: false,
            values: BTreeMap::new(),
            environment: Environment::default(),
            members: Vec::new(),
            before_launch: Vec::new(),
            obstacle: None,
        }
    }

    pub fn reference(&self) -> ConfigurationReference {
        ConfigurationReference {
            type_id: self.type_id.clone(),
            name: self.name.clone(),
        }
    }

    /// The value of a field, or JetBrains' default for it.
    pub fn value(&self, name: &str) -> &str {
        match self.values.get(name) {
            Some(value) => value,
            None => self
                .kind
                .and_then(|kind| kind.field(name))
                .map_or("", |field| field.default),
        }
    }

    pub fn is_on(&self, name: &str) -> bool {
        self.value(name) == "true"
    }

    /// Does nothing for a field that the type does not have.
    pub fn set_value(&mut self, name: &str, value: impl Into<String>) {
        let value: String = value.into();
        let Some(field) = self.kind.and_then(|kind| kind.field(name)) else {
            return;
        };
        if self.value(name) == value {
            return;
        }
        // PyCharm looks at the interpreter only when it is told not to use the project's.
        if field.name == "SDK_HOME" {
            self.values
                .insert("IS_MODULE_SDK", value.is_empty().to_string());
        }
        self.values.insert(field.name, value);
    }
}

impl RunConfiguration {
    /// What differs between `base` and this configuration, on top of `current`.
    pub fn rebased(&self, base: &Self, current: &Self) -> Self {
        let mut rebased = current.clone();
        for field in self
            .kind
            .map(RunConfigurationKind::fields)
            .unwrap_or_default()
        {
            let value = self.value(field.name);
            if value != base.value(field.name) {
                rebased.values.insert(field.name, value.to_string());
            }
        }
        if self.name != base.name {
            rebased.name.clone_from(&self.name);
        }
        if self.folder != base.folder {
            rebased.folder.clone_from(&self.folder);
        }
        if self.is_temporary != base.is_temporary {
            rebased.is_temporary = self.is_temporary;
        }
        if self.allows_parallel_runs != base.allows_parallel_runs {
            rebased.allows_parallel_runs = self.allows_parallel_runs;
        }
        if self.shows_tool_window != base.shows_tool_window {
            rebased.shows_tool_window = self.shows_tool_window;
        }
        if self.focuses_tool_window != base.focuses_tool_window {
            rebased.focuses_tool_window = self.focuses_tool_window;
        }
        if self.members != base.members {
            rebased.members.clone_from(&self.members);
        }
        if self.before_launch != base.before_launch {
            rebased.before_launch.clone_from(&self.before_launch);
        }
        if self.environment.inherits != base.environment.inherits {
            rebased.environment.inherits = self.environment.inherits;
        }
        rebased.environment.variables.retain(|(name, _)| {
            variable(&self.environment, name).is_some()
                || variable(&base.environment, name).is_none()
        });
        for (name, value) in &self.environment.variables {
            if variable(&base.environment, name) == Some(value.as_str()) {
                continue;
            }
            let variables = &mut rebased.environment.variables;
            match variables.iter_mut().find(|(other, _)| other == name) {
                Some((_, other)) => other.clone_from(value),
                None => variables.push((name.clone(), value.clone())),
            }
        }
        rebased
    }
}

pub struct FoundConfiguration {
    pub path: ElementPath,
    pub configuration: RunConfiguration,
}

/// What `RunManager` says about all configurations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunManagerState {
    /// `<name of the type>.<name of the configuration>`
    pub selected: Option<String>,
}

pub fn run_manager_state(document: &IdeaDocument) -> Result<RunManagerState> {
    let Some(path) = document.component(WORKSPACE_COMPONENT)? else {
        return Ok(RunManagerState::default());
    };
    let tree = document.tree()?;
    Ok(RunManagerState {
        selected: resolve(&tree, &path)?
            .attribute("selected")
            .map(str::to_string),
    })
}

/// The configurations of a file of any of the three places. Templates are left out, and so is a
/// second configuration with the same type and name, which JetBrains could not tell apart either.
pub fn run_configurations(document: &IdeaDocument) -> Result<Vec<FoundConfiguration>> {
    let Some(container) = container(document)? else {
        return Ok(Vec::new());
    };
    let tree = document.tree()?;
    let mut found: Vec<FoundConfiguration> = Vec::new();
    for element in element_children(resolve(&tree, &container)?) {
        if !element.has_tag_name("configuration") || is_true(element.attribute("default")) {
            continue;
        }
        let Some(configuration) = read_configuration(element) else {
            continue;
        };
        let reference = configuration.reference();
        if found
            .iter()
            .all(|other| other.configuration.reference() != reference)
        {
            found.push(FoundConfiguration {
                path: ElementPath::of(element),
                configuration,
            });
        }
    }
    Ok(found)
}

pub fn find_configuration(
    document: &IdeaDocument,
    reference: &ConfigurationReference,
) -> Result<Option<FoundConfiguration>> {
    Ok(run_configurations(document)?
        .into_iter()
        .find(|found| found.configuration.reference() == *reference))
}

/// The text of a new file of `.run` or `.idea/runConfigurations`, without a configuration.
pub fn new_configuration_file() -> Result<IdeaDocument> {
    IdeaDocument::create(&NewElement::new("component").attribute("name", PROJECT_FILE_COMPONENT))
}

/// Fails for a file that has a configuration of the same type and name.
pub fn add_configuration(
    document: &mut IdeaDocument,
    configuration: &RunConfiguration,
) -> Result<()> {
    ensure_new(document, &configuration.reference())?;
    let element = new_element(configuration)?;
    let container = find_or_create_container(document)?;
    let index = new_configuration_index(document, &container)?;
    document.insert_element(&container, index, &element)?;
    Ok(())
}

/// Adds a configuration that the user made from the template of its type. The template's element is
/// copied, so that a new configuration has also what Feather does not know about, and then gets the
/// values of `configuration`. Without a template in `templates` it is written from the values alone.
pub fn add_configuration_from_template(
    document: &mut IdeaDocument,
    templates: &IdeaDocument,
    configuration: &RunConfiguration,
) -> Result<()> {
    let kind = configuration
        .kind
        .context("Feather does not write a run configuration that it cannot run")?;
    let Some((template, _)) = find_template(templates, kind)? else {
        return add_configuration(document, configuration);
    };
    ensure_new(document, &configuration.reference())?;
    let container = find_or_create_container(document)?;
    let path = document.copy_element(&container, templates, &template)?;
    document.set_attribute(&path, "name", &configuration.name)?;
    document.remove_attribute(&path, "default")?;
    document.remove_attribute(&path, "nameIsGenerated")?;
    document.remove_attribute(&path, "temporary")?;
    let current = {
        let tree = document.tree()?;
        read_configuration(resolve(&tree, &path)?)
            .context("the new configuration cannot be read")?
    };
    write_changes(document, &path, kind, &current, &current, configuration)
}

fn find_template(
    document: &IdeaDocument,
    kind: RunConfigurationKind,
) -> Result<Option<(ElementPath, RunConfiguration)>> {
    let Some(container) = container(document)? else {
        return Ok(None);
    };
    let tree = document.tree()?;
    Ok(element_children(resolve(&tree, &container)?)
        .filter(|element| is_template(element))
        .find_map(|element| {
            let configuration = read_unnamed_configuration(element)?;
            (configuration.kind == Some(kind)).then(|| (ElementPath::of(element), configuration))
        }))
}

/// Copies a configuration with everything in it, also what Feather does not know.
pub fn copy_configuration(
    document: &mut IdeaDocument,
    source: &IdeaDocument,
    reference: &ConfigurationReference,
) -> Result<()> {
    ensure_new(document, reference)?;
    let found = find_configuration(source, reference)?.context(missing(&reference.name))?;
    let container = find_or_create_container(document)?;
    let path = document.copy_element(&container, source, &found.path)?;
    // Only a configuration in `workspace.xml` can be temporary, and saving it ends that.
    document.remove_attribute(&path, "temporary")
}

/// The same under another name, also into the file that it comes from.
pub fn copy_configuration_as(
    document: &mut IdeaDocument,
    source: &IdeaDocument,
    reference: &ConfigurationReference,
    new_name: &str,
) -> Result<()> {
    ensure_new(
        document,
        &ConfigurationReference {
            type_id: reference.type_id.clone(),
            name: new_name.to_string(),
        },
    )?;
    let found = find_configuration(source, reference)?.context(missing(&reference.name))?;
    let container = find_or_create_container(document)?;
    let path = document.copy_element(&container, source, &found.path)?;
    document.set_attribute(&path, "name", new_name)?;
    document.remove_attribute(&path, "nameIsGenerated")?;
    document.remove_attribute(&path, "temporary")
}

pub fn remove_configuration(
    document: &mut IdeaDocument,
    reference: &ConfigurationReference,
) -> Result<()> {
    let found = find_configuration(document, reference)?.context(missing(&reference.name))?;
    document.remove_element(&found.path)
}

/// Writes what differs between `base`, which the user started from, and `edited`. The file may have
/// changed since: what only the file changed stays, and a value that both changed is an error.
pub fn update_configuration(
    document: &mut IdeaDocument,
    base: &RunConfiguration,
    edited: &RunConfiguration,
) -> Result<()> {
    let kind = base
        .kind
        .context("Feather does not change a run configuration that it cannot run")?;
    let found = find_configuration(document, &base.reference())?.context(missing(&base.name))?;
    let change = write_changes(
        document,
        &found.path,
        kind,
        base,
        &found.configuration,
        edited,
    );
    change.map_err(|error| match error.downcast::<Conflicts>() {
        Ok(conflicts) => anyhow!(
            "“{}” was changed in the file at the same time: {}. Nothing was saved.",
            base.name,
            conflicts.0.join(", ")
        ),
        Err(error) => error,
    })
}

/// What JetBrains IDEs call a template: the values that a new configuration of a type starts with.
/// It has no name.
pub fn configuration_templates(document: &IdeaDocument) -> Result<Vec<RunConfiguration>> {
    let Some(container) = container(document)? else {
        return Ok(Vec::new());
    };
    let tree = document.tree()?;
    Ok(element_children(resolve(&tree, &container)?)
        .filter(|element| is_template(element))
        .filter_map(read_unnamed_configuration)
        .filter(|configuration| configuration.kind.is_some())
        .collect())
}

fn is_template(element: &Node) -> bool {
    element.has_tag_name("configuration") && is_true(element.attribute("default"))
}

/// Writes what differs between `base` and `edited` into the template of its type, which is added when
/// the file has none.
pub fn update_template(
    document: &mut IdeaDocument,
    base: &RunConfiguration,
    edited: &RunConfiguration,
) -> Result<()> {
    let kind = base
        .kind
        .context("Feather does not change a template of a type that it cannot run")?;
    let container = find_or_create_container(document)?;
    let (path, current) = match find_template(document, kind)? {
        Some(found) => found,
        None => {
            let mut element = NewElement::new("configuration")
                .attribute("default", "true")
                .attribute("type", kind.type_id());
            if let Some(factory_name) = kind.factory_name() {
                element = element.attribute("factoryName", factory_name);
            }
            let element = element.child(NewElement::new("method").attribute("v", "2"));
            document.insert_element(&container, 0, &element)?;
            find_template(document, kind)?.context("the new template cannot be read")?
        }
    };
    write_changes(document, &path, kind, base, &current, edited).map_err(|error| {
        match error.downcast::<Conflicts>() {
            Ok(conflicts) => anyhow!(
                "The template “{}” was changed in the file at the same time: {}. Nothing was saved.",
                kind.display_name(),
                conflicts.0.join(", ")
            ),
            Err(error) => error,
        }
    })
}

/// The labels of the values that the file and the user changed both.
#[derive(Debug)]
struct Conflicts(Vec<String>);

impl fmt::Display for Conflicts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0.join(", "))
    }
}

impl std::error::Error for Conflicts {}

fn write_changes(
    document: &mut IdeaDocument,
    path: &ElementPath,
    kind: RunConfigurationKind,
    base: &RunConfiguration,
    current: &RunConfiguration,
    edited: &RunConfiguration,
) -> Result<()> {
    let mut merge = Merge::default();

    let mut values = Vec::new();
    for field in kind.fields() {
        let label = if field.label.is_empty() {
            field.name
        } else {
            field.label
        };
        let value = merge.change(
            label,
            base.value(field.name),
            current.value(field.name),
            edited.value(field.name),
        );
        values.extend(value.map(|value| (field, value)));
    }
    let folder = merge.change("Folder", &base.folder, &current.folder, &edited.folder);
    let parallel = merge.change(
        "Allow Parallel Runs",
        &base.allows_parallel_runs,
        &current.allows_parallel_runs,
        &edited.allows_parallel_runs,
    );
    let shows_tool_window = merge.change(
        "Open run/debug tool window when started",
        &base.shows_tool_window,
        &current.shows_tool_window,
        &edited.shows_tool_window,
    );
    let focuses_tool_window = merge.change(
        "Focus run/debug tool window when started",
        &base.focuses_tool_window,
        &current.focuses_tool_window,
        &edited.focuses_tool_window,
    );
    let inherits = merge.change(
        "Include System Environment Variables",
        &base.environment.inherits,
        &current.environment.inherits,
        &edited.environment.inherits,
    );
    let mut variables = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for (name, _) in base
        .environment
        .variables
        .iter()
        .chain(&edited.environment.variables)
    {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    for name in names {
        let edited_value = variable(&edited.environment, name);
        let value = merge.change(
            name,
            &variable(&base.environment, name),
            &variable(&current.environment, name),
            &edited_value,
        );
        variables.extend(value.is_some().then_some((name, edited_value)));
    }
    let members = merge.change(
        "Configurations",
        &base.members,
        &current.members,
        &edited.members,
    );
    let before_launch = merge.change(
        "Before Launch",
        &base.before_launch,
        &current.before_launch,
        &edited.before_launch,
    );
    if !merge.conflicts.is_empty() {
        return Err(Conflicts(merge.conflicts).into());
    }

    if edited.name != base.name {
        ensure_new(document, &edited.reference())?;
        document.set_attribute(path, "name", &edited.name)?;
        document.remove_attribute(path, "nameIsGenerated")?;
    }
    for (field, value) in values {
        write_field(document, path, field, value)?;
    }
    if let Some(folder) = folder {
        match folder {
            Some(folder) => document.set_attribute(path, "folderName", folder)?,
            None => document.remove_attribute(path, "folderName")?,
        }
    }
    if base.is_temporary && !edited.is_temporary {
        document.remove_attribute(path, "temporary")?;
    }
    if let Some(parallel) = parallel {
        document.set_attribute(path, "singleton", &(!parallel).to_string())?;
    }
    // JetBrains IDEs write these two only when they differ from their defaults.
    if let Some(shows) = shows_tool_window {
        if *shows {
            document.remove_attribute(path, SHOW_TOOL_WINDOW)?;
        } else {
            document.set_attribute(path, SHOW_TOOL_WINDOW, "false")?;
        }
    }
    if let Some(focuses) = focuses_tool_window {
        if *focuses {
            document.set_attribute(path, FOCUS_TOOL_WINDOW, "true")?;
        } else {
            document.remove_attribute(path, FOCUS_TOOL_WINDOW)?;
        }
    }
    if let Some(inherits) = inherits {
        write_inheritance(document, path, kind, *inherits)?;
    }
    for (name, value) in variables {
        write_variable(document, path, name, value)?;
    }
    if let Some(members) = members {
        write_members(document, path, members)?;
    }
    if let Some(before_launch) = before_launch {
        write_before_launch(document, path, before_launch)?;
    }
    Ok(())
}

/// Changes every place of the file that names a configuration. Returns whether there was one.
pub fn rename_references(
    document: &mut IdeaDocument,
    reference: &ConfigurationReference,
    new_name: &str,
) -> Result<bool> {
    let Some(container) = container(document)? else {
        return Ok(false);
    };
    let places = {
        let tree = document.tree()?;
        let mut places = Vec::new();
        for configuration in element_children(resolve(&tree, &container)?) {
            // Only in types that Feather may change.
            if read_configuration(configuration).is_none_or(|found| found.kind.is_none()) {
                continue;
            }
            for node in configuration.descendants() {
                if node.has_tag_name("toRun")
                    && node.attribute("type") == Some(reference.type_id.as_str())
                    && node.attribute("name") == Some(reference.name.as_str())
                {
                    places.push((ElementPath::of(node), "name"));
                } else if node.has_tag_name("option")
                    && node.attribute("name") == Some(CONFIGURATION_STEP)
                    && node.attribute("run_configuration_type") == Some(reference.type_id.as_str())
                    && node.attribute("run_configuration_name") == Some(reference.name.as_str())
                {
                    places.push((ElementPath::of(node), "run_configuration_name"));
                }
            }
        }
        places
    };
    for (path, attribute) in &places {
        document.set_attribute(path, attribute, new_name)?;
    }
    Ok(!places.is_empty())
}

/// Splits program parameters as `ParametersListUtil.parse` does: at white space outside double
/// quotes, with `\"` for a quote. Every other backslash stays, as Windows paths need it.
pub fn split_parameters(text: &str) -> Vec<String> {
    let mut parameters = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut is_quoted = false;
    let mut characters = text.trim().chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' if characters.peek() == Some(&'"') => {
                characters.next();
                current.push('"');
            }
            '"' => {
                in_quotes = !in_quotes;
                is_quoted = true;
            }
            character if character.is_whitespace() && !in_quotes => {
                if !current.is_empty() || is_quoted {
                    parameters.push(std::mem::take(&mut current));
                    is_quoted = false;
                }
            }
            character => current.push(character),
        }
    }
    if !current.is_empty() || is_quoted {
        parameters.push(current);
    }
    parameters
}

/// The text that [`split_parameters`] splits into `parameters`.
pub fn join_parameters<T: AsRef<str>>(parameters: &[T]) -> String {
    parameters
        .iter()
        .map(|parameter| {
            let escaped = parameter.as_ref().replace('"', "\\\"");
            if escaped.is_empty()
                || escaped.contains(|character: char| character.is_whitespace() || character == '|')
            {
                // A backslash before the closing quote would escape it.
                let text = escaped.trim_end_matches('\\');
                let backslashes = escaped.get(text.len()..).unwrap_or("");
                format!("\"{text}\"{backslashes}")
            } else {
                escaped
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Default)]
struct Merge {
    conflicts: Vec<String>,
}

impl Merge {
    fn change<'a, T: PartialEq + ?Sized>(
        &mut self,
        label: &str,
        base: &T,
        current: &T,
        edited: &'a T,
    ) -> Option<&'a T> {
        if edited == base || edited == current {
            return None;
        }
        if current != base {
            self.conflicts.push(label.to_string());
            return None;
        }
        Some(edited)
    }
}

fn missing(name: &str) -> String {
    format!("the run configuration “{name}” is no longer in its file")
}

fn is_true(value: Option<&str>) -> bool {
    value == Some("true")
}

fn variable<'a>(environment: &'a Environment, name: &str) -> Option<&'a str> {
    environment
        .variables
        .iter()
        .find(|(other, _)| other == name)
        .map(|(_, value)| value.as_str())
}

/// The element that holds the `configuration` elements.
fn container(document: &IdeaDocument) -> Result<Option<ElementPath>> {
    let is_project_file = {
        let tree = document.tree()?;
        let root = tree.root_element();
        root.has_tag_name("component") && root.attribute("name") == Some(PROJECT_FILE_COMPONENT)
    };
    if is_project_file {
        Ok(Some(ElementPath::root()))
    } else {
        document.component(WORKSPACE_COMPONENT)
    }
}

fn find_or_create_container(document: &mut IdeaDocument) -> Result<ElementPath> {
    if let Some(container) = container(document)? {
        return Ok(container);
    }
    let is_project = document.tree()?.root_element().has_tag_name("project");
    ensure!(is_project, "the file does not hold run configurations");
    document.find_or_create_component(WORKSPACE_COMPONENT)
}

fn new_configuration_index(document: &IdeaDocument, container: &ElementPath) -> Result<usize> {
    let tree = document.tree()?;
    let last = element_children(resolve(&tree, container)?)
        .collect::<Vec<_>>()
        .iter()
        .rposition(|child| child.has_tag_name("configuration"));
    Ok(last.map_or(0, |index| index + 1))
}

fn ensure_new(document: &IdeaDocument, reference: &ConfigurationReference) -> Result<()> {
    if find_configuration(document, reference)?.is_some() {
        bail!(
            "the file already has a run configuration of this type named “{}”",
            reference.name
        );
    }
    Ok(())
}

fn read_configuration(element: Node) -> Option<RunConfiguration> {
    element.attribute("name")?;
    read_unnamed_configuration(element)
}

fn read_unnamed_configuration(element: Node) -> Option<RunConfiguration> {
    let name = element.attribute("name").unwrap_or_default().to_string();
    let type_id = element.attribute("type")?.to_string();
    let kind = RunConfigurationKind::from_type(&type_id, element.attribute("factoryName"));
    let mut values = BTreeMap::new();
    for field in kind.map(RunConfigurationKind::fields).unwrap_or_default() {
        if let Some(value) = read_field(element, field) {
            values.insert(field.name, value);
        }
    }
    let mut configuration = RunConfiguration {
        name,
        type_id,
        kind,
        folder: element
            .attribute("folderName")
            .filter(|folder| !folder.is_empty())
            .map(str::to_string),
        is_temporary: is_true(element.attribute("temporary")),
        // JetBrains' default depends on the type. These are all types that run once at a time,
        // except for the compound, whose members decide for themselves.
        allows_parallel_runs: element.attribute("singleton") == Some("false"),
        shows_tool_window: element.attribute(SHOW_TOOL_WINDOW) != Some("false"),
        focuses_tool_window: is_true(element.attribute(FOCUS_TOOL_WINDOW)),
        values,
        environment: read_environment(element),
        members: element_children(element)
            .filter(|child| child.has_tag_name("toRun"))
            .filter_map(|child| {
                Some(ConfigurationReference {
                    type_id: child.attribute("type")?.to_string(),
                    name: child.attribute("name")?.to_string(),
                })
            })
            .collect(),
        before_launch: read_before_launch(element),
        obstacle: None,
    };
    configuration.obstacle = obstacle(element, &configuration);
    Some(configuration)
}

fn obstacle(element: Node, configuration: &RunConfiguration) -> Option<&'static str> {
    let reads_file = |switch: &str, path: &str| {
        configuration.is_on(switch) && !configuration.value(path).is_empty()
    };
    configuration.kind?;
    if configuration.is_on("withSudo") || configuration.is_on("sudo") {
        Some("It runs with administrator rights, which Feather does not do.")
    } else if reads_file("isRedirectInput", "redirectInputPath")
        || reads_file("REDIRECT_INPUT", "INPUT_FILE")
    {
        Some("It reads its input from a file, which Feather does not do.")
    } else if element_children(element)
        .any(|child| child.has_tag_name("target") && child.attribute("name").is_some())
    {
        Some("It runs on another machine, which Feather does not do.")
    } else {
        None
    }
}

fn option_element<'a, 'input>(element: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    element_children(element)
        .find(|child| child.has_tag_name("option") && child.attribute("name") == Some(name))
}

fn child_element<'a, 'input>(element: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    element_children(element).find(|child| child.has_tag_name(name))
}

fn read_field(element: Node, field: &Field) -> Option<String> {
    let value = match field.place {
        FieldPlace::Attribute => element.attribute(field.name)?.to_string(),
        FieldPlace::Option => option_element(element, field.name)?
            .attribute("value")?
            .to_string(),
        FieldPlace::Element => child_element(element, field.name)?
            .attribute("value")?
            .to_string(),
        FieldPlace::Items(item) => {
            let items = element_children(child_element(element, field.name)?)
                .filter(|child| child.has_tag_name(item))
                .filter_map(|child| child.attribute("value"))
                .collect::<Vec<_>>();
            join_parameters(&items)
        }
    };
    Some(match field.format {
        FieldFormat::FileUrl => value
            .strip_prefix(FILE_SCHEME)
            .map_or_else(|| value.clone(), str::to_string),
        _ => value,
    })
}

fn read_environment(element: Node) -> Environment {
    let variables = child_element(element, "envs");
    let inherits = variables.and_then(|variables| variables.attribute("pass-parent-envs"))
        != Some("false")
        && option_element(element, PYTHON_PARENT_ENVIRONMENT)
            .and_then(|option| option.attribute("value"))
            != Some("false");
    Environment {
        variables: variables
            .into_iter()
            .flat_map(element_children)
            .filter(|child| child.has_tag_name("env"))
            .filter_map(|child| {
                Some((
                    child.attribute("name")?.to_string(),
                    child.attribute("value")?.to_string(),
                ))
            })
            .collect(),
        inherits,
    }
}

fn read_before_launch(element: Node) -> Vec<BeforeLaunchStep> {
    child_element(element, "method")
        .into_iter()
        .flat_map(element_children)
        .filter_map(read_step)
        .collect()
}

/// `None` for a step that is switched off.
fn read_step(step: Node) -> Option<BeforeLaunchStep> {
    if !step.has_tag_name("option") || step.attribute("enabled") == Some("false") {
        return None;
    }
    Some(match step.attribute("name")? {
        CONFIGURATION_STEP => BeforeLaunchStep::RunConfiguration(ConfigurationReference {
            type_id: step.attribute("run_configuration_type")?.to_string(),
            name: step.attribute("run_configuration_name")?.to_string(),
        }),
        TASK_STEP => BeforeLaunchStep::Task(step.attribute(TASK_LABEL)?.to_string()),
        "CARGO.BUILD_TASK_PROVIDER" => BeforeLaunchStep::DoneByTool,
        "Make" | "MakeProject" => unknown_step(step, "Build"),
        "NpmBeforeRunTask" => unknown_step(step, "Run an npm script"),
        "GoBeforeRunTask" => unknown_step(step, "Run a Go command"),
        "ToolBeforeRunTask" => unknown_step(step, "Run an external tool"),
        name => unknown_step(step, name),
    })
}

fn unknown_step(step: Node, name: &str) -> BeforeLaunchStep {
    BeforeLaunchStep::Unknown(UnknownStep {
        name: name.to_string(),
        content: canonical_text(step),
    })
}

/// The element with its attributes in one order and without the white space between its children,
/// so that a copy in another file, with another indentation, is equal to it.
fn canonical_text(element: Node) -> String {
    let mut attributes = element
        .attributes()
        .map(|attribute| format!("{}={:?}", attribute.name(), attribute.value()))
        .collect::<Vec<_>>();
    attributes.sort();
    let children = element_children(element)
        .map(canonical_text)
        .collect::<Vec<_>>();
    let text = element
        .children()
        .filter(|child| child.is_text())
        .filter_map(|child| child.text())
        .map(str::trim)
        .collect::<String>();
    format!(
        "{}[{}]({}){text:?}",
        element.tag_name().name(),
        attributes.join(" "),
        children.join(",")
    )
}

/// `None` for a step that only the file of a JetBrains IDE can describe.
fn new_step(step: &BeforeLaunchStep) -> Option<NewElement> {
    let option = |name: &str| {
        NewElement::new("option")
            .attribute("name", name)
            .attribute("enabled", "true")
    };
    match step {
        BeforeLaunchStep::RunConfiguration(reference) => Some(
            option(CONFIGURATION_STEP)
                .attribute("run_configuration_name", &reference.name)
                .attribute("run_configuration_type", &reference.type_id),
        ),
        BeforeLaunchStep::Task(label) => Some(option(TASK_STEP).attribute(TASK_LABEL, label)),
        BeforeLaunchStep::DoneByTool => Some(option("CARGO.BUILD_TASK_PROVIDER")),
        BeforeLaunchStep::Unknown(_) => None,
    }
}

/// Puts the steps in the wanted order. Those that were there move with everything in them, and those
/// that are switched off stay.
fn write_before_launch(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
    steps: &[BeforeLaunchStep],
) -> Result<()> {
    let method = match child_path(document, configuration, |child| {
        child.has_tag_name("method")
    })? {
        Some(method) => method,
        None => document.add_element(
            configuration,
            &NewElement::new("method").attribute("v", "2"),
        )?,
    };
    let source = document.clone();
    let mut existing = {
        let tree = source.tree()?;
        element_children(resolve(&tree, &method)?)
            .filter_map(|element| Some((ElementPath::of(element), read_step(element)?)))
            .collect::<Vec<_>>()
    };
    // While the first ones stay as they are, nothing has to be written for them.
    let kept = existing
        .iter()
        .zip(steps)
        .take_while(|((_, old), new)| old == *new)
        .count();
    let mut moved = existing.split_off(kept);
    let removed = moved
        .iter()
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    if !removed.is_empty() {
        document.remove_elements(&removed)?;
    }
    for step in steps.iter().skip(kept) {
        match moved.iter().position(|(_, old)| old == step) {
            Some(position) => {
                let (path, _) = moved.remove(position);
                document.copy_element(&method, &source, &path)?;
            }
            None => {
                if let Some(element) = new_step(step) {
                    document.add_element(&method, &element)?;
                }
            }
        }
    }
    Ok(())
}

fn stored_value(field: &Field, value: &str) -> String {
    if field.format == FieldFormat::FileUrl && !value.is_empty() && !value.starts_with(FILE_SCHEME)
    {
        format!("{FILE_SCHEME}{value}")
    } else {
        value.to_string()
    }
}

fn new_field(field: &Field, value: &str) -> Option<NewElement> {
    match field.place {
        FieldPlace::Attribute => None,
        FieldPlace::Option => Some(
            NewElement::new("option")
                .attribute("name", field.name)
                .attribute("value", stored_value(field, value)),
        ),
        FieldPlace::Element => {
            Some(NewElement::new(field.name).attribute("value", stored_value(field, value)))
        }
        FieldPlace::Items(item) => Some(
            split_parameters(value)
                .into_iter()
                .fold(NewElement::new(field.name), |element, value| {
                    element.child(NewElement::new(item).attribute("value", value))
                }),
        ),
    }
}

fn new_element(configuration: &RunConfiguration) -> Result<NewElement> {
    let kind = configuration
        .kind
        .context("Feather does not write a run configuration that it cannot run")?;
    let mut element = NewElement::new("configuration")
        .attribute("name", &configuration.name)
        .attribute("type", kind.type_id());
    if let Some(factory_name) = kind.factory_name() {
        element = element.attribute("factoryName", factory_name);
    }
    if let Some(folder) = &configuration.folder {
        element = element.attribute("folderName", folder);
    }
    if configuration.allows_parallel_runs {
        element = element.attribute("singleton", "false");
    }
    if !configuration.shows_tool_window {
        element = element.attribute(SHOW_TOOL_WINDOW, "false");
    }
    if configuration.focuses_tool_window {
        element = element.attribute(FOCUS_TOOL_WINDOW, "true");
    }
    let is_written = |field: &&Field| {
        let value = configuration.value(field.name);
        if field.label.is_empty() {
            configuration.values.contains_key(field.name)
        } else {
            !value.is_empty()
        }
    };
    for field in kind.fields().iter().filter(is_written) {
        let value = configuration.value(field.name);
        element = match new_field(field, value) {
            Some(child) => element.child(child),
            None => element.attribute(field.name, stored_value(field, value)),
        };
    }
    if kind == RunConfigurationKind::Python {
        element = element.child(
            NewElement::new("option")
                .attribute("name", PYTHON_PARENT_ENVIRONMENT)
                .attribute("value", configuration.environment.inherits.to_string()),
        );
    }
    if kind != RunConfigurationKind::Compound {
        let mut variables = NewElement::new("envs");
        if !configuration.environment.inherits && kind != RunConfigurationKind::Python {
            variables = variables.attribute("pass-parent-envs", "false");
        }
        for (name, value) in &configuration.environment.variables {
            variables = variables.child(new_variable(name, value));
        }
        element = element.child(variables);
    }
    for member in &configuration.members {
        element = element.child(new_member(member));
    }
    let method = configuration
        .before_launch
        .iter()
        .filter_map(new_step)
        .fold(
            NewElement::new("method").attribute("v", "2"),
            NewElement::child,
        );
    Ok(element.child(method))
}

fn new_variable(name: &str, value: &str) -> NewElement {
    NewElement::new("env")
        .attribute("name", name)
        .attribute("value", value)
}

fn new_member(member: &ConfigurationReference) -> NewElement {
    NewElement::new("toRun")
        .attribute("name", &member.name)
        .attribute("type", &member.type_id)
}

/// The path of the first child that passes, looked up anew because every edit can move paths.
fn child_path(
    document: &IdeaDocument,
    parent: &ElementPath,
    is_wanted: impl Fn(Node) -> bool,
) -> Result<Option<ElementPath>> {
    let tree = document.tree()?;
    Ok(element_children(resolve(&tree, parent)?)
        .find(|child| is_wanted(*child))
        .map(ElementPath::of))
}

fn insert_before(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
    trailing: &[&str],
    element: &NewElement,
) -> Result<ElementPath> {
    let index = {
        let tree = document.tree()?;
        element_children(resolve(&tree, configuration)?)
            .position(|child| trailing.contains(&child.tag_name().name()))
            .unwrap_or(usize::MAX)
    };
    document.insert_element(configuration, index, element)
}

fn write_field(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
    field: &Field,
    value: &str,
) -> Result<()> {
    let existing = match field.place {
        FieldPlace::Attribute => {
            let value = stored_value(field, value);
            return document.set_attribute(configuration, field.name, &value);
        }
        FieldPlace::Option => child_path(document, configuration, |child| {
            child.has_tag_name("option") && child.attribute("name") == Some(field.name)
        })?,
        FieldPlace::Element | FieldPlace::Items(_) => {
            child_path(document, configuration, |child| {
                child.has_tag_name(field.name)
            })?
        }
    };
    match (existing, field.place) {
        (Some(path), FieldPlace::Items(item)) => {
            while let Some(path) = child_path(document, &path, |child| child.has_tag_name(item))? {
                document.remove_element(&path)?;
            }
            for value in split_parameters(value) {
                document.add_element(&path, &NewElement::new(item).attribute("value", value))?;
            }
            Ok(())
        }
        (Some(path), _) => document.set_attribute(&path, "value", &stored_value(field, value)),
        (None, _) => {
            if let Some(element) = new_field(field, value) {
                insert_before(document, configuration, TRAILING_ELEMENTS, &element)?;
            }
            Ok(())
        }
    }
}

fn find_or_create_variables(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
) -> Result<ElementPath> {
    match child_path(document, configuration, |child| child.has_tag_name("envs"))? {
        Some(path) => Ok(path),
        None => insert_before(
            document,
            configuration,
            TRAILING_ELEMENTS,
            &NewElement::new("envs"),
        ),
    }
}

fn write_inheritance(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
    kind: RunConfigurationKind,
    inherits: bool,
) -> Result<()> {
    if kind == RunConfigurationKind::Python {
        let field = hidden(PYTHON_PARENT_ENVIRONMENT, FieldPlace::Option, "true");
        write_field(document, configuration, &field, &inherits.to_string())?;
    }
    let variables = child_path(document, configuration, |child| child.has_tag_name("envs"))?;
    match (inherits, variables) {
        (true, Some(path)) => document.remove_attribute(&path, "pass-parent-envs"),
        (false, _) if kind != RunConfigurationKind::Python => {
            let path = find_or_create_variables(document, configuration)?;
            document.set_attribute(&path, "pass-parent-envs", "false")
        }
        _ => Ok(()),
    }
}

fn write_variable(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
    name: &str,
    value: Option<&str>,
) -> Result<()> {
    let variables = find_or_create_variables(document, configuration)?;
    let existing = child_path(document, &variables, |child| {
        child.has_tag_name("env") && child.attribute("name") == Some(name)
    })?;
    match (existing, value) {
        (Some(path), Some(value)) => document.set_attribute(&path, "value", value),
        (Some(path), None) => document.remove_element(&path),
        (None, Some(value)) => {
            document.add_element(&variables, &new_variable(name, value))?;
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

/// Keeps the elements of the members that stay, because they can name the machine to run on.
fn write_members(
    document: &mut IdeaDocument,
    configuration: &ElementPath,
    members: &[ConfigurationReference],
) -> Result<()> {
    let is_member = |child: Node, member: &ConfigurationReference| {
        child.attribute("name") == Some(member.name.as_str())
            && child.attribute("type") == Some(member.type_id.as_str())
    };
    while let Some(path) = child_path(document, configuration, |child| {
        child.has_tag_name("toRun") && !members.iter().any(|member| is_member(child, member))
    })? {
        document.remove_element(&path)?;
    }
    for member in members {
        let existing = child_path(document, configuration, |child| {
            child.has_tag_name("toRun") && is_member(child, member)
        })?;
        if existing.is_none() {
            insert_before(document, configuration, &["method"], &new_member(member))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::test_support::assert_edit;

    const WORKSPACE: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="Other"><![CDATA[a < b]]></component>
  <component name="RunManager" selected="Cargo.serve">
    <configuration default="true" type="PythonConfigurationType" factoryName="Python">
      <option name="PARAMETERS" value="template" />
    </configuration>
    <configuration name="serve" type="CargoCommandRunConfiguration" factoryName="Cargo Command" folderName="Servers">
      <option name="buildProfileId" value="dev" />
      <option name="command" value="run --bin serve -- &quot;a b&quot;" />
      <option name="workingDirectory" value="file://$PROJECT_DIR$" />
      <envs>
        <env name="TOKEN" value="secret" />
        <env name="PORT" value="80" />
      </envs>
      <option name="channel" value="NIGHTLY" />
      <future a = 'b'  />
      <method v="2">
        <option name="CARGO.BUILD_TASK_PROVIDER" enabled="true" />
        <option name="RunConfigurationTask" enabled="true" run_configuration_name="prepare" run_configuration_type="ShConfigurationType" />
        <option name="Off" enabled="false" />
        <option name="NpmBeforeRunTask" enabled="true" />
      </method>
    </configuration>
    <configuration name="Tomcat" type="#com.example.Tomcat"   factoryName="Local">
      <option name="PORT"   value='1' />
      <deployment><artifact/></deployment>
    </configuration>
    <list>
      <item itemvalue="Cargo.serve" />
    </list>
  </component>
</project>"##;

    fn cargo(name: &str) -> ConfigurationReference {
        ConfigurationReference {
            type_id: RunConfigurationKind::Cargo.type_id().to_string(),
            name: name.to_string(),
        }
    }

    fn found(document: &IdeaDocument, name: &str) -> RunConfiguration {
        run_configurations(document)
            .unwrap()
            .into_iter()
            .map(|found| found.configuration)
            .find(|configuration| configuration.name == name)
            .unwrap()
    }

    #[test]
    fn configurations_of_the_workspace_are_read() -> Result<()> {
        let document = IdeaDocument::parse(WORKSPACE)?;
        let names = run_configurations(&document)?
            .into_iter()
            .map(|found| (found.configuration.name, found.configuration.kind))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                ("serve".to_string(), Some(RunConfigurationKind::Cargo)),
                ("Tomcat".to_string(), None),
            ]
        );
        assert_eq!(
            run_manager_state(&document)?.selected.as_deref(),
            Some("Cargo.serve")
        );

        let serve = found(&document, "serve");
        assert_eq!(serve.folder.as_deref(), Some("Servers"));
        assert!(serve.shows_tool_window && !serve.focuses_tool_window);
        assert_eq!(serve.value("command"), r#"run --bin serve -- "a b""#);
        assert_eq!(serve.value("workingDirectory"), "$PROJECT_DIR$");
        assert_eq!(serve.value("channel"), "NIGHTLY");
        assert_eq!(serve.value("backtrace"), "SHORT");
        assert!(matches!(
            serve.before_launch.as_slice(),
            [
                BeforeLaunchStep::DoneByTool,
                BeforeLaunchStep::RunConfiguration(reference),
                BeforeLaunchStep::Unknown(unknown),
            ] if reference.name == "prepare" && unknown.name == "Run an npm script"
        ));
        assert_eq!(serve.obstacle, None);
        Ok(())
    }

    #[test]
    fn values_of_environment_variables_are_not_in_the_debug_text() -> Result<()> {
        let text = format!("{:?}", found(&IdeaDocument::parse(WORKSPACE)?, "serve"));
        assert!(text.contains("TOKEN"));
        assert!(!text.contains("secret"));
        Ok(())
    }

    #[test]
    fn an_edit_changes_only_its_own_values() {
        assert_edit(WORKSPACE, &[], |document| {
            let base = found(document, "serve");
            update_configuration(document, &base, &base)
        });
        assert_edit(
            WORKSPACE,
            &[
                (
                    "run --bin serve -- &quot;a b&quot;",
                    "run --bin serve -- &lt;x&gt;",
                ),
                ("file://$PROJECT_DIR$\"", "file://$PROJECT_DIR$/sub\""),
                (
                    "        <env name=\"TOKEN\" value=\"secret\" />\n        \
                     <env name=\"PORT\" value=\"80\" />\n      </envs>\n",
                    "        <env name=\"PORT\" value=\"81\" />\n        \
                     <env name=\"NEW\" value=\"&quot;\" />\n      </envs>\n",
                ),
                (
                    "      <envs>",
                    "      <option name=\"backtrace\" value=\"FULL\" />\n      \
                     <envs pass-parent-envs=\"false\">",
                ),
                (" folderName=\"Servers\"", " folderName=\"Web\""),
            ],
            |document| {
                let base = found(document, "serve");
                let mut edited = base.clone();
                edited.set_value("command", "run --bin serve -- <x>");
                edited.set_value("workingDirectory", "$PROJECT_DIR$/sub");
                edited.set_value("backtrace", "FULL");
                edited.folder = Some("Web".into());
                edited.environment.inherits = false;
                edited.environment.variables =
                    vec![("PORT".into(), "81".into()), ("NEW".into(), "\"".into())];
                update_configuration(document, &base, &edited)
            },
        );
    }

    #[test]
    fn an_unknown_type_is_never_changed() -> Result<()> {
        let mut document = IdeaDocument::parse(WORKSPACE)?;
        let base = found(&document, "Tomcat");
        let mut edited = base.clone();
        edited.folder = Some("Web".into());
        edited.set_value("PORT", "2");
        assert!(update_configuration(&mut document, &base, &edited).is_err());
        assert_eq!(document.text(), WORKSPACE);
        Ok(())
    }

    #[test]
    fn changes_of_the_file_and_of_the_user_are_merged() -> Result<()> {
        let base = found(&IdeaDocument::parse(WORKSPACE)?, "serve");
        let mut edited = base.clone();
        edited.set_value("channel", "BETA");

        let mut document = IdeaDocument::parse(WORKSPACE.replace("value=\"80\"", "value=\"90\""))?;
        update_configuration(&mut document, &base, &edited)?;
        let merged = found(&document, "serve");
        assert_eq!(merged.value("channel"), "BETA");
        assert_eq!(variable(&merged.environment, "PORT"), Some("90"));

        let on_disk = WORKSPACE.replace("NIGHTLY", "STABLE");
        let mut document = IdeaDocument::parse(on_disk.clone())?;
        let error = update_configuration(&mut document, &base, &edited).unwrap_err();
        assert!(error.to_string().contains("Channel"), "{error:#}");
        assert_eq!(document.text(), on_disk);

        // On top of the new content the change can be written.
        let current = found(&document, "serve");
        edited.environment.variables = vec![("PORT".into(), "81".into())];
        let rebased = edited.rebased(&base, &current);
        update_configuration(&mut document, &current, &rebased)?;
        assert_eq!(found(&document, "serve").value("channel"), "BETA");
        assert_eq!(rebased.environment.variables, edited.environment.variables);

        let mut document = IdeaDocument::parse(WORKSPACE.replace("\"serve\"", "\"other\""))?;
        let error = update_configuration(&mut document, &base, &edited).unwrap_err();
        assert!(error.to_string().contains("no longer"), "{error:#}");
        Ok(())
    }

    #[test]
    fn a_project_file_has_its_component_as_root() {
        const PROJECT_FILE: &str = r#"<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="npm start" type="js.build_tools.npm" nameIsGenerated="true">
    <package-json value="$PROJECT_DIR$/package.json" />
    <command value="run" />
    <scripts>
      <script value="start" />
    </scripts>
    <node-interpreter value="project" />
    <envs />
    <method v="2" />
  </configuration>
</component>"#;
        assert_edit(
            PROJECT_FILE,
            &[
                (
                    "name=\"npm start\" type=\"js.build_tools.npm\" nameIsGenerated=\"true\"",
                    "name=\"Site\" type=\"js.build_tools.npm\"",
                ),
                (
                    "      <script value=\"start\" />\n",
                    "      <script value=\"build\" />\n      <script value=\"start\" />\n",
                ),
                (
                    "    <envs />",
                    "    <arguments value=\"-- --x\" />\n    <envs />",
                ),
            ],
            |document| {
                let base = found(document, "npm start");
                assert_eq!(base.value("scripts"), "start");
                let mut edited = base.clone();
                edited.name = "Site".into();
                edited.set_value("scripts", "build start");
                edited.set_value("arguments", "-- --x");
                update_configuration(document, &base, &edited)
            },
        );
    }

    #[test]
    fn every_kind_reads_what_it_writes() -> Result<()> {
        for kind in RunConfigurationKind::ALL {
            let mut configuration = RunConfiguration::new(kind, "A & \"B\"");
            configuration.folder = Some("Folder".into());
            configuration.allows_parallel_runs = true;
            configuration.shows_tool_window = false;
            configuration.focuses_tool_window = true;
            for field in kind.fields().iter().filter(|field| !field.label.is_empty()) {
                let value = match field.format {
                    FieldFormat::Toggle if field.default == "true" => "false",
                    FieldFormat::Toggle => "true",
                    FieldFormat::Choice(choices) => choices.last().unwrap().0,
                    _ => "\"a  $x\" <b>",
                };
                configuration.set_value(field.name, value);
            }
            if kind == RunConfigurationKind::Compound {
                configuration.members = vec![cargo("x"), cargo("y")];
            } else {
                configuration.environment = Environment {
                    variables: vec![("A".into(), "1\n2".into())],
                    inherits: false,
                };
            }

            let mut project_file = new_configuration_file()?;
            add_configuration(&mut project_file, &configuration)?;
            assert_eq!(found(&project_file, &configuration.name), configuration);
            assert!(add_configuration(&mut project_file, &configuration).is_err());

            let mut workspace = IdeaDocument::parse(WORKSPACE)?;
            let reference = configuration.reference();
            copy_configuration(&mut workspace, &project_file, &reference)?;
            assert_eq!(found(&workspace, &configuration.name), configuration);
            remove_configuration(&mut workspace, &reference)?;
            assert_eq!(workspace.text(), WORKSPACE);
        }
        Ok(())
    }

    #[test]
    fn members_of_a_compound_keep_their_target() -> Result<()> {
        const COMPOUND: &str = r#"<component name="ProjectRunConfigurationManager">
  <configuration name="All" type="CompoundRunConfigurationType">
    <toRun name="x" type="CargoCommandRunConfiguration" targetId="phone" />
    <toRun name="y" type="CargoCommandRunConfiguration" />
    <method v="2" />
  </configuration>
</component>"#;
        assert_edit(
            COMPOUND,
            &[(
                "<toRun name=\"y\" type=\"CargoCommandRunConfiguration\" />",
                "<toRun name=\"z\" type=\"CargoCommandRunConfiguration\" />",
            )],
            |document| {
                let base = found(document, "All");
                let mut edited = base.clone();
                edited.members = vec![cargo("x"), cargo("z")];
                update_configuration(document, &base, &edited)
            },
        );
        assert_edit(COMPOUND, &[("name=\"x\"", "name=\"new\"")], |document| {
            assert!(rename_references(document, &cargo("x"), "new")?);
            assert!(!rename_references(document, &cargo("missing"), "new")?);
            Ok(())
        });
        Ok(())
    }

    #[test]
    fn steps_before_the_launch_move_with_everything_in_them() -> Result<()> {
        // The tool has a name that Feather does not read, and one step is switched off.
        const STEPS: &str = r#"<component name="ProjectRunConfigurationManager">
  <configuration name="serve" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
    <method v="2">
      <option name="CARGO.BUILD_TASK_PROVIDER" enabled="true" />
      <option name="ToolBeforeRunTask" enabled="true"   actionId='Tool_X' />
      <option name="Off" enabled="false" />
      <option name="RunConfigurationTask" enabled="true" run_configuration_name="prepare" run_configuration_type="ShConfigurationType" />
    </method>
  </configuration>
</component>"#;
        let tool =
            "      <option name=\"ToolBeforeRunTask\" enabled=\"true\"   actionId='Tool_X' />\n";
        let prepare = "      <option name=\"RunConfigurationTask\" enabled=\"true\" \
             run_configuration_name=\"prepare\" run_configuration_type=\"ShConfigurationType\" />\n";
        // Swapped, and a task behind them.
        assert_edit(
            STEPS,
            &[
                (tool, ""),
                (
                    prepare,
                    format!(
                        "{prepare}{tool}      <option name=\"FeatherTask\" enabled=\"true\" \
                         task=\"generate &amp; check\" />\n"
                    )
                    .as_str(),
                ),
            ],
            |document| {
                let base = found(document, "serve");
                let mut edited = base.clone();
                edited.before_launch.swap(1, 2);
                edited
                    .before_launch
                    .push(BeforeLaunchStep::Task("generate & check".into()));
                update_configuration(document, &base, &edited)?;
                assert_eq!(found(document, "serve").before_launch, edited.before_launch);
                Ok(())
            },
        );
        assert_edit(STEPS, &[(tool, "")], |document| {
            let base = found(document, "serve");
            let mut edited = base.clone();
            edited.before_launch.remove(1);
            update_configuration(document, &base, &edited)
        });
        Ok(())
    }

    #[test]
    fn a_copy_keeps_what_feather_does_not_know() -> Result<()> {
        let mut document = IdeaDocument::parse(WORKSPACE)?;
        let source = document.clone();
        copy_configuration_as(&mut document, &source, &cargo("serve"), "serve (1)")?;
        let text = document.text();
        assert_eq!(text.matches("<future a = 'b'  />").count(), 2);
        assert_eq!(text.matches("name=\"NpmBeforeRunTask\"").count(), 2);
        let mut copy = found(&document, "serve (1)");
        copy.name = "serve".into();
        assert_eq!(copy, found(&document, "serve"));
        assert!(
            copy_configuration_as(&mut document, &source, &cargo("serve"), "serve (1)").is_err()
        );
        Ok(())
    }

    #[test]
    fn templates_are_read_and_changed_apart_from_configurations() -> Result<()> {
        let mut document = IdeaDocument::parse(WORKSPACE)?;
        let templates = configuration_templates(&document)?;
        assert_eq!(templates.len(), 1);
        let base = templates.first().context("there is one")?.clone();
        assert_eq!(base.kind, Some(RunConfigurationKind::Python));
        assert_eq!(base.value("PARAMETERS"), "template");

        let mut edited = base.clone();
        edited.set_value("PARAMETERS", "--fast");
        update_template(&mut document, &base, &edited)?;
        assert_eq!(
            document.text(),
            WORKSPACE.replace("value=\"template\"", "value=\"--fast\"")
        );

        // A type without a template gets one, and no configuration changes.
        let base = RunConfiguration::new(RunConfigurationKind::Cargo, "");
        let mut edited = base.clone();
        edited.set_value("backtrace", "FULL");
        update_template(&mut document, &base, &edited)?;
        let templates = configuration_templates(&document)?;
        assert_eq!(templates.len(), 2);
        assert_eq!(run_configurations(&document)?.len(), 2);
        assert!(
            templates
                .iter()
                .any(|template| template.value("backtrace") == "FULL")
        );
        Ok(())
    }

    #[test]
    fn a_step_is_removed_and_not_one_of_the_same_name() -> Result<()> {
        const STEPS: &str = r#"<component name="ProjectRunConfigurationManager">
  <configuration name="serve" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
    <method v="2">
      <option name="Make" enabled="true" />
      <option name="MakeProject" enabled="true" />
      <option name="ToolBeforeRunTask" enabled="true" actionId="Tool_A" />
      <option name="ToolBeforeRunTask" enabled="true" actionId="Tool_B" />
    </method>
  </configuration>
</component>"#;
        for (removed, line) in [
            (0, "      <option name=\"Make\" enabled=\"true\" />\n"),
            (
                2,
                "      <option name=\"ToolBeforeRunTask\" enabled=\"true\" actionId=\"Tool_A\" />\n",
            ),
        ] {
            assert_edit(STEPS, &[(line, "")], |document| {
                let base = found(document, "serve");
                let mut edited = base.clone();
                edited.before_launch.remove(removed);
                update_configuration(document, &base, &edited)
            });
        }
        // The layout of another file does not make another step.
        let one_line = IdeaDocument::parse(STEPS.replace("\n    ", ""))?;
        assert_eq!(
            found(&one_line, "serve"),
            found(&IdeaDocument::parse(STEPS)?, "serve")
        );
        Ok(())
    }

    #[test]
    fn the_options_of_the_tool_window_are_written_as_jetbrains_writes_them() {
        assert_edit(
            WORKSPACE,
            &[(
                " folderName=\"Servers\">",
                " folderName=\"Servers\" activateToolWindowBeforeRun=\"false\" \
                 focusToolWindowBeforeRun=\"true\">",
            )],
            |document| {
                let original = document.text().to_string();
                let base = found(document, "serve");
                let mut edited = base.clone();
                edited.shows_tool_window = false;
                edited.focuses_tool_window = true;
                update_configuration(document, &base, &edited)?;
                // And back, which takes the two attributes away again.
                let mut again = edited.clone();
                again.shows_tool_window = true;
                again.focuses_tool_window = false;
                update_configuration(document, &edited, &again)?;
                assert_eq!(document.text(), original);
                update_configuration(document, &again, &edited)
            },
        );
    }

    #[test]
    fn a_new_configuration_has_all_that_its_template_has() -> Result<()> {
        const TEMPLATE: &str = r#"<project version="4">
  <component name="RunManager">
    <configuration default="true" type="CargoCommandRunConfiguration" factoryName="Cargo Command" later="yes">
      <option name="command" value="test" />
      <future a = 'b'><inner /></future>
      <envs>
        <env name="FROM_TEMPLATE" value="1" />
      </envs>
      <method v="2">
        <option name="ToolBeforeRunTask" enabled="true" actionId="Tool_A" />
        <option name="ToolBeforeRunTask" enabled="true" actionId="Tool_B" />
        <option name="Off" enabled="false" />
      </method>
    </configuration>
  </component>
</project>"#;
        let templates = IdeaDocument::parse(TEMPLATE)?;
        let template = configuration_templates(&templates)?
            .pop()
            .context("there is one")?;
        let mut configuration = template.clone();
        configuration.name = "new".into();
        configuration.set_value("command", "run");
        configuration.environment.variables = vec![("OWN".into(), "2".into())];
        configuration.before_launch.remove(0);
        configuration.shows_tool_window = false;

        // Into a file of its own and into the file that holds the template.
        for mut document in [new_configuration_file()?, templates.clone()] {
            add_configuration_from_template(&mut document, &templates, &configuration)?;
            assert_eq!(found(&document, "new"), configuration);
            let text = document.text();
            let added = text
                .get(text.find("name=\"new\"").context("it is there")?..)
                .context("it is there")?;
            for kept in [
                "later=\"yes\"",
                "<future a = 'b'><inner /></future>",
                "actionId=\"Tool_B\"",
                "<option name=\"Off\" enabled=\"false\" />",
            ] {
                assert!(added.contains(kept), "{kept} is not in {added}");
            }
            assert!(
                !added.contains("Tool_A") && !added.contains("default="),
                "{added}"
            );
            assert!(!added.contains("FROM_TEMPLATE"), "{added}");
            assert!(
                add_configuration_from_template(&mut document, &templates, &configuration).is_err()
            );
        }
        assert_eq!(configuration_templates(&templates)?, [template]);

        // Without a template it is written from its values.
        let mut document = new_configuration_file()?;
        add_configuration_from_template(&mut document, &new_configuration_file()?, &configuration)?;
        assert_eq!(found(&document, "new").value("command"), "run");
        Ok(())
    }

    #[test]
    fn what_feather_cannot_do_is_an_obstacle() -> Result<()> {
        for (kind, element) in [
            (
                "type=\"CargoCommandRunConfiguration\"",
                "<option name=\"withSudo\" value=\"true\" />",
            ),
            (
                "type=\"GoApplicationRunConfiguration\"",
                "<target name=\"WSL\" />",
            ),
            (
                "type=\"PythonConfigurationType\"",
                "<option name=\"REDIRECT_INPUT\" value=\"true\" />\
                 <option name=\"INPUT_FILE\" value=\"in.txt\" />",
            ),
        ] {
            let document = IdeaDocument::parse(format!(
                "<component name=\"ProjectRunConfigurationManager\">\
                 <configuration name=\"x\" {kind}>{element}</configuration></component>"
            ))?;
            assert!(found(&document, "x").obstacle.is_some(), "{kind}");
        }
        Ok(())
    }

    #[test]
    fn parameters_split_as_jetbrains_splits_them() {
        for (text, parameters) in [
            (" a  b ", vec!["a", "b"]),
            (r#"a="1 2" b"#, vec!["a=1 2", "b"]),
            (r#"a " " b"#, vec!["a", " ", "b"]),
            (r#""a \"1 2\"" b"#, vec![r#"a "1 2""#, "b"]),
            (r#"a "" b"#, vec!["a", "", "b"]),
            (r"C:\dir\x 'a b'", vec![r"C:\dir\x", "'a", "b'"]),
            ("", vec![]),
        ] {
            assert_eq!(split_parameters(text), parameters, "{text}");
        }
        for parameters in [
            vec!["a", "b c", "", "|"],
            vec![r#"say "hi""#, r"C:\a b\", r"C:\x\"],
        ] {
            let text = join_parameters(&parameters);
            assert_eq!(split_parameters(&text), parameters, "{text}");
        }
    }
}
