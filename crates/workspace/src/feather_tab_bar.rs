//! Feather: what another crate puts at the right end of the tab bar of every pane, such as the
//! counts of problems of the file in front.

use gpui::{AnyElement, App, Global, Window};

use crate::Pane;

/// Called while the pane renders, so it must not update the pane.
pub struct TabBarEnd(pub fn(&Pane, &mut Window, &mut App) -> Option<AnyElement>);

impl Global for TabBarEnd {}
