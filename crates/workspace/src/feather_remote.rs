//! What asks for a project on another computer while `util::REMOTE_PROJECTS_ENABLED` is off.

use gpui::Context;
use remote::RemoteConnectionOptions;

use crate::{SerializedWorkspaceLocation, Toast, Workspace, notifications::NotificationId};

/// Whether this connection is one that cannot be made. The connection of the tests can.
pub fn is_unavailable(connection: &RemoteConnectionOptions) -> bool {
    !util::REMOTE_PROJECTS_ENABLED
        && matches!(
            connection,
            RemoteConnectionOptions::Ssh(_)
                | RemoteConnectionOptions::Wsl(_)
                | RemoteConnectionOptions::Docker(_)
        )
}

/// Whether a saved project is left out of the lists, because it cannot open.
pub fn is_unavailable_location(location: &SerializedWorkspaceLocation) -> bool {
    matches!(location, SerializedWorkspaceLocation::Remote(connection) if is_unavailable(connection))
}

struct RemoteProjectsUnavailable;

pub fn unavailable_notification() -> NotificationId {
    NotificationId::unique::<RemoteProjectsUnavailable>()
}

/// True when remote projects are off, after the window has said so instead of an attempt.
pub fn refuse(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if util::REMOTE_PROJECTS_ENABLED {
        return false;
    }
    workspace.show_toast(
        Toast::new(
            unavailable_notification(),
            util::REMOTE_PROJECTS_UNAVAILABLE,
        ),
        cx,
    );
    true
}
