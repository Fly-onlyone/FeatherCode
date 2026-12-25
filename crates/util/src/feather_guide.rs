//! Where the guide of `docs/guide` can be read.

/// The guide is published from `docs/guide` to this address.
pub const GUIDE_URL: &str = "https://fly-3.gitbook.io/feather/";

// The pages that the program names. A test checks that each of them is in the guide.
pub const DEBUGGER: &str = "run-and-debug/debugger.md";
pub const PRIVACY: &str = "reference/privacy.md";
pub const TROUBLESHOOTING: &str = "troubleshooting.md";
pub const SHORTCUTS: &str = "the-window/shortcuts.md";
pub const SETTINGS_FILES: &str = "reference/settings-and-files.md";
pub const RUN_CONFIGURATIONS: &str = "run-and-debug/run-configurations.md";
pub const LANGUAGES: &str = "editing/languages.md";
pub const THEMES: &str = "the-window/themes-and-density.md";

/// `guide_url(RUN_CONFIGURATIONS)`, for a link that has to be known when the program is built.
pub const RUN_CONFIGURATIONS_URL: &str =
    "https://fly-3.gitbook.io/feather/run-and-debug/run-configurations";

/// The pages that the Learn page of the start page offers, with their names there.
pub const LEARN_PAGES: [(&str, &str); 6] = [
    ("User Guide", "README.md"),
    ("Your first project", "getting-started/first-project.md"),
    (
        "Coming from a JetBrains IDE",
        "getting-started/coming-from-jetbrains.md",
    ),
    ("Keyboard shortcuts", "the-window/shortcuts.md"),
    ("Tool windows", "the-window/tool-windows.md"),
    ("Run and debug", "run-and-debug/README.md"),
];

/// The address of the page at `path` in `docs/guide`. The site has no `.md`, and a `README.md`
/// is the address of its folder.
pub fn guide_url(path: &str) -> String {
    let page = path.strip_suffix(".md").unwrap_or(path);
    let page = match page.strip_suffix("README") {
        Some(folder) if folder.is_empty() || folder.ends_with('/') => folder.trim_end_matches('/'),
        _ => page,
    };
    format!("{GUIDE_URL}{page}")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn named_pages() -> impl Iterator<Item = &'static str> {
        LEARN_PAGES.into_iter().map(|(_, page)| page).chain([
            DEBUGGER,
            PRIVACY,
            TROUBLESHOOTING,
            SHORTCUTS,
            SETTINGS_FILES,
            RUN_CONFIGURATIONS,
            LANGUAGES,
            THEMES,
        ])
    }

    #[test]
    fn test_the_address_of_a_page_has_no_extension_and_no_readme() {
        for (path, address) in [
            ("README.md", ""),
            ("troubleshooting.md", "troubleshooting"),
            ("run-and-debug/README.md", "run-and-debug"),
            ("run-and-debug/debugger.md", "run-and-debug/debugger"),
        ] {
            assert_eq!(guide_url(path), format!("{GUIDE_URL}{address}"), "{path}");
        }
        assert_eq!(guide_url(RUN_CONFIGURATIONS), RUN_CONFIGURATIONS_URL);
    }

    #[test]
    fn test_every_page_that_the_program_names_is_in_the_guide() {
        let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide");
        let summary = std::fs::read_to_string(guide.join("SUMMARY.md")).unwrap();
        for page in named_pages() {
            assert!(guide.join(page).is_file(), "{page} is not in docs/guide");
            assert!(
                summary.contains(&format!("]({page})")),
                "{page} is not in SUMMARY.md"
            );
        }
    }

    #[test]
    fn test_the_files_made_for_the_user_lead_to_pages_of_the_guide() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for file in [
            "keymaps/initial.json",
            "keymaps/linux/emacs.json",
            "settings/initial_debug_tasks.json",
            "settings/initial_local_debug_tasks.json",
            "settings/initial_local_settings.json",
            "settings/initial_server_settings.json",
            "settings/initial_tasks.json",
        ] {
            let text = std::fs::read_to_string(assets.join(file)).unwrap();
            let address = text
                .split_whitespace()
                .find(|word| word.starts_with(GUIDE_URL));
            assert!(
                named_pages().any(|page| address == Some(guide_url(page).as_str())),
                "{file}: {address:?}"
            );
        }
    }
}
