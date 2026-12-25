//! Feather: what a search in the settings finds first. Every hit has a rank, from a word in the name
//! of an option down to its description, and Enter and F3 walk through the hits.

use gpui::{Context, ListOffset, ScrollStrategy, px};
use release_channel::brand_text;

use crate::{SettingsPageItem, SettingsWindow};

/// The words that users of other editors type for an option: its page, its section (empty for any),
/// its name, and the words. Only what the name itself does not say belongs here.
const KNOWN_WORDS: &[(&str, &str, &str, &str)] = &[
    (
        "Font",
        "Editor Font",
        "Font Size",
        "zoom scale text bigger smaller magnify",
    ),
    (
        "Appearance",
        "UI Font",
        "Font Size",
        "zoom scale text bigger smaller magnify interface",
    ),
    // The button's section is left open, so that it can be placed anywhere on the page.
    (
        "Appearance",
        "",
        "Background Image",
        "wallpaper picture photo",
    ),
    (
        "Appearance",
        "Theme",
        "Theme Mode",
        "dark light color colour scheme night day appearance",
    ),
    (
        "Appearance",
        "Theme",
        "UI Density",
        "compact comfortable spacing",
    ),
    (
        "Appearance",
        "Layout",
        "Tool Window Stripes",
        "activity bar bars sidebar",
    ),
    ("Appearance", "Title Bar", "Show Title Bar", "full screen"),
    ("Appearance", "Title Bar", "Show Menu Bar", "main menu"),
    (
        "Appearance",
        "Status Bar",
        "Caret Position Format",
        "line column selection",
    ),
    (
        "System Settings",
        "General Settings",
        "Confirm Before Exiting",
        "confirm exit quit close",
    ),
    (
        "Keymap",
        "Base Keymap",
        "Base Keymap",
        "keyboard shortcut shortcuts keybinding keybindings key bindings hotkey hotkeys",
    ),
    (
        "Code Style",
        "Code Style",
        "All Languages",
        "word wrap tabs spaces indentation whitespace line endings separator eol crlf lf trim \
         insert format reformat",
    ),
    (
        "Editor Appearance",
        "Cursor",
        "Cursor Blink",
        "caret blinking",
    ),
    ("Editor Appearance", "Cursor", "Cursor Shape", "caret"),
    (
        "Editor Appearance",
        "Guides",
        "Show Wrap Guides",
        "ruler rulers right margin column",
    ),
    (
        "Editor Appearance",
        "Gutter",
        "Show Folds",
        "folding collapse expand",
    ),
    ("General", "Scrolling", "Sticky Scroll", "sticky lines"),
    (
        "General",
        "Signature Help",
        "Auto Signature Help",
        "parameter info",
    ),
    (
        "General",
        "Hover Popover",
        "Enabled",
        "quick documentation tooltip",
    ),
    (
        "General",
        "Multi-File Views",
        "Diff View Style",
        "side by side unified split",
    ),
    ("Editor Tabs", "Tab Bar", "Maximum Tabs", "tab limit"),
    ("System Settings", "Auto Save", "Auto Save Mode", "autosave"),
    (
        "System Settings",
        "Restore at Startup",
        "Restore On Startup",
        "reopen last project session previous",
    ),
    (
        "System Settings",
        "Restore at Startup",
        "Restore Unsaved Files",
        "hot exit backup",
    ),
    ("System Settings", "Network", "Proxy", "http https socks"),
    (
        "System Settings",
        "Auto Update",
        "Auto Update",
        "check updates upgrade version",
    ),
    (
        "System Settings",
        "Security",
        "Trust All Projects By Default",
        "restricted mode trusted",
    ),
    (
        "File Types",
        "File Scan",
        "File Scan Exclusions",
        "exclude excluded ignore ignored folders hide",
    ),
    (
        "Version Control",
        "Inline Git Blame",
        "Enabled",
        "annotate author",
    ),
    (
        "Tool Windows",
        "Project",
        "Project Window Position",
        "explorer sidebar file tree",
    ),
    ("AI", "General", "Disable AI", "copilot assistant agent"),
];

