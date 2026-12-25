//! The data sources of a project, listed at the left, and the chosen one at the right: how to
//! reach the server, and who the user is there. Only what the user changed is written, and the
//! password goes into the credential store.

use crate::{
    NewDataSource, describe_error, session, show_notice,
    store::{
        DatabaseStore, Level, PasswordChange, SaveRequest, ShownSchemas, SourceId, SourceOptions,
    },
    update_in,
};
use feather_database::{
    ConnectionSettings, Engine, HostAddress, JdbcUrl, Location, Password, SshSettings, Support,
    TlsMode, credentials::is_same_server, test_connection,
};
use gpui::{
    Anchor, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PathPromptOptions, PromptLevel, Render, ScrollHandle, Subscription, Task, Window,
};
use gpui_tokio::Tokio;
use menu::{Cancel, SecondaryConfirm};
use project::WorktreeId;
use std::path::PathBuf;
use ui::{
    Banner, ContextMenu, DropdownMenu, DropdownStyle, KeyBinding, ListItem, ListItemSpacing,
    Metrics, PopoverMenu, Severity, SwitchField, ToggleState, Tooltip, WithScrollbar as _,
    prelude::*,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};

/// What the fields for text are about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TextField {
    Name,
    Host,
    Port,
    Database,
    File,
    User,
    Password,
    Url,
    AuthorityFile,
    CertificateFile,
    KeyFile,
    SshHost,
    SshPort,
    SshUser,
    SshKeyFile,
    TimeZone,
    KeepAlive,
    ConnectTimeout,
    StartupScript,
}

impl TextField {
    const ALL: [Self; 19] = [
        Self::Name,
        Self::Host,
        Self::Port,
        Self::Database,
        Self::File,
        Self::User,
        Self::Password,
        Self::Url,
        Self::AuthorityFile,
        Self::CertificateFile,
        Self::KeyFile,
        Self::SshHost,
        Self::SshPort,
        Self::SshUser,
        Self::SshKeyFile,
        Self::TimeZone,
        Self::KeepAlive,
        Self::ConnectTimeout,
        Self::StartupScript,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Host => "Host",
            Self::Port => "Port",
            Self::Database => "Database",
            Self::File => "Database file",
            Self::User => "User",
            Self::Password => "Password",
            Self::Url => "URL",
            Self::AuthorityFile => "Certificate of the authority",
            Self::CertificateFile => "Certificate of the user",
            Self::KeyFile => "Key of the user",
            Self::SshHost => "SSH host",
            Self::SshPort => "SSH port",
            Self::SshUser => "SSH user",
            Self::SshKeyFile => "SSH key file",
            Self::TimeZone => "Time zone",
            Self::KeepAlive => "Run keep-alive query each (seconds)",
            Self::ConnectTimeout => "Connection timeout (seconds)",
            Self::StartupScript => "Startup script",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Name => "A name for this data source",
            Self::Host => "localhost",
            Self::Port => "The usual one",
            Self::Database => "The default one of the server",
            Self::File => "A file of SQLite",
            Self::User => "The user on the server",
            Self::Password => "Stored for this server, or asked for",
            Self::Url => "jdbc:…",
            Self::AuthorityFile => "The authorities of the system",
            Self::CertificateFile | Self::KeyFile => "None",
            Self::SshHost => "A host name, or a host of ~/.ssh/config",
            Self::SshPort => "22",
            Self::SshUser => "The one of ~/.ssh/config",
            Self::SshKeyFile => "The keys that ssh finds itself",
            Self::TimeZone => "The one of the server, such as Europe/Berlin",
            Self::KeepAlive => "240, or 0 for none",
            Self::ConnectTimeout => "15",
            Self::StartupScript => "Statements that run on each new connection",
        }
    }

    fn is_file(self) -> bool {
        matches!(
            self,
            Self::File
                | Self::AuthorityFile
                | Self::CertificateFile
                | Self::KeyFile
                | Self::SshKeyFile
        )
    }
}

enum TestState {
    None,
    Running {
        /// Dropping it stops the test.
        _task: Task<()>,
    },
    Succeeded(SharedString),
    Failed(SharedString),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogTab {
    General,
    Options,
    SshSsl,
    Schemas,
    Advanced,
}

impl DialogTab {
    const ALL: [Self; 5] = [
        Self::General,
        Self::Options,
        Self::SshSsl,
        Self::Schemas,
        Self::Advanced,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Options => "Options",
            Self::SshSsl => "SSH/SSL",
            Self::Schemas => "Schemas",
            Self::Advanced => "Advanced",
        }
    }
}

/// Whether the stored password goes along to another server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasswordMove {
    NotAsked,
    Asking,
    Agreed,
    Refused,
}

pub struct DataSourceDialog {
    store: Entity<DatabaseStore>,
    /// `None` for a new data source.
    source: Option<SourceId>,
    original: Option<ConnectionSettings>,
    /// Why Feather cannot change this data source.
    unsupported: Option<SharedString>,
    message: Option<SharedString>,
    engine: Engine,
    fields: Vec<(TextField, Entity<InputField>)>,
    is_read_only: bool,
    /// `None` until the user chooses one, because the best one depends on the host.
    tls_mode: Option<TlsMode>,
    uses_ssh: bool,
    has_stored_password: bool,
    forgets_password: bool,
    password_move: PasswordMove,
    test: TestState,
    error: Option<SharedString>,
    is_saving: bool,
    was_warned: bool,
    /// The fields as they were at first.
    initial: String,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    tab: DialogTab,
    /// The URL with its parameters, which the fields do not hold.
    base_url: Option<JdbcUrl>,
    /// What the field of the URL was last set to.
    url_shown: String,
    url_error: Option<SharedString>,
    /// Instead of the field, when the URL of the file holds a password.
    hidden_url: Option<SharedString>,
    /// The user typed the URL, or copied a data source, so the URL is written as it is.
    writes_url: bool,
    /// The fields that the URL shows, as they were when it was last made.
    synced: String,
    is_manual_commit: bool,
    schemas: ShownSchemas,
    closes_after_save: bool,
    _subscriptions: Vec<Subscription>,
}

impl DataSourceDialog {
    pub fn open(
        workspace: &mut Workspace,
        store: &Entity<DatabaseStore>,
        source: Option<SourceId>,
        message: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if store.read(cx).first_folder().is_none() {
            show_notice(
                workspace,
                "Data sources belong to a project on this computer. Open a folder first.",
                cx,
            );
            return;
        }
        let store = store.clone();
        workspace.toggle_modal(window, cx, |window, cx| {
            Self::new(store, source, message, window, cx)
        });
    }

