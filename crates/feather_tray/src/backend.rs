//! What the popup needs from the computer, behind a trait so that its tests can go without.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use feather_background::{BackgroundAgent, BackgroundRequest};
use feather_update::{AvailableRelease, Sha256Digest, UpdateHold};
use futures::{FutureExt as _, channel::mpsc::UnboundedSender, future::BoxFuture};
use http_client::HttpClient;
use semver::Version;
use util::ResultExt as _;

use crate::{
    install::{self, InstallRequest},
    installation::{self, IdeState, Installation, RunningSession},
    projects::{self, Project},
    releases::{self, KnownReleases},
    tray_settings::{LoginStart, TraySettings},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    Ide,
    IdeSettings,
    Project(Vec<PathBuf>),
    ProjectInNewWindow(Vec<PathBuf>),
    /// Shows a folder of a project in Explorer.
    ProjectFolder(PathBuf),
    InstallFolder,
    Uninstaller,
}

impl OpenTarget {
    /// Whether a window of the IDE appears, and not one of another program.
    pub fn is_shown_by_ide(&self) -> bool {
        match self {
            Self::Ide | Self::IdeSettings | Self::Project(_) | Self::ProjectInNewWindow(_) => true,
            Self::ProjectFolder(_) | Self::InstallFolder | Self::Uninstaller => false,
        }
    }
}

/// A change of the installed version whose installer is downloaded and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedChange {
    pub version: Version,
    pub installer: PathBuf,
    pub digest: Sha256Digest,
    pub restores_database: bool,
    pub opens_ide: bool,
    /// Set when going back: automatic updates then install nothing up to this version.
    pub held_through: Option<Version>,
}

/// The methods may block, so the popup calls them from background threads.
pub trait TrayBackend: Send + Sync + 'static {
    fn installed_version(&self) -> Result<Version>;
    /// What the last check found, without a connection.
    fn known_releases(&self) -> Option<KnownReleases>;
    /// Asks GitHub.
    fn releases(&self) -> BoxFuture<'static, Result<Vec<AvailableRelease>>>;
    /// Sends the downloaded part of the whole to `progress` until the download ends.
    fn download(
        &self,
        release: AvailableRelease,
        progress: UnboundedSender<f32>,
    ) -> BoxFuture<'static, Result<(PathBuf, Sha256Digest)>>;
    fn ide_is_running(&self) -> Result<bool>;
    /// Asks the windows of the IDE to close, as a click on their close button does.
    fn close_ide_windows(&self) -> Result<()>;
    fn ide_state(&self) -> Result<IdeState>;
    /// The agents that work in closed windows of the running IDE.
    fn background_agents(&self) -> Result<Vec<BackgroundAgent>>;
    /// The sessions that run in the IDE, in closed windows and in open ones.
    fn running_sessions(&self) -> Result<Vec<RunningSession>>;
    fn send_to_ide(&self, request: BackgroundRequest) -> Result<()>;
    fn has_database_copy(&self, version: &Version) -> bool;
    /// What going back to an older version keeps automatic updates from installing.
    fn update_hold(&self) -> Option<UpdateHold>;
    /// Starts the installation in another process. This one has to end afterwards.
    fn start_installation(&self, change: PreparedChange) -> Result<()>;
    fn projects(&self) -> Result<Vec<Project>>;
    fn set_pinned(&self, project: &Project, pinned: bool) -> Result<()>;
    fn open(&self, target: OpenTarget) -> Result<()>;
    fn starts_with_windows(&self) -> bool;
    fn set_starts_with_windows(&self, starts: bool) -> Result<()>;
}

pub struct SystemBackend {
    installation: Installation,
    http_client: Arc<dyn HttpClient>,
}

impl SystemBackend {
    pub fn new() -> Result<Self> {
        let installation = Installation::of_this_program()?;
        installation.repair_interrupted_update().log_err();
        Ok(Self {
            installation,
            http_client: releases::http_client()?,
        })
    }
}