pub(crate) fn split_into_words(parts: &[&str]) -> Vec<String> {
    parts
        .iter()
        .flat_map(|part| {
            part.split(|character: char| !character.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(|word| word.to_lowercase())
        })
        .collect()
}

/// The words that find one item of a page, by how much they say about it.
#[derive(Default)]
pub(crate) struct SearchWords {
    /// The names of the option and of the options behind it.
    name: Vec<String>,
    /// The titles of its page and section.
    section: Vec<String>,
    /// Other words it is known by.
    known: Vec<String>,
    description: Vec<String>,
}

/// The order of the hits; less is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    /// The sum over the words of the query of how well each one fits.
    fit: u32,
    /// The words that the section does not have, so that of two options with one name the one in
    /// the section that was asked for comes first.
    outside_section: u32,
}

impl Rank {
    /// A hit that only the fuzzy search found.
    const FUZZY: Self = Self {
        fit: u32::MAX,
        outside_section: u32::MAX,
    };
}

impl SearchWords {
    /// `None` unless every word of the query is found.
    pub(crate) fn rank(&self, query: &[String]) -> Option<Rank> {
        if query.is_empty() {
            return None;
        }
        let starts = |words: &[String], query_word: &str| {
            words.iter().any(|word| word.starts_with(query_word))
        };
        let mut rank = Rank {
            fit: 0,
            outside_section: 0,
        };
        for query_word in query {
            let in_section = starts(&self.section, query_word);
            rank.fit += if self.name.contains(query_word) {
                0
            } else if starts(&self.name, query_word) {
                1
            } else if in_section {
                2
            } else if starts(&self.known, query_word) {
                3
            } else if starts(&self.description, query_word) {
                4
            } else {
                return None;
            };
            rank.outside_section += u32::from(!in_section);
        }
        Some(rank)
    }
}

/// The words of an item, as the window shows them.
pub(crate) fn words_of(page: &str, section: &str, item: &SettingsPageItem) -> SearchWords {
    let mut names: Vec<&str> = Vec::new();
    let mut known: Vec<&str> = Vec::new();
    let (name, description) = match item {
        SettingsPageItem::SectionHeader(header) => {
            return SearchWords {
                section: split_into_words(&[header]),
                ..SearchWords::default()
            };
        }
        SettingsPageItem::SettingItem(setting) => (setting.title, Some(setting.description)),
        SettingsPageItem::DynamicItem(dynamic) => {
            names.extend(dynamic.fields.iter().flatten().map(|field| field.title));
            (
                dynamic.discriminant.title,
                Some(dynamic.discriminant.description),
            )
        }
        SettingsPageItem::SubPageLink(link) => {
            known.extend(link.search_aliases);
            (link.title.as_ref(), link.description.as_deref())
        }
        SettingsPageItem::ActionLink(link) => (link.title.as_ref(), link.description.as_deref()),
    };
    known.extend(
        KNOWN_WORDS
            .iter()
            .filter(|(known_page, known_section, known_name, _)| {
                *known_page == page
                    && (known_section.is_empty() || *known_section == section)
                    && *known_name == name
            })
            .map(|(_, _, _, words)| *words),
    );
    names.push(name);
    // The settings of all languages stand behind one button.
    if let SettingsPageItem::SubPageLink(link) = item {
        names.extend(crate::feather_code_style::option_names(page, &link.title));
    }
    let names: Vec<_> = names.into_iter().map(brand_text).collect();
    let names: Vec<&str> = names.iter().map(|name| name.as_ref()).collect();
    let description = brand_text(description.unwrap_or_default());
    SearchWords {
        name: split_into_words(&names),
        section: split_into_words(&[page, section]),
        known: split_into_words(&known),
        description: split_into_words(&[&description]),
    }
}

/// A title of the tree, with the number of hits behind it during a search.
pub(crate) fn counted_label(label: &str, hits: usize) -> String {
    if hits == 0 {
        label.to_string()
    } else {
        format!("{label} ({hits})")
    }
}