    fn new(
        store: Entity<DatabaseStore>,
        source: Option<SourceId>,
        message: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.observe(&store, |_, _, cx| cx.notify())];
        let dialog = cx.weak_entity();
        let fields: Vec<_> = TextField::ALL
            .into_iter()
            .map(|field| {
                let input = cx.new(|cx| {
                    let mut input = InputField::new(window, cx, field.placeholder())
                        .label(field.label())
                        .tab_index(0);
                    if field == TextField::Password {
                        input = input.masked(true);
                    }
                    input
                });
                let editor = input.read(cx).editor().clone();
                let dialog = dialog.clone();
                subscriptions.push(editor.subscribe(
                    Box::new(move |event, window, cx| {
                        if event == ErasedEditorEvent::BufferEdited {
                            // The dialog was closed when this fails.
                            dialog
                                .update(cx, |this, cx| this.edited_field(field, window, cx))
                                .ok();
                        }
                    }),
                    window,
                    cx,
                ));
                (field, input)
            })
            .collect();
        let mut this = Self {
            store,
            source: None,
            original: None,
            unsupported: None,
            message: None,
            engine: Engine::PostgreSql,
            fields,
            is_read_only: false,
            tls_mode: None,
            uses_ssh: false,
            has_stored_password: false,
            forgets_password: false,
            password_move: PasswordMove::NotAsked,
            test: TestState::None,
            error: None,
            is_saving: false,
            was_warned: false,
            initial: String::new(),
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            tab: DialogTab::General,
            base_url: None,
            url_shown: String::new(),
            url_error: None,
            hidden_url: None,
            writes_url: false,
            synced: String::new(),
            is_manual_commit: false,
            schemas: ShownSchemas::Default,
            closes_after_save: true,
            _subscriptions: subscriptions,
        };
        this.load(source, window, cx);
        this.message = message;
        this
    }

    /// Fills the form with a data source of the project, or with what a new one starts with.
    fn load(&mut self, source: Option<SourceId>, window: &mut Window, cx: &mut Context<Self>) {
        let known = source.as_ref().and_then(|id| {
            let store = self.store.read(cx);
            let source = store.source(id)?;
            Some((
                source.data.name.clone(),
                source.data.support.clone(),
                source.data.url.clone(),
                store.options(id),
            ))
        });
        let (name, original, unsupported, url, options) = match known {
            Some((name, Support::Supported(settings), url, options)) => {
                (name, Some(settings), None, url, options)
            }
            Some((name, Support::Unsupported(reason), _, options)) => (
                name,
                None,
                Some::<SharedString>(reason.into()),
                None,
                options,
            ),
            None => (String::new(), None, None, None, SourceOptions::default()),
        };
        self.source = source;
        self.engine = original
            .as_ref()
            .map_or(self.engine, |settings| settings.engine);
        self.is_read_only = original.as_ref().is_some_and(|settings| settings.read_only);
        self.tls_mode = original.as_ref().map(|settings| settings.tls.mode);
        self.uses_ssh = original
            .as_ref()
            .is_some_and(|settings| settings.ssh.is_some());
        self.original = original;
        self.unsupported = unsupported;
        self.message = None;
        self.has_stored_password = false;
        self.forgets_password = false;
        self.password_move = PasswordMove::NotAsked;
        self.test = TestState::None;
        self.error = None;
        self.was_warned = false;
        self.url_error = None;
        self.writes_url = false;
        self.is_manual_commit = options.manual_commit;
        self.schemas = options.schemas;
        for field in TextField::ALL {
            let text = match (&self.original, field) {
                (_, TextField::Name) => name.clone(),
                (_, TextField::Url) => continue,
                (_, TextField::KeepAlive) => seconds_text(options.keep_alive_seconds),
                (_, TextField::ConnectTimeout) => seconds_text(options.connect_timeout_seconds),
                (_, TextField::StartupScript) => options.startup_script.clone(),
                (Some(settings), field) => initial_text(settings, field),
                (None, TextField::Host) => "localhost".to_string(),
                (None, _) => String::new(),
            };
            self.set_field(field, &text, window, cx);
        }
        let has_password = url.as_ref().is_some_and(|url| url.password().is_some());
        self.hidden_url = url
            .as_ref()
            .filter(|_| has_password)
            .map(|url| format!("{url:?}").into());
        self.base_url = url;
        let text = match &self.base_url {
            Some(url) if !has_password => url.to_text(),
            Some(_) => String::new(),
            None => self
                .url_from_fields(cx)
                .map(|url| url.to_text())
                .unwrap_or_default(),
        };
        self.url_shown = text.clone();
        self.set_field(TextField::Url, &text, window, cx);
        self.synced = self.location_state(cx);
        self.initial = self.state(cx);
        if let Some(id) = self.source.clone() {
            let stored = self
                .store
                .update(cx, |store, cx| store.has_stored_password(&id, cx));
            cx.spawn(async move |this, cx| {
                let has_stored_password = stored.await;
                // The dialog was closed when this fails.
                this.update(cx, |this, cx| {
                    if this.source.as_ref() == Some(&id) {
                        this.has_stored_password = has_stored_password;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn set_field(&self, field: TextField, text: &str, window: &mut Window, cx: &mut App) {
        if let Some(input) = self.input(field)
            && input.read(cx).text(cx) != text
        {
            let editor = input.read(cx).editor().clone();
            editor.set_text(text, window, cx);
        }
    }

    /// Everything the user can change, to find out whether something is.
    fn state(&self, cx: &App) -> String {
        let mut state = format!(
            "{:?} {} {:?} {} {} {} {:?}",
            self.engine,
            self.is_read_only,
            self.tls_mode,
            self.uses_ssh,
            self.forgets_password,
            self.is_manual_commit,
            self.schemas
        );
        for (_, input) in &self.fields {
            state.push('\n');
            state.push_str(&input.read(cx).text(cx));
        }
        state
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.state(cx) != self.initial
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.was_warned = false;
        self.test = TestState::None;
        if self.password_move != PasswordMove::NotAsked {
            self.password_move = PasswordMove::NotAsked;
        }
        cx.notify();
    }

    fn edited_field(&mut self, field: TextField, window: &mut Window, cx: &mut Context<Self>) {
        if field == TextField::Url {
            let text = self.text(TextField::Url, cx);
            // Made from the fields, not typed.
            if text == self.url_shown {
                return;
            }
            self.url_shown = text.clone();
            self.follow_url(&text, window, cx);
        }
        self.edited(cx);
    }

    /// Fills the fields from a URL that the user typed.
    fn follow_url(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.writes_url = true;
        let url = match JdbcUrl::parse(text) {
            Ok(url) if self.source.is_some() && url.engine() != self.engine => {
                self.url_error = Some(
                    "The URL is of another database system. Make a new data source for it.".into(),
                );
                return;
            }
            Ok(url) => url,
            Err(error) => {
                self.url_error = Some(error.to_string().into());
                return;
            }
        };
        self.url_error = None;
        self.engine = url.engine();
        match url.location() {
            Location::Server { hosts, database } => {
                let (host, port) = match hosts.as_slice() {
                    [host] => (
                        host.host.clone(),
                        host.port.map(|port| port.to_string()).unwrap_or_default(),
                    ),
                    hosts => (
                        hosts
                            .iter()
                            .map(|host| match host.port {
                                Some(port) => format!("{}:{port}", host.host),
                                None => host.host.clone(),
                            })
                            .collect::<Vec<_>>()
                            .join(", "),
                        String::new(),
                    ),
                };
                self.set_field(TextField::Host, &host, window, cx);
                self.set_field(TextField::Port, &port, window, cx);
                self.set_field(
                    TextField::Database,
                    database.as_deref().unwrap_or(""),
                    window,
                    cx,
                );
            }
            Location::File(path) => {
                self.set_field(TextField::File, &path.to_string_lossy(), window, cx)
            }
            Location::Memory => self.set_field(TextField::File, ":memory:", window, cx),
        }
        if let Some(user) = url.user() {
            self.set_field(TextField::User, &user, window, cx);
        }
        if let Some(mode) = url.tls_mode() {
            self.tls_mode = Some(mode);
        }
        self.base_url = Some(url);
        self.synced = self.location_state(cx);
    }

    /// The fields that the URL shows.
    fn location_state(&self, cx: &App) -> String {
        format!(
            "{:?}|{}|{}|{}|{}|{:?}",
            self.engine,
            self.text(TextField::Host, cx),
            self.text(TextField::Port, cx),
            self.text(TextField::Database, cx),
            self.text(TextField::File, cx),
            self.tls_mode
        )
    }

    /// The URL as the fields say, with the parameters that it had.
    fn url_from_fields(&self, cx: &App) -> Result<JdbcUrl, String> {
        let location = if self.engine == Engine::Sqlite {
            // The text of the field, and not the whole path that it stands for.
            let file = self.text(TextField::File, cx);
            let is_untouched = self
                .original
                .as_ref()
                .is_some_and(|original| file == initial_text(original, TextField::File).trim());
            match (&self.base_url, is_untouched) {
                (Some(url), true) => return Ok(url.clone()),
                _ => match file.as_str() {
                    "" => return Err("Choose the file of the database.".to_string()),
                    ":memory:" => Location::Memory,
                    file => Location::File(PathBuf::from(file)),
                },
            }
        } else {
            self.location(cx)?
        };
        let mut url = match &self.base_url {
            Some(url) if url.engine() == self.engine => url.clone(),
            _ => JdbcUrl::new(self.engine, location.clone()),
        };
        url.set_location(location);
        if let Some(mode) = self.tls_mode
            && url.tls_mode().is_some()
        {
            url.set_tls_mode(mode);
        }
        Ok(url)
    }

    /// Makes the URL again after one of the fields that it shows changed.
    fn follow_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.location_state(cx);
        if state == self.synced || self.hidden_url.is_some() {
            return;
        }
        // Fields that make no URL, such as an empty host, leave the last one.
        let Ok(url) = self.url_from_fields(cx) else {
            return;
        };
        self.synced = state;
        self.url_error = None;
        let text = url.to_text();
        self.base_url = Some(url);
        self.url_shown = text.clone();
        self.set_field(TextField::Url, &text, window, cx);
    }

    /// What this computer remembers about the data source, as the form says.
    fn options(&self, cx: &App) -> Result<SourceOptions, String> {
        let seconds = |field: TextField| {
            self.optional(field, cx)
                .map(|text| {
                    text.parse::<u64>()
                        .map_err(|_| format!("{}: \"{text}\" is not a number.", field.label()))
                })
                .transpose()
        };
        Ok(SourceOptions {
            startup_script: self.text(TextField::StartupScript, cx),
            keep_alive_seconds: seconds(TextField::KeepAlive)?,
            connect_timeout_seconds: seconds(TextField::ConnectTimeout)?,
            manual_commit: self.is_manual_commit,
            schemas: self.schemas.clone(),
        })
    }

    // The list

    /// Whether the form can be filled with something else. Says so when it has changes.
    fn may_leave(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_dirty(cx) {
            return true;
        }
        self.error = Some(
            "Press Apply to keep the changes of this data source, or Reset to drop them.".into(),
        );
        cx.notify();
        false
    }

    pub fn choose(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.as_ref() != Some(&id) && self.may_leave(cx) {
            self.load(Some(id), window, cx);
        }
    }

    pub fn add(&mut self, engine: Engine, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_leave(cx) {
            return;
        }
        self.engine = engine;
        self.load(None, window, cx);
        self.tab = DialogTab::General;
        if let Some(input) = self.input(TextField::Name) {
            window.focus(&input.focus_handle(cx), cx);
        }
    }

    /// A new data source with the fields of the shown one, apart from the password.
    pub fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.is_none() || self.unsupported.is_some() || !self.may_leave(cx) {
            return;
        }
        let name = format!("{} copy", self.text(TextField::Name, cx));
        self.source = None;
        self.original = None;
        self.has_stored_password = false;
        // The copy gets the parameters of the URL, without a password in it.
        self.hidden_url = None;
        self.writes_url = self.base_url.is_some();
        self.base_url = self.base_url.take().map(|url| url.without_password());
        self.set_field(TextField::Name, &name, window, cx);
        self.set_field(TextField::Password, "", window, cx);
        // Different from what is shown, so that the URL is made again.
        self.synced = String::new();
        self.initial = String::new();
        self.message = (self.engine != Engine::Sqlite)
            .then(|| "The password is not copied. Enter it for the new data source.".into());
        cx.notify();
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.source.clone() else {
            // A new one that was never saved.
            self.load_first(window, cx);
            return;
        };
        let name = self.text(TextField::Name, cx);
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the data source “{name}” from the project?"),
            Some("The database itself is not touched. The password that Feather stored for it is deleted."),
            &["Remove", "Cancel"],
            cx,
        );
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let sessions = store.read_with(cx, |store, cx| store.open_transactions(Some(&id), cx));
            if !session::settle_transactions(sessions, cx).await {
                return;
            }
            let removal = store.update(cx, |store, cx| store.remove(&id, cx));
            let result = removal.await;
            update_in(&this, cx, |this, window, cx| match result {
                Ok(()) => this.load_first(window, cx),
                Err(error) => this.fail(format!("The data source was not removed: {error:#}"), cx),
            });
        })
        .detach();
    }

    fn load_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = self
            .store
            .read(cx)
            .sources()
            .next()
            .map(|source| source.id.clone());
        self.load(first, window, cx);
    }

    fn input(&self, field: TextField) -> Option<&Entity<InputField>> {
        self.fields
            .iter()
            .find(|(other, _)| *other == field)
            .map(|(_, input)| input)
    }

    fn text(&self, field: TextField, cx: &App) -> String {
        let Some(input) = self.input(field) else {
            return String::new();
        };
        let text = input.read(cx).text(cx);
        // A password can begin or end with a space.
        if field == TextField::Password {
            text
        } else {
            text.trim().to_string()
        }
    }

    fn optional(&self, field: TextField, cx: &App) -> Option<String> {
        Some(self.text(field, cx)).filter(|text| !text.is_empty())
    }

    fn port(&self, field: TextField, cx: &App) -> Result<Option<u16>, String> {
        self.optional(field, cx)
            .map(|text| {
                text.parse::<u16>()
                    .ok()
                    .filter(|port| *port > 0)
                    .ok_or_else(|| format!("{}: \"{text}\" is not a port.", field.label()))
            })
            .transpose()
    }

    fn location(&self, cx: &App) -> Result<Location, String> {
        // The text of a location can say less than the file does, so an untouched one stays as it is.
        if let Some(original) = &self.original
            && [
                TextField::Host,
                TextField::Port,
                TextField::Database,
                TextField::File,
            ]
            .into_iter()
            .all(|field| self.text(field, cx) == initial_text(original, field).trim())
        {
            return Ok(original.location.clone());
        }
        if self.engine == Engine::Sqlite {
            let file = self.text(TextField::File, cx);
            return match file.as_str() {
                "" => Err("Choose the file of the database.".to_string()),
                ":memory:" => Ok(Location::Memory),
                file => {
                    // As it is read back from the file of the project.
                    let folder = self
                        .folder(cx)
                        .and_then(|folder| self.store.read(cx).folder_path(folder));
                    Ok(Location::File(match folder {
                        Some(folder) => folder.join(file),
                        None => PathBuf::from(file),
                    }))
                }
            };
        }
        let port = self.port(TextField::Port, cx)?;
        let hosts = parse_hosts(&self.text(TextField::Host, cx), port)?;
        Ok(Location::Server {
            hosts,
            database: self.optional(TextField::Database, cx),
        })
    }

    /// The settings as the fields say, on top of what the data source had before.
    pub fn settings(&self, cx: &App) -> Result<ConnectionSettings, String> {
        let location = self.location(cx)?;
        let fresh = ConnectionSettings::new(self.engine, location.clone());
        let mode = self.tls_mode.unwrap_or(fresh.tls.mode);
        let mut settings = self.original.clone().unwrap_or(fresh);
        settings.location = location;
        settings.read_only = self.is_read_only;
        if self.writes_url
            && self.engine == Engine::PostgreSql
            && let Some(schemas) = self
                .base_url
                .as_ref()
                .and_then(|url| url.parameter("currentSchema"))
        {
            settings.search_path = schemas
                .split(',')
                .map(|schema| schema.trim().trim_matches('"').to_string())
                .filter(|schema| !schema.is_empty())
                .collect();
        }
        if self.engine == Engine::Sqlite {
            return Ok(settings);
        }
        settings.user = self.optional(TextField::User, cx);
        settings.time_zone = self.optional(TextField::TimeZone, cx);
        settings.tls.mode = mode;
        let file = |field| self.optional(field, cx).map(PathBuf::from);
        settings.tls.authority_file = file(TextField::AuthorityFile);
        settings.tls.client_certificate_file = file(TextField::CertificateFile);
        settings.tls.client_key_file = file(TextField::KeyFile);
        if settings.tls.client_certificate_file.is_some() != settings.tls.client_key_file.is_some()
        {
            return Err("The certificate of the user and its key belong together.".to_string());
        }
        settings.ssh = if self.uses_ssh {
            let host = self
                .optional(TextField::SshHost, cx)
                .ok_or("Enter the host of the SSH tunnel.")?;
            Some(SshSettings {
                config_id: self
                    .original
                    .as_ref()
                    .and_then(|settings| settings.ssh.as_ref()?.config_id.clone()),
                host,
                port: self.port(TextField::SshPort, cx)?,
                user: self.optional(TextField::SshUser, cx),
                key_file: file(TextField::SshKeyFile),
            })
        } else {
            None
        };
        Ok(settings)
    }

    /// The URL that the file of the project gets. It never holds a password.
    #[cfg(test)]
    pub fn url(&self, cx: &App) -> Option<String> {
        Some(self.url_from_fields(cx).ok()?.without_password().to_text())
    }

    fn typed_password(&self, cx: &App) -> Option<Password> {
        if self.engine == Engine::Sqlite {
            return None;
        }
        // A password that was typed into the URL goes where the others go.
        self.optional(TextField::Password, cx)
            .map(Password::new)
            .or_else(|| {
                self.base_url
                    .as_ref()
                    .filter(|_| self.writes_url)
                    .and_then(JdbcUrl::password)
            })
    }

    fn folder(&self, cx: &App) -> Option<WorktreeId> {
        match &self.source {
            Some(source) => Some(source.worktree_id),
            None => self.store.read(cx).first_folder(),
        }
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }

    pub fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = match self.settings(cx) {
            Ok(settings) => settings,
            Err(error) => {
                self.test = TestState::Failed(error.into());
                cx.notify();
                return;
            }
        };
        let Some(folder) = self.folder(cx) else {
            return;
        };
        let trust = self
            .store
            .update(cx, |store, cx| store.check_trust(folder, cx));
        if let Err(error) = trust {
            self.test = TestState::Failed(error.message.into());
            cx.notify();
            return;
        }
        let password = match (self.typed_password(cx), &self.source) {
            (Some(password), _) => Task::ready(Some(password)),
            (None, Some(source)) => self.store.update(cx, |store, cx| {
                store.password_for_test(source, &settings, cx)
            }),
            (None, None) => Task::ready(None),
        };
        let runtime = Tokio::handle(cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            let password = password.await;
            let result = test_connection(settings, password, runtime).await;
            update_in(&this, cx, |this, _, cx| {
                this.test = match result {
                    Ok((server, elapsed)) => {
                        let encryption = match server.is_encrypted {
                            Some(true) => " The connection is encrypted.",
                            Some(false) => " The connection is not encrypted.",
                            None => "",
                        };
                        TestState::Succeeded(
                            format!(
                                "Connected to {} {} in {} ms.{encryption}",
                                server.engine.name(),
                                server.version,
                                elapsed.as_millis()
                            )
                            .into(),
                        )
                    }
                    Err(error) => TestState::Failed(describe_error(&error).into()),
                };
                cx.notify();
            });
        });
        self.test = TestState::Running { _task: task };
        cx.notify();
    }

    /// OK: saves and closes.
    pub fn save(&mut self, _: &SecondaryConfirm, window: &mut Window, cx: &mut Context<Self>) {
        self.closes_after_save = true;
        self.submit(window, cx);
    }

    /// Apply: saves and stays.
    pub fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closes_after_save = false;
        self.submit(window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        // Nothing of a data source that Feather cannot use is written.
        if self.unsupported.is_some() {
            if self.closes_after_save {
                cx.emit(DismissEvent);
            }
            return;
        }
        if let Some(error) = &self.url_error {
            let error = error.clone();
            return self.fail(error, cx);
        }
        let settings = match self.settings(cx) {
            Ok(settings) => settings,
            Err(error) => return self.fail(error, cx),
        };
        let options = match self.options(cx) {
            Ok(options) => options,
            Err(error) => return self.fail(error, cx),
        };
        let url = if self.writes_url {
            match self.url_from_fields(cx) {
                Ok(mut url) => {
                    // The modes that the local file cannot say stand in the URL.
                    if self.tls_mode == Some(TlsMode::Disable) {
                        url.set_tls_mode(TlsMode::Disable);
                    }
                    if !self.is_read_only && url.parameter("mode").as_deref() == Some("ro") {
                        url.set_parameter("mode", None);
                    }
                    Some(url)
                }
                Err(error) => return self.fail(error, cx),
            }
        } else {
            None
        };
        let name = match self.optional(TextField::Name, cx) {
            Some(name) => name,
            None => default_name(&settings),
        };
        let Some(worktree_id) = self.folder(cx) else {
            return self.fail("Open a folder first.", cx);
        };
        let moves = self.has_stored_password
            && self
                .original
                .as_ref()
                .is_some_and(|original| !is_same_server(original, &settings));
        let password = match self.typed_password(cx) {
            Some(password) => PasswordChange::Set(password),
            None if self.forgets_password => PasswordChange::Forget,
            None if moves => match self.password_move {
                PasswordMove::NotAsked | PasswordMove::Asking => {
                    self.password_move = PasswordMove::Asking;
                    cx.notify();
                    return;
                }
                PasswordMove::Agreed => PasswordChange::Move,
                PasswordMove::Refused => PasswordChange::Forget,
            },
            None => PasswordChange::Keep,
        };
        self.is_saving = true;
        self.error = None;
        let request = SaveRequest {
            worktree_id,
            source: self.source.clone(),
            name,
            settings,
            previous: self.original.clone(),
            password,
            url,
        };
        let was_connected = self.source.as_ref().is_some_and(|source| {
            self.store
                .read(cx)
                .source(source)
                .is_some_and(|source| source.is_connected())
        });
        let save = self.store.update(cx, |store, cx| store.save(request, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = save.await;
            update_in(&this, cx, |this, window, cx| {
                this.is_saving = false;
                match result {
                    Ok(id) => {
                        this.store.update(cx, |store, cx| {
                            store.set_options(&id, options, cx);
                            // Other settings have closed the connection. The tree comes back with
                            // what the new ones show.
                            let is_closed = store
                                .source(&id)
                                .is_some_and(|source| !source.is_connected());
                            if was_connected && is_closed {
                                store.load(&id, Level::Schemas, window, cx);
                            }
                        });
                        if this.closes_after_save {
                            this.was_warned = true;
                            cx.emit(DismissEvent);
                        } else {
                            this.load(Some(id), window, cx);
                        }
                    }
                    Err(error) => this.fail(format!("{error:#}"), cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn answer_move(&mut self, moves: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.password_move = if moves {
            PasswordMove::Agreed
        } else {
            PasswordMove::Refused
        };
        self.submit(window, cx);
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn choose_file(&mut self, field: TextField, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            update_in(&this, cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let (Some(path), Some(input)) = (paths.first(), this.input(field).cloned()) {
                        input.read(cx).editor().clone().set_text(
                            &path.to_string_lossy(),
                            window,
                            cx,
                        );
                    }
                }
                Ok(Err(error)) => this.fail(format!("The file dialog did not open: {error:#}"), cx),
                Ok(Ok(None)) | Err(_) => {}
            });
        })
        .detach();
    }

    fn choose_engine(&mut self, engine: Engine, cx: &mut Context<Self>) {
        self.engine = engine;
        self.edited(cx);
    }

    // Drawing

    fn render_field(&self, field: TextField, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.input(field).cloned() else {
            return div().into_any_element();
        };
        if !field.is_file() {
            return input.into_any_element();
        }
        h_flex()
            .items_end()
            .gap(Metrics::get(cx).dialog_label_gap.rems())
            .child(div().flex_1().min_w_0().child(input))
            // As high as the field, so that the button is beside the field and not its label.
            .child(
                h_flex()
                    .flex_none()
                    .h(Metrics::get(cx).control_height.rems())
                    .child(
                        IconButton::new(("choose-file", field as usize), IconName::Folder)
                            .aria_label("Choose a file")
                            .tooltip(Tooltip::text("Choose a file"))
                            .tab_index(0isize)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_file(field, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_engine(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let is_new = self.source.is_none();
        let current = self.engine;
        let dialog = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for engine in Engine::ALL {
                let dialog = dialog.clone();
                menu = menu.toggleable_entry(
                    engine.name(),
                    engine == current,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        dialog
                            .update(cx, |this, cx| this.choose_engine(engine, cx))
                            .log_err();
                    },
                );
            }
            menu
        });
        v_flex()
            .gap(Metrics::get(cx).dialog_label_gap.rems())
            .child(Label::new("Database system").size(LabelSize::Small))
            .child(
                DropdownMenu::new("database-engine", current.name(), menu)
                    .style(DropdownStyle::Outlined)
                    .aria_label("Database system")
                    .disabled(!is_new)
                    .tab_index(0),
            )
            .into_any_element()
    }

    fn render_tls(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.tls_mode.unwrap_or_else(|| {
            self.location(cx).map_or(TlsMode::Prefer, |location| {
                ConnectionSettings::new(self.engine, location).tls.mode
            })
        });
        let dialog = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for choice in TlsMode::ALL {
                let dialog = dialog.clone();
                menu = menu.toggleable_entry(
                    choice.name(),
                    choice == mode,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        dialog
                            .update(cx, |this, cx| {
                                this.tls_mode = Some(choice);
                                this.edited(cx);
                            })
                            .log_err();
                    },
                );
            }
            menu
        });
        let description = if mode.verifies_server() {
            Label::new(mode.description())
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
        } else {
            Banner::new()
                .severity(Severity::Warning)
                .child(Label::new(mode.description()).size(LabelSize::Small))
                .into_any_element()
        };
        v_flex()
            .gap_2()
            .child(
                v_flex()
                    .gap(Metrics::get(cx).dialog_label_gap.rems())
                    .child(Label::new("Encryption").size(LabelSize::Small))
                    .child(
                        DropdownMenu::new("database-tls", mode.name(), menu)
                            .style(DropdownStyle::Outlined)
                            .aria_label("Encryption")
                            .tab_index(0),
                    ),
            )
            .child(description)
            .when(mode != TlsMode::Disable, |this| {
                this.child(self.render_field(TextField::AuthorityFile, cx))
                    .child(self.render_field(TextField::CertificateFile, cx))
                    .child(self.render_field(TextField::KeyFile, cx))
            })
            .into_any_element()
    }

    fn render_password(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_typed = self.typed_password(cx).is_some();
        v_flex()
            .gap(Metrics::get(cx).dialog_label_gap.rems())
            .child(self.render_field(TextField::Password, cx))
            .child(
                Label::new(if self.forgets_password {
                    "The stored password is deleted when you save."
                } else if has_typed {
                    "It is kept in the credential store of the system, never in a file of the project."
                } else if self.has_stored_password {
                    "A password is stored for this server."
                } else {
                    "Without a password here, Feather asks when it connects."
                })
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .when(self.has_stored_password && !self.forgets_password, |this| {
                this.child(
                    h_flex().child(
                        Button::new("forget-password", "Forget Password").for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.forgets_password = true;
                                cx.notify();
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_general(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let metrics = Metrics::get(cx);
        let mut rows = vec![
            self.render_field(TextField::Name, cx),
            self.render_engine(window, cx),
        ];
        if self.engine == Engine::Sqlite {
            rows.push(self.render_field(TextField::File, cx));
        } else {
            rows.push(
                h_flex()
                    .items_start()
                    .gap(metrics.dialog_column_gap.rems())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.render_field(TextField::Host, cx)),
                    )
                    .child(
                        div()
                            .w(rems(12.))
                            .flex_none()
                            .child(self.render_field(TextField::Port, cx)),
                    )
                    .into_any_element(),
            );
            rows.push(self.render_field(TextField::User, cx));
            rows.push(self.render_password(cx));
            rows.push(self.render_field(TextField::Database, cx));
        }
        rows.push(match &self.hidden_url {
            Some(url) => v_flex()
                .gap(metrics.dialog_label_gap.rems())
                .child(Label::new("URL").size(LabelSize::Small))
                .child(
                    Label::new(url.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .buffer_font(cx),
                )
                .child(
                    Label::new(
                        "The URL in the file holds a password, so it is only changed by the fields above.",
                    )
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .into_any_element(),
            None => v_flex()
                .gap(metrics.dialog_label_gap.rems())
                .child(self.render_field(TextField::Url, cx))
                .children(self.url_error.clone().map(|error| {
                    Label::new(error)
                        .size(LabelSize::Small)
                        .color(Color::Error)
                }))
                .into_any_element(),
        });
        rows
    }

    fn render_options(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let is_manual = self.is_manual_commit;
        let dialog = cx.weak_entity();
        let modes = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (manual, name) in [(false, "Auto"), (true, "Manual")] {
                let dialog = dialog.clone();
                menu = menu.toggleable_entry(
                    name,
                    manual == is_manual,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        dialog
                            .update(cx, |this, cx| {
                                this.is_manual_commit = manual;
                                this.edited(cx);
                            })
                            .log_err();
                    },
                );
            }
            menu
        });
        let mut rows = vec![
            SwitchField::new(
                "database-read-only",
                Some("Read-only"),
                Some("Feather refuses every statement that writes.".into()),
                self.is_read_only,
                cx.listener(|this, state: &ToggleState, _, cx| {
                    this.is_read_only = *state == ToggleState::Selected;
                    this.edited(cx);
                }),
            )
            .tab_index(0)
            .into_any_element(),
            v_flex()
                .gap(Metrics::get(cx).dialog_label_gap.rems())
                .child(Label::new("Transaction control").size(LabelSize::Small))
                .child(
                    DropdownMenu::new(
                        "database-transaction-mode",
                        if is_manual { "Manual" } else { "Auto" },
                        modes,
                    )
                    .style(DropdownStyle::Outlined)
                    .aria_label("Transaction control")
                    .tab_index(0),
                )
                .into_any_element(),
        ];
        if self.engine != Engine::Sqlite {
            rows.push(self.render_field(TextField::TimeZone, cx));
            rows.push(self.render_field(TextField::KeepAlive, cx));
        }
        rows.push(self.render_field(TextField::StartupScript, cx));
        rows
    }

    fn render_ssh_and_tls(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.engine == Engine::Sqlite {
            return vec![
                Label::new("A database in a file needs no tunnel and no encryption.")
                    .color(Color::Muted)
                    .into_any_element(),
            ];
        }
        let mut rows = vec![
            SwitchField::new(
                "database-ssh",
                Some("Use SSH tunnel"),
                Some("It uses the ssh program of the system, with its keys and settings.".into()),
                self.uses_ssh,
                cx.listener(|this, state: &ToggleState, _, cx| {
                    this.uses_ssh = *state == ToggleState::Selected;
                    this.edited(cx);
                }),
            )
            .tab_index(0)
            .into_any_element(),
        ];
        if self.uses_ssh {
            for field in [
                TextField::SshHost,
                TextField::SshPort,
                TextField::SshUser,
                TextField::SshKeyFile,
            ] {
                rows.push(self.render_field(field, cx));
            }
        }
        rows.push(self.render_tls(window, cx));
        rows
    }

    /// Which schemas the tree shows, out of those that were read.
    fn render_schemas(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let note =
            |text: &'static str| vec![Label::new(text).color(Color::Muted).into_any_element()];
        let Some(id) = self.source.clone() else {
            return note("Press Apply first, then the schemas can be read.");
        };
        let store = self.store.read(cx);
        let Some(source) = store.source(&id) else {
            return note("This data source is no longer in the project.");
        };
        let snapshot = source.cache.snapshot();
        let Some(schemas) = &snapshot.schemas else {
            let is_loading = source.is_loading(&Level::Schemas);
            let error = source
                .error(&Level::Schemas)
                .map(|error| SharedString::from(describe_error(error)));
            return vec![
                h_flex()
                    .child(
                        Button::new("read-schemas", "Read Schemas")
                            .for_dialog()
                            .style(ButtonStyle::Outlined)
                            .tab_index(0isize)
                            .loading(is_loading)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let id = id.clone();
                                this.store.update(cx, |store, cx| {
                                    store.load(&id, Level::Schemas, window, cx)
                                });
                            })),
                    )
                    .into_any_element(),
                Label::new(error.unwrap_or_default())
                    .size(LabelSize::Small)
                    .color(Color::Error)
                    .into_any_element(),
            ];
        };
        let names: Vec<String> = schemas.iter().map(|schema| schema.name.clone()).collect();
        let default = snapshot.default_schema.clone();
        let shown: Vec<String> = match &self.schemas {
            ShownSchemas::All => names.clone(),
            ShownSchemas::Default => default.into_iter().collect(),
            ShownSchemas::Chosen(chosen) => chosen.clone(),
        };
        let mut rows = vec![
            SwitchField::new(
                "all-schemas",
                Some("All schemas"),
                None,
                self.schemas == ShownSchemas::All,
                cx.listener(|this, state: &ToggleState, _, cx| {
                    this.schemas = if *state == ToggleState::Selected {
                        ShownSchemas::All
                    } else {
                        ShownSchemas::Default
                    };
                    this.edited(cx);
                }),
            )
            .tab_index(0)
            .into_any_element(),
        ];
        for (index, name) in names.into_iter().enumerate() {
            let is_shown = shown.contains(&name);
            let shown = shown.clone();
            rows.push(
                SwitchField::new(
                    ("shown-schema", index),
                    Some(name.clone()),
                    None,
                    is_shown,
                    cx.listener(move |this, state: &ToggleState, _, cx| {
                        let mut chosen = shown.clone();
                        chosen.retain(|other| *other != name);
                        if *state == ToggleState::Selected {
                            chosen.push(name.clone());
                        }
                        this.schemas = ShownSchemas::Chosen(chosen);
                        this.edited(cx);
                    }),
                )
                .tab_index(0)
                .into_any_element(),
            );
        }
        rows
    }

    fn render_advanced(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            self.render_field(TextField::ConnectTimeout, cx),
            Label::new(
                "Driver parameters go at the end of the URL, after a question mark. Feather uses user, password, sslmode, currentSchema and mode, and keeps the others as they are.",
            )
            .size(LabelSize::Small)
            .color(Color::Muted)
            .into_any_element(),
        ]
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = Metrics::get(cx);
        let store = self.store.read(cx);
        let mut items: Vec<(Option<SourceId>, SharedString, SharedString)> = store
            .sources()
            .map(|source| {
                (
                    Some(source.id.clone()),
                    source.name(),
                    source.engine().map_or("", |engine| engine.name()).into(),
                )
            })
            .collect();
        if self.source.is_none() {
            let name = self.text(TextField::Name, cx);
            let name = if name.is_empty() {
                "New Data Source".to_string()
            } else {
                name
            };
            items.push((None, name.into(), self.engine.name().into()));
        }
        let dialog = cx.weak_entity();
        let selected = self.source.clone();
        v_flex()
            .flex_none()
            .w(rems(15.))
            .h_full()
            .border_r_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .px(metrics.panel_toolbar_inset_x.rems())
                    .py(metrics.panel_toolbar_inset_y.rems())
                    .gap_1()
                    .child(
                        PopoverMenu::new("add-data-source")
                            .trigger_with_tooltip(
                                IconButton::new("add-data-source-button", IconName::Plus)
                                    .aria_label("Add")
                                    .tab_index(0isize),
                                Tooltip::text("Add"),
                            )
                            .anchor(Anchor::TopLeft)
                            .menu(move |window, cx| {
                                let dialog = dialog.clone();
                                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                    for engine in Engine::ALL {
                                        let dialog = dialog.clone();
                                        menu =
                                            menu.entry(engine.name(), None, move |window, cx| {
                                                dialog
                                                    .update(cx, |this, cx| {
                                                        this.add(engine, window, cx)
                                                    })
                                                    .log_err();
                                            });
                                    }
                                    menu
                                }))
                            }),
                    )
                    .child(
                        IconButton::new("remove-data-source-button", IconName::Dash)
                            .aria_label("Remove")
                            .tooltip(Tooltip::text("Remove"))
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
                    )
                    .child(
                        IconButton::new("duplicate-data-source-button", IconName::Copy)
                            .aria_label("Duplicate")
                            .tooltip(Tooltip::text("Duplicate"))
                            .tab_index(0isize)
                            .disabled(self.source.is_none() || self.unsupported.is_some())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.duplicate(window, cx)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("data-source-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(
                        items
                            .into_iter()
                            .enumerate()
                            .map(|(index, (id, name, engine))| {
                                ListItem::new(("data-source-item", index))
                                    .aria_label(name.clone())
                                    .spacing(ListItemSpacing::Dense)
                                    .toggle_state(id == selected)
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap_2()
                                            .child(Label::new(name).single_line().truncate())
                                            .child(
                                                Label::new(engine)
                                                    .size(LabelSize::XSmall)
                                                    .color(Color::Muted),
                                            ),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(id) = id.clone() {
                                            this.choose(id, window, cx);
                                        }
                                    }))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_test(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_running = matches!(self.test, TestState::Running { .. });
        let result = match &self.test {
            TestState::None => None,
            TestState::Running { .. } => Some(
                h_flex()
                    .gap_2()
                    .child(Label::new("Connecting…").color(Color::Muted))
                    .child(
                        Button::new("cancel-test", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.test = TestState::None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            ),
            TestState::Succeeded(text) => Some(
                Banner::new()
                    .severity(Severity::Success)
                    .child(Label::new(text.clone()))
                    .into_any_element(),
            ),
            TestState::Failed(text) => Some(
                Banner::new()
                    .severity(Severity::Error)
                    .child(Label::new(text.clone()))
                    .into_any_element(),
            ),
        };
        v_flex()
            .gap(Metrics::get(cx).dialog_row_gap.rems())
            .child(
                h_flex().child(
                    Button::new("test-connection", "Test Connection")
                        .for_dialog()
                        .style(ButtonStyle::Outlined)
                        .tab_index(0isize)
                        .disabled(is_running)
                        .on_click(cx.listener(|this, _, window, cx| this.test(window, cx))),
                ),
            )
            .children(result)
            .into_any_element()
    }

    fn render_move_question(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.password_move != PasswordMove::Asking {
            return None;
        }
        let before = self.original.as_ref().map(server_name).unwrap_or_default();
        let after = self
            .settings(cx)
            .map(|settings| server_name(&settings))
            .unwrap_or_default();
        Some(
            Banner::new()
                .severity(Severity::Warning)
                .wrap_content(true)
                .child(Label::new(format!(
                    "The stored password belongs to {before}. Send it to {after} from now on?"
                )))
                .action_slot(
                    h_flex()
                        .gap(Metrics::get(cx).dialog_button_gap.rems())
                        .child(
                            Button::new("move-password", "Use It There")
                                .for_dialog()
                                .tab_index(0isize)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.answer_move(true, window, cx)
                                })),
                        )
                        .child(
                            Button::new("drop-password", "Ask Me Again")
                                .for_dialog()
                                .tab_index(0isize)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.answer_move(false, window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    #[cfg(test)]
    pub fn set_text(
        &mut self,
        field: TextField,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = self.input(field).cloned() {
            input.read(cx).editor().clone().set_text(text, window, cx);
        }
    }

    #[cfg(test)]
    pub fn text_of(&self, field: TextField, cx: &App) -> String {
        self.text(field, cx)
    }

    #[cfg(test)]
    pub fn source_id(&self) -> Option<&SourceId> {
        self.source.as_ref()
    }

    #[cfg(test)]
    pub fn set_engine(&mut self, engine: Engine, cx: &mut Context<Self>) {
        self.choose_engine(engine, cx);
    }

    #[cfg(test)]
    pub fn asks_about_password(&self) -> bool {
        self.password_move == PasswordMove::Asking
    }

    #[cfg(test)]
    pub fn answer_password_question(
        &mut self,
        moves: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.answer_move(moves, window, cx);
    }

    #[cfg(test)]
    pub fn test_result(&self) -> Option<&str> {
        match &self.test {
            TestState::Succeeded(text) | TestState::Failed(text) => Some(text.as_ref()),
            TestState::None | TestState::Running { .. } => None,
        }
    }
}

fn initial_text(settings: &ConnectionSettings, field: TextField) -> String {
    let path = |path: &Option<PathBuf>| {
        path.as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let ssh = settings.ssh.as_ref();
    match field {
        TextField::Name
        | TextField::Password
        | TextField::Url
        | TextField::KeepAlive
        | TextField::ConnectTimeout
        | TextField::StartupScript => String::new(),
        TextField::Host => match &settings.location {
            Location::Server { hosts, .. } => match hosts.as_slice() {
                [host] => host.host.clone(),
                hosts => hosts
                    .iter()
                    .map(|host| match host.port {
                        Some(port) => format!("{}:{port}", host.host),
                        None => host.host.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            },
            Location::File(_) | Location::Memory => String::new(),
        },
        TextField::Port => match &settings.location {
            Location::Server { hosts, .. } => match hosts.as_slice() {
                [
                    HostAddress {
                        port: Some(port), ..
                    },
                ] => port.to_string(),
                _ => String::new(),
            },
            Location::File(_) | Location::Memory => String::new(),
        },
        TextField::Database => match &settings.location {
            Location::Server { database, .. } => database.clone().unwrap_or_default(),
            Location::File(_) | Location::Memory => String::new(),
        },
        TextField::File => match &settings.location {
            Location::File(path) => path.to_string_lossy().into_owned(),
            Location::Memory => ":memory:".to_string(),
            Location::Server { .. } => String::new(),
        },
        TextField::User => settings.user.clone().unwrap_or_default(),
        TextField::AuthorityFile => path(&settings.tls.authority_file),
        TextField::CertificateFile => path(&settings.tls.client_certificate_file),
        TextField::KeyFile => path(&settings.tls.client_key_file),
        TextField::SshHost => ssh.map(|ssh| ssh.host.clone()).unwrap_or_default(),
        TextField::SshPort => ssh
            .and_then(|ssh| ssh.port)
            .map(|port| port.to_string())
            .unwrap_or_default(),
        TextField::SshUser => ssh.and_then(|ssh| ssh.user.clone()).unwrap_or_default(),
        TextField::SshKeyFile => ssh.map(|ssh| path(&ssh.key_file)).unwrap_or_default(),
        TextField::TimeZone => settings.time_zone.clone().unwrap_or_default(),
    }
}

fn seconds_text(seconds: Option<u64>) -> String {
    seconds
        .map(|seconds| seconds.to_string())
        .unwrap_or_default()
}

/// One host with the port of the port field, or several hosts with their own ports.
fn parse_hosts(text: &str, port: Option<u16>) -> Result<Vec<HostAddress>, String> {
    let hosts: Vec<&str> = text
        .split(',')
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .collect();
    match hosts.as_slice() {
        [] => Err("Enter the host of the server.".to_string()),
        [host] => Ok(vec![HostAddress::new(*host, port)]),
        hosts => hosts
            .iter()
            .map(|host| match host.rsplit_once(':') {
                // An IPv6 address has more than one colon and no port here.
                Some((name, own_port)) if !name.contains(':') => {
                    let own_port = own_port
                        .parse()
                        .map_err(|_| format!("\"{own_port}\" is not a port."))?;
                    Ok(HostAddress::new(name, Some(own_port)))
                }
                _ => Ok(HostAddress::new(*host, port)),
            })
            .collect(),
    }
}

fn server_name(settings: &ConnectionSettings) -> String {
    let hosts = match &settings.location {
        Location::Server { hosts, .. } => hosts
            .iter()
            .map(|host| {
                let port = host.port.or(settings.engine.default_port()).unwrap_or(0);
                format!("{}:{port}", host.host)
            })
            .collect::<Vec<_>>()
            .join(", "),
        Location::File(_) | Location::Memory => String::new(),
    };
    match &settings.ssh {
        Some(ssh) => format!("{hosts} through {}", ssh.host),
        None => hosts,
    }
}

/// A name for a data source that the user gave none.
fn default_name(settings: &ConnectionSettings) -> String {
    match &settings.location {
        Location::Server { hosts, database } => {
            let host = hosts.first().map_or("", |host| host.host.as_str());
            match database {
                Some(database) => format!("{database}@{host}"),
                None => format!("@{host}"),
            }
        }
        Location::File(path) => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| settings.engine.name().to_string()),
        Location::Memory => settings.engine.name().to_string(),
    }
}

impl EventEmitter<DismissEvent> for DataSourceDialog {}

impl ModalView for DataSourceDialog {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        if self.was_warned || self.state(cx) == self.initial {
            return DismissDecision::Dismiss(true);
        }
        self.was_warned = true;
        self.error =
            Some("There are changes that are not saved. Cancel again to drop them.".into());
        cx.notify();
        DismissDecision::Pending
    }
}

impl Focusable for DataSourceDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.input(TextField::Name) {
            Some(input) => input.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl Render for DataSourceDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_fields(window, cx);
        let metrics = Metrics::get(cx);
        let mut form = v_flex()
            .id("data-source-form")
            .size_full()
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);
        if let Some(message) = &self.message {
            form = form.child(
                Banner::new()
                    .severity(Severity::Warning)
                    .child(Label::new(message.clone())),
            );
        }
        form = match &self.unsupported {
            Some(reason) => form.child(Banner::new().severity(Severity::Warning).child(
                Label::new(format!(
                    "{reason} Feather lists this data source and changes nothing in it."
                )),
            )),
            None => {
                let rows = match self.tab {
                    DialogTab::General => self.render_general(window, cx),
                    DialogTab::Options => self.render_options(window, cx),
                    DialogTab::SshSsl => self.render_ssh_and_tls(window, cx),
                    DialogTab::Schemas => self.render_schemas(cx),
                    DialogTab::Advanced => self.render_advanced(cx),
                };
                form.children(rows)
                    .when(self.tab == DialogTab::General, |this| {
                        this.child(self.render_test(cx))
                    })
            }
        };
        let tabs = h_flex()
            .px(metrics.dialog_inset_x.rems())
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .children(DialogTab::ALL.into_iter().enumerate().map(|(index, tab)| {
                Button::new(("data-source-tab", index), tab.name())
                    .label_size(LabelSize::Small)
                    .toggle_state(tab == self.tab)
                    .tab_index(0isize)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        cx.notify();
                    }))
            }));
        let title = if self.source.is_some() {
            "Data Source"
        } else {
            "New Data Source"
        };
        let is_dirty = self.is_dirty(cx);
        let details = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .px(metrics.dialog_inset_x.rems())
                    .py(metrics.dialog_inset_y.rems())
                    .child(Headline::new(title).size(HeadlineSize::XSmall)),
            )
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(form)
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
            .children(self.render_move_question(cx))
            .children(self.error.clone().map(|error| {
                div()
                    .px(metrics.dialog_inset_x.rems())
                    .child(Label::new(error).color(Color::Error))
            }))
            .child(
                h_flex()
                    .px(metrics.dialog_inset_x.rems())
                    .py(metrics.dialog_inset_y.rems())
                    .gap(metrics.dialog_button_gap.rems())
                    .justify_end()
                    .child(
                        Button::new("reset-data-source", "Reset")
                            .for_dialog()
                            .tab_index(0isize)
                            .disabled(!is_dirty)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let source = this.source.clone();
                                this.load(source, window, cx)
                            })),
                    )
                    .child(
                        Button::new("cancel-data-source", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("apply-data-source", "Apply")
                            .for_dialog()
                            .tab_index(0isize)
                            .disabled(!is_dirty || self.is_saving)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                    .child(
                        Button::new("save-data-source", "OK")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .loading(self.is_saving)
                            .disabled(self.is_saving)
                            .key_binding(KeyBinding::for_action(&SecondaryConfirm, cx))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save(&SecondaryConfirm, window, cx)
                            })),
                    ),
            );
        h_flex()
            .id("data-source-dialog")
            .key_context("DatabaseSourceDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::save))
            .on_action(
                cx.listener(|this, _: &NewDataSource, window, cx| {
                    this.add(this.engine, window, cx)
                }),
            )
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(60.))
            .max_w(modal_max_width(window))
            .h(rems(44.))
            .max_h(modal_max_height(window))
            .overflow_hidden()
            .items_start()
            .child(self.render_list(cx))
            .child(details)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_hosts_have_ports_of_their_own() {
        assert_eq!(
            parse_hosts("db.example.com", Some(5433)).unwrap(),
            [HostAddress::new("db.example.com", Some(5433))]
        );
        assert_eq!(
            parse_hosts("a.example.com:1, b.example.com", None).unwrap(),
            [
                HostAddress::new("a.example.com", Some(1)),
                HostAddress::new("b.example.com", None)
            ]
        );
        assert_eq!(
            parse_hosts("::1", None).unwrap(),
            [HostAddress::new("::1", None)]
        );
        assert!(parse_hosts(" , ", None).is_err());
        assert!(parse_hosts("a:x, b", None).is_err());
    }
}