impl TrayBackend for SystemBackend {
    fn installed_version(&self) -> Result<Version> {
        self.installation.installed_version()
    }

    fn known_releases(&self) -> Option<KnownReleases> {
        releases::known(&releases::known_releases_file())
    }

    fn releases(&self) -> BoxFuture<'static, Result<Vec<AvailableRelease>>> {
        let client = self.http_client.clone();
        async move { releases::fetch(client, &releases::known_releases_file()).await }.boxed()
    }

    fn download(
        &self,
        release: AvailableRelease,
        progress: UnboundedSender<f32>,
    ) -> BoxFuture<'static, Result<(PathBuf, Sha256Digest)>> {
        let http_client = self.http_client.clone();
        async move {
            let path = install::installer_path(&release.version);
            let digest = releases::download(http_client, release, &path, move |fraction| {
                if let Some(fraction) = fraction
                    && progress.unbounded_send(fraction).is_err()
                {
                    log::debug!("nobody waits for the progress of the download");
                }
            })
            .await?;
            Ok((path, digest))
        }
        .boxed()
    }

    fn ide_is_running(&self) -> Result<bool> {
        self.installation.ide_is_running()
    }

    fn close_ide_windows(&self) -> Result<()> {
        self.installation.close_ide_windows()
    }

    fn ide_state(&self) -> Result<IdeState> {
        self.installation.ide_state()
    }

    fn background_agents(&self) -> Result<Vec<BackgroundAgent>> {
        self.installation.background_agents()
    }

    fn running_sessions(&self) -> Result<Vec<RunningSession>> {
        self.installation.running_sessions()
    }

    fn send_to_ide(&self, request: BackgroundRequest) -> Result<()> {
        self.installation.send_to_ide(request)
    }

    fn has_database_copy(&self, version: &Version) -> bool {
        installation::database_backups().exists(version)
    }

    fn update_hold(&self) -> Option<UpdateHold> {
        UpdateHold::load(&install::update_hold_path())
            .log_err()
            .flatten()
    }

    fn start_installation(&self, change: PreparedChange) -> Result<()> {
        install::start(&InstallRequest {
            version: change.version,
            installer: change.installer,
            digest: change.digest,
            install_folder: self.installation.folder().to_path_buf(),
            restores_database: change.restores_database,
            opens_ide: change.opens_ide,
            held_through: change.held_through,
        })
    }

    fn projects(&self) -> Result<Vec<Project>> {
        let settings = TraySettings::load(&TraySettings::default_path())?;
        projects::load(&installation::database_path(), &settings.pinned_projects)
    }

    fn set_pinned(&self, project: &Project, pinned: bool) -> Result<()> {
        TraySettings::update(&TraySettings::default_path(), |settings| {
            settings.set_pinned(&project.folders, pinned);
        })
    }

    fn open(&self, target: OpenTarget) -> Result<()> {
        if target.is_shown_by_ide() {
            self.installation.wake_ide().log_err();
        }
        let mut command = match target {
            OpenTarget::Ide => self.installation.open_command(),
            OpenTarget::IdeSettings => self.installation.open_settings_command(),
            OpenTarget::Project(folders) => self.installation.open_project_command(&folders),
            OpenTarget::ProjectInNewWindow(folders) => {
                self.installation.open_in_new_window_command(&folders)
            }
            OpenTarget::ProjectFolder(folder) => installation::show_in_explorer_command(&folder)?,
            OpenTarget::InstallFolder => self.installation.show_folder_command()?,
            OpenTarget::Uninstaller => self.installation.uninstall_command()?,
        };
        installation::start(&mut command)?;
        Ok(())
    }

    fn starts_with_windows(&self) -> bool {
        LoginStart::new().is_on()
    }

    fn set_starts_with_windows(&self, starts: bool) -> Result<()> {
        if starts {
            LoginStart::new().turn_on(&self.installation.tray_program())
        } else {
            LoginStart::new().turn_off()
        }
    }
}