impl SettingsWindow {
    /// Chooses the best of the matches as the current hit. `matches` are in the order of the tree,
    /// followed by the fuzzy ones by their score.
    pub(crate) fn choose_best_hit(&mut self, matches: &[usize], query: &str) {
        // A link to a setting names its key, whose words are not ranked.
        let query_words = if query.starts_with('#') {
            Vec::new()
        } else {
            split_into_words(&[query])
        };
        let Some(search_index) = self.search_index.as_ref() else {
            return;
        };
        self.dialog.current_hit = matches
            .iter()
            .enumerate()
            .filter_map(|(position, &key_index)| {
                let key = search_index.key_lut.get(key_index)?;
                let document = search_index.documents.get(key_index)?;
                let hit = (key.page_index, key.item_index);
                self.is_hit(hit).then(|| {
                    let rank = document.words.rank(&query_words).unwrap_or(Rank::FUZZY);
                    (rank, position, hit)
                })
            })
            .min()
            .map(|(_, _, hit)| hit);
    }

    /// Whether this is an option that the search found, and not the title of a section.
    fn is_hit(&self, (page_index, item_index): (usize, usize)) -> bool {
        let is_option = self
            .pages
            .get(page_index)
            .and_then(|page| page.items.get(item_index))
            .is_some_and(|item| !matches!(item, SettingsPageItem::SectionHeader(_)));
        is_option && self.search_match(page_index, item_index) == Some(true)
    }

    /// The hits in the order of the tree.
    pub(crate) fn search_hits(&self) -> Vec<(usize, usize)> {
        self.pages
            .iter()
            .enumerate()
            .flat_map(|(page_index, page)| {
                (0..page.items.len()).map(move |item_index| (page_index, item_index))
            })
            .filter(|&hit| self.is_hit(hit))
            .collect()
    }

    /// The number of hits on a page, or in the section whose title is the item `section`.
    pub(crate) fn hit_count(&self, page_index: usize, section: Option<usize>) -> usize {
        let Some(page) = self.pages.get(page_index) else {
            return 0;
        };
        let start = section.map_or(0, |header| header + 1);
        page.items
            .iter()
            .enumerate()
            .skip(start)
            .take_while(|(_, item)| {
                section.is_none() || !matches!(item, SettingsPageItem::SectionHeader(_))
            })
            .filter(|&(item_index, _)| self.is_hit((page_index, item_index)))
            .count()
    }

    /// Opens the page of the current hit and scrolls to it.
    pub(crate) fn show_current_hit(&mut self) {
        let Some((page_index, item_index)) = self.dialog.current_hit else {
            // What is open below a page would hide that there is nothing.
            self.sub_page_stack.clear();
            self.reset_list_state();
            return;
        };
        let section = self.pages.get(page_index).and_then(|page| {
            page.items
                .iter()
                .take(item_index)
                .rposition(|item| matches!(item, SettingsPageItem::SectionHeader(_)))
        });
        let entry_of = |item_index: Option<usize>| {
            self.navbar_entries
                .iter()
                .position(|entry| entry.page_index == page_index && entry.item_index == item_index)
        };
        // A page with its own view has no entry for the section that repeats its title.
        let Some(entry_index) = section
            .and_then(|section| entry_of(Some(section)))
            .or_else(|| entry_of(None))
        else {
            return;
        };
        self.open_navbar_entry_page(entry_index);
        self.reset_list_state();

        let Some(position) = self
            .visible_page_items()
            .position(|(index, _)| index == item_index)
        else {
            return;
        };
        // The list starts with the title of the page. The item above the hit is shown too.
        self.list_state.scroll_to(ListOffset {
            item_ix: position.saturating_sub(1) + 1,
            offset_in_item: px(0.),
        });
        if self.current_page_view().is_some() {
            self.dialog.view_scroll.scroll_to_item(position + 1);
        }
        if let Some(row) = self.nav_row_of(entry_index) {
            self.navbar_scroll_handle
                .scroll_to_item(row + 1, ScrollStrategy::Top);
        }
    }

