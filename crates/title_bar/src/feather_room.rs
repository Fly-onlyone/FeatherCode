//! What of the title bar fits into the window. A large zoom makes a window narrow in rems, and
//! then the names are cut first and the buttons that are used less give way.

use gpui::Window;

const LONGEST_NAME: usize = 40;
const SHORTEST_NAME: usize = 6;
/// The characters of each of the three names that one more rem of the window has room for.
const CHARACTERS_PER_REM: f32 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleBarRoom {
    /// Settings, and what the user added to the toolbar.
    pub shows_settings: bool,
    pub shows_new_session: bool,
    pub shows_search: bool,
    /// The most characters of the name of the project, the branch and the run configuration.
    pub name_length: usize,
}

impl TitleBarRoom {
    pub fn of(window: &Window) -> Self {
        Self::for_width(window.viewport_size().width / window.rem_size())
    }

    /// For a window that is `width` rems wide.
    pub fn for_width(width: f32) -> Self {
        let shows_settings = width >= 46.;
        let shows_new_session = width >= 44.;
        let shows_search = width >= 36.;
        // What the buttons shown and the buttons of the window take, without the names.
        let taken = if shows_settings {
            38.
        } else if shows_new_session {
            35.5
        } else if shows_search {
            27.
        } else {
            24.5
        };
        let name_length = ((width - taken) * CHARACTERS_PER_REM) as usize;
        Self {
            shows_settings,
            shows_new_session,
            shows_search,
            name_length: name_length.clamp(SHORTEST_NAME, LONGEST_NAME),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_names_are_cut_first_and_then_buttons_give_way() {
        // 1920 pixels at the usual size: everything is as it was.
        let usual = TitleBarRoom::for_width(120.);
        assert!(usual.shows_settings && usual.shows_new_session && usual.shows_search);
        assert_eq!(usual.name_length, LONGEST_NAME);

        // 1024 pixels at 125 percent: only the names are shorter.
        let narrow = TitleBarRoom::for_width(51.);
        assert!(narrow.shows_settings && narrow.shows_new_session && narrow.shows_search);
        assert!(narrow.name_length < 20);

        // 1024 pixels at 150 percent.
        let narrower = TitleBarRoom::for_width(42.6);
        assert!(!narrower.shows_settings && !narrower.shows_new_session);
        assert!(narrower.shows_search);

        // 1024 pixels at 200 percent.
        let narrowest = TitleBarRoom::for_width(32.);
        assert!(!narrowest.shows_search);
        assert_eq!(narrowest.name_length, SHORTEST_NAME);
    }
}
