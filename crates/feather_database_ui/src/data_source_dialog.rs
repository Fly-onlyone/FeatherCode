//! The dialog of one data source: how to reach the server, and who the user is there. Only what the
//! user changed is written, and the password goes into the credential store.

use crate::{
    describe_error, show_notice,
    store::{DatabaseStore, PasswordChange, SaveRequest, SourceId},
    update_in,
};
use feather_database::{
    ConnectionSettings, Engine, HostAddress, JdbcUrl, Location, Password, SshSettings, Support,
    TlsMode, credentials::is_same_server, test_connection,
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions,
    Render, ScrollHandle, Subscription, Task, Window,
};
use gpui_tokio::Tokio;
use menu::{Cancel, SecondaryConfirm};
use project::WorktreeId;
use std::path::PathBuf;
use ui::{
    Banner, ContextMenu, DropdownMenu, DropdownStyle, KeyBinding, Metrics, Severity, SwitchField,
    ToggleState, Tooltip, WithScrollbar as _, prelude::*,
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
    AuthorityFile,
    CertificateFile,
    KeyFile,
    SshHost,
    SshPort,
    SshUser,
    SshKeyFile,
    TimeZone,
}

impl TextField {
    const ALL: [Self; 15] = [
        Self::Name,
        Self::Host,
        Self::Port,
        Self::Database,
        Self::File,
        Self::User,
        Self::Password,
        Self::AuthorityFile,
        Self::CertificateFile,
        Self::KeyFile,
        Self::SshHost,
        Self::SshPort,
        Self::SshUser,
        Self::SshKeyFile,
        Self::TimeZone,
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
            Self::AuthorityFile => "Certificate of the authority",
            Self::CertificateFile => "Certificate of the user",
            Self::KeyFile => "Key of the user",
            Self::SshHost => "SSH host",
            Self::SshPort => "SSH port",
            Self::SshUser => "SSH user",
            Self::SshKeyFile => "SSH key file",
            Self::TimeZone => "Time zone",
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
            Self::AuthorityFile => "The authorities of the system",
            Self::CertificateFile | Self::KeyFile => "None",
            Self::SshHost => "A host name, or a host of ~/.ssh/config",
            Self::SshPort => "22",
            Self::SshUser => "The one of ~/.ssh/config",
            Self::SshKeyFile => "The keys that ssh finds itself",
            Self::TimeZone => "The one of the server, such as Europe/Berlin",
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
        let known = source.as_ref().and_then(|id| {
            let store = store.read(cx);
            let source = store.source(id)?;
            Some((source.data.name.clone(), source.data.support.clone()))
        });
        let (name, original, unsupported) = match known {
            Some((name, Support::Supported(settings))) => (name, Some(settings), None),
            Some((name, Support::Unsupported(reason))) => (name, None, Some(reason.into())),
            None => (String::new(), None, None),
        };
        let mut subscriptions = Vec::new();
        let dialog = cx.weak_entity();
        let fields: Vec<_> = TextField::ALL
            .into_iter()
            .map(|field| {
                let text = match (&original, field) {
                    (_, TextField::Name) => name.clone(),
                    (Some(settings), field) => initial_text(settings, field),
                    (None, TextField::Host) => "localhost".to_string(),
                    (None, _) => String::new(),
                };
                let input = cx.new(|cx| {
                    let mut input = InputField::new(window, cx, field.placeholder())
                        .label(field.label())
                        .tab_index(0);
                    if field == TextField::Password {
                        input = input.masked(true);
                    }
                    input.set_text(&text, window, cx);
                    input
                });
                let editor = input.read(cx).editor().clone();
                let dialog = dialog.clone();
                subscriptions.push(editor.subscribe(
                    Box::new(move |event, _, cx| {
                        if event == ErasedEditorEvent::BufferEdited {
                            // The dialog was closed when this fails.
                            dialog.update(cx, |this, cx| this.edited(cx)).ok();
                        }
                    }),
                    window,
                    cx,
                ));
                (field, input)
            })
            .collect();
        if let Some(id) = &source {
            let stored = store.update(cx, |store, cx| store.has_stored_password(id, cx));
            cx.spawn(async move |this, cx| {
                let has_stored_password = stored.await;
                // The dialog was closed when this fails.
                this.update(cx, |this, cx| {
                    this.has_stored_password = has_stored_password;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let mut this = Self {
            store,
            source,
            engine: original
                .as_ref()
                .map_or(Engine::PostgreSql, |settings| settings.engine),
            is_read_only: original.as_ref().is_some_and(|settings| settings.read_only),
            tls_mode: original.as_ref().map(|settings| settings.tls.mode),
            uses_ssh: original
                .as_ref()
                .is_some_and(|settings| settings.ssh.is_some()),
            original,
            unsupported,
            message,
            fields,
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
            _subscriptions: subscriptions,
        };
        this.initial = this.state(cx);
        this
    }

    /// Everything the user can change, to find out whether something is.
    fn state(&self, cx: &App) -> String {
        let mut state = format!(
            "{:?} {} {:?} {} {}",
            self.engine, self.is_read_only, self.tls_mode, self.uses_ssh, self.forgets_password
        );
        for (_, input) in &self.fields {
            state.push('\n');
            state.push_str(&input.read(cx).text(cx));
        }
        state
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
    pub fn url(&self, cx: &App) -> Option<String> {
        let location = self.location(cx).ok()?;
        Some(JdbcUrl::new(self.engine, location).to_text())
    }

    fn typed_password(&self, cx: &App) -> Option<Password> {
        if self.engine == Engine::Sqlite {
            return None;
        }
        self.optional(TextField::Password, cx).map(Password::new)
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

    pub fn save(&mut self, _: &SecondaryConfirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving || self.unsupported.is_some() {
            return;
        }
        let settings = match self.settings(cx) {
            Ok(settings) => settings,
            Err(error) => return self.fail(error, cx),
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
        };
        let save = self.store.update(cx, |store, cx| store.save(request, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = save.await;
            update_in(&this, cx, |this, _, cx| {
                this.is_saving = false;
                match result {
                    Ok(_) => {
                        this.was_warned = true;
                        cx.emit(DismissEvent);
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
        self.save(&SecondaryConfirm, window, cx);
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

    fn render_server(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .items_start()
                    .gap(Metrics::get(cx).dialog_column_gap.rems())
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
                    ),
            )
            .child(self.render_field(TextField::Database, cx))
            .child(self.render_field(TextField::User, cx))
            .child(self.render_password(cx))
            .child(self.render_tls(window, cx))
            .child(
                SwitchField::new(
                    "database-ssh",
                    Some("Connect through an SSH tunnel"),
                    Some(
                        "It uses the ssh program of the system, with its keys and settings.".into(),
                    ),
                    self.uses_ssh,
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        this.uses_ssh = *state == ToggleState::Selected;
                        this.edited(cx);
                    }),
                )
                .tab_index(0),
            )
            .when(self.uses_ssh, |this| {
                this.child(self.render_field(TextField::SshHost, cx))
                    .child(self.render_field(TextField::SshPort, cx))
                    .child(self.render_field(TextField::SshUser, cx))
                    .child(self.render_field(TextField::SshKeyFile, cx))
            })
            .child(self.render_field(TextField::TimeZone, cx))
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
        TextField::Name | TextField::Password => String::new(),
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
        let title = if self.source.is_some() {
            "Data Source"
        } else {
            "New Data Source"
        };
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
                let url = self.url(cx);
                form.child(self.render_field(TextField::Name, cx))
                    .child(self.render_engine(window, cx))
                    .child(if self.engine == Engine::Sqlite {
                        self.render_field(TextField::File, cx)
                    } else {
                        self.render_server(window, cx)
                    })
                    .child(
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
                        .tab_index(0),
                    )
                    .children(url.map(|url| {
                        v_flex()
                            .gap(metrics.dialog_label_gap.rems())
                            .child(Label::new("URL").size(LabelSize::Small))
                            .child(
                                Label::new(url)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .buffer_font(cx),
                            )
                    }))
                    .child(self.render_test(cx))
            }
        };
        let can_save = self.unsupported.is_none();
        v_flex()
            .id("data-source-dialog")
            .key_context("DatabaseSourceDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::save))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(40.))
            .h(rems(44.))
            .max_h(modal_max_height(window))
            .overflow_hidden()
            .child(
                div()
                    .px(metrics.dialog_inset_x.rems())
                    .py(metrics.dialog_inset_y.rems())
                    .child(Headline::new(title).size(HeadlineSize::XSmall)),
            )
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
                        Button::new("cancel-data-source", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .when(can_save, |this| {
                        this.child(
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
                        )
                    }),
            )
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