    /// Goes to the hit after or before the current one, from page to page and around.
    pub(crate) fn step_search_hit(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.has_query {
            return;
        }
        let hits = self.search_hits();
        let page_index = self.current_page_index();
        // Another page may have been opened by hand since the last step.
        let current = self
            .dialog
            .current_hit
            .filter(|(hit_page, _)| *hit_page == page_index);
        let next = if forward {
            let from = current.map_or((page_index, 0), |(page, item)| (page, item + 1));
            hits.iter().find(|&&hit| hit >= from).or(hits.first())
        } else {
            let before = current.unwrap_or((page_index, 0));
            hits.iter().rev().find(|&&hit| hit < before).or(hits.last())
        };
        let Some(&next) = next else {
            return;
        };
        self.dialog.current_hit = Some(next);
        self.show_current_hit();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};

    use super::*;
    use crate::{NextSearchHit, PreviousSearchHit, feather_pages::tests::open_dialog};

    fn search(query: &str, settings_window: &Entity<SettingsWindow>, cx: &mut VisualTestContext) {
        settings_window.update_in(cx, |this, window, cx| {
            this.search_bar
                .update(cx, |editor, cx| editor.set_text(query, window, cx));
            this.update_matches(cx);
        });
        cx.run_until_parked();
    }

    fn name_of(item: &SettingsPageItem) -> &str {
        match item {
            SettingsPageItem::SectionHeader(header) => header,
            SettingsPageItem::SettingItem(setting) => setting.title,
            SettingsPageItem::DynamicItem(dynamic) => dynamic.discriminant.title,
            SettingsPageItem::SubPageLink(link) => &link.title,
            SettingsPageItem::ActionLink(link) => &link.title,
        }
    }

    /// The page, section and name of an item.
    fn place_of(
        settings_window: &SettingsWindow,
        (page_index, item_index): (usize, usize),
    ) -> (&'static str, &'static str, String) {
        let page = &settings_window.pages[page_index];
        let section = page
            .items
            .iter()
            .take(item_index)
            .rev()
            .find_map(|item| item.header_text())
            .unwrap_or_default();
        (page.title, section, name_of(&page.items[item_index]).into())
    }

    fn current_place(settings_window: &SettingsWindow) -> (&'static str, &'static str, String) {
        let hit = settings_window.dialog.current_hit.expect("a current hit");
        assert_eq!(settings_window.current_page_index(), hit.0);
        place_of(settings_window, hit)
    }

    #[test]
    fn a_name_beats_a_section_and_a_description() {
        let words = |name: &str, section: &str, known: &str, description: &str| SearchWords {
            name: split_into_words(&[name]),
            section: split_into_words(&[section]),
            known: split_into_words(&[known]),
            description: split_into_words(&[description]),
        };
        let query = split_into_words(&["zoom"]);
        let ranks: Vec<Rank> = [
            words("Mouse Wheel Zoom", "Scrolling", "", ""),
            words("Zoomed Padding", "Layout", "", ""),
            words("Speed", "Zoom", "", ""),
            words("Font Size", "Font", "zoom", ""),
            words("Buttons", "Tab Bar", "", "New, split and zoom."),
        ]
        .iter()
        .map(|words| words.rank(&query).expect("a hit"))
        .collect();
        assert!(ranks.windows(2).all(|pair| pair[0] < pair[1]), "{ranks:?}");
        assert!(ranks.iter().all(|rank| *rank < Rank::FUZZY));

        let size = words("Font Size", "UI Font", "", "");
        assert!(size.rank(&split_into_words(&["font size"])).is_some());
        assert!(size.rank(&split_into_words(&["font color"])).is_none());
    }

    #[gpui::test]
    async fn zoom_opens_an_option_named_after_it_and_counts_the_font_sizes(
        cx: &mut TestAppContext,
    ) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        search("zoom", &settings_window, cx);
        settings_window.read_with(cx, |this, _| {
            let hits: Vec<_> = this
                .search_hits()
                .into_iter()
                .map(|hit| place_of(this, hit))
                .collect();
            // The first option in the tree with the whole word in its name: the zoom of the whole
            // window where there is one, else the zoom with the mouse wheel.
            let named_zoom = hits
                .iter()
                .find(|hit| split_into_words(&[&hit.2]).contains(&"zoom".to_string()))
                .expect("an option named after the zoom");
            assert_eq!(&current_place(this), named_zoom);
            assert!(
                hits.contains(&("General", "Scrolling", "Mouse Wheel Zoom".into())),
                "{hits:?}"
            );
            for font in [("Font", "Editor Font"), ("Appearance", "UI Font")] {
                assert!(
                    hits.contains(&(font.0, font.1, "Font Size".into())),
                    "{hits:?}"
                );
            }
            for (page_index, page) in this.pages.iter().enumerate() {
                let expected = hits.iter().filter(|hit| hit.0 == page.title).count();
                assert_eq!(this.hit_count(page_index, None), expected, "{}", page.title);
            }
        });
    }

    #[gpui::test]
    async fn other_words_find_their_options(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        for (query, page, name) in [
            ("dark mode", "Appearance", "Theme Mode"),
            ("keyboard shortcut", "Keymap", "Base Keymap"),
            ("word wrap", "Code Style", "All Languages"),
            ("tab size", "Code Style", "All Languages"),
            ("autosave", "System Settings", "Auto Save Mode"),
            ("proxy", "System Settings", "Proxy"),
            ("full screen", "Appearance", "Show Title Bar"),
            ("status bar", "Appearance", "Show Status Bar"),
            ("confirm exit", "System Settings", "Confirm Before Exiting"),
            ("menu bar", "Appearance", "Show Menu Bar"),
        ] {
            search(query, &settings_window, cx);
            settings_window.read_with(cx, |this, _| {
                let place = current_place(this);
                assert_eq!((place.0, place.2.as_str()), (page, name), "{query}");
            });
        }
    }

    #[gpui::test]
    async fn enter_and_f3_walk_the_hits(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        search("font size", &settings_window, cx);
        settings_window.update_in(cx, |this, window, cx| {
            this.search_bar.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        let (hits, best) = settings_window.read_with(cx, |this, _| {
            (this.search_hits(), this.dialog.current_hit.expect("a hit"))
        });
        let start = hits.iter().position(|hit| *hit == best).expect("listed");
        assert!(hits.iter().any(|hit| hit.0 != best.0), "{hits:?}");

        for step in 1..=hits.len() {
            cx.dispatch_action(menu::Confirm);
            cx.run_until_parked();
            settings_window.read_with(cx, |this, _| {
                assert_eq!(
                    this.dialog.current_hit,
                    Some(hits[(start + step) % hits.len()])
                );
                current_place(this);
            });
        }
        cx.dispatch_action(PreviousSearchHit);
        cx.run_until_parked();
        settings_window.read_with(cx, |this, _| {
            assert_eq!(
                this.dialog.current_hit,
                Some(hits[(start + hits.len() - 1) % hits.len()])
            );
        });
        cx.dispatch_action(NextSearchHit);
        cx.run_until_parked();
        settings_window.read_with(cx, |this, _| {
            assert_eq!(this.dialog.current_hit, Some(best));
        });
    }

    #[gpui::test]
    async fn a_search_without_a_hit_has_no_current_one(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        search("qqqqzzzz", &settings_window, cx);
        settings_window.read_with(cx, |this, _| {
            assert!(this.has_no_search_results());
            assert_eq!(this.dialog.current_hit, None);
            assert!(this.search_hits().is_empty());
        });
    }

    #[gpui::test]
    async fn every_known_word_points_to_an_option(cx: &mut TestAppContext) {
        let (_, settings_window, cx) = open_dialog(cx).await;
        settings_window.read_with(cx, |this, _| {
            let places: Vec<_> = this
                .pages
                .iter()
                .enumerate()
                .flat_map(|(page_index, page)| {
                    (0..page.items.len()).map(move |item_index| (page_index, item_index))
                })
                .map(|item| place_of(this, item))
                .collect();
            let missing: Vec<_> = KNOWN_WORDS
                .iter()
                .filter(|(page, section, name, _)| {
                    !places.iter().any(|place| {
                        place.0 == *page
                            && (section.is_empty() || place.1 == *section)
                            && place.2 == *name
                    })
                })
                .map(|(page, section, name, _)| (page, section, name))
                .collect();
            assert!(missing.is_empty(), "{missing:?}");
        });
    }
}
