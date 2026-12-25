//! Where the guide of `docs/guide` can be read.

/// The guide is published from `docs/guide` to this address.
pub const GUIDE_URL: &str = "https://fly-3.gitbook.io/feather/";

// The pages that the program names. A test checks that each of them is in the guide.
pub const DEBUGGER: &str = "run-and-debug/debugger.md";
pub const PRIVACY: &str = "reference/privacy.md";
pub const TROUBLESHOOTING: &str = "troubleshooting.md";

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
    }

    #[test]
    fn test_every_page_that_the_program_names_is_in_the_guide() {
        let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide");
        let summary = std::fs::read_to_string(guide.join("SUMMARY.md")).unwrap();
        let pages = LEARN_PAGES.into_iter().map(|(_, page)| page).chain([
            DEBUGGER,
            PRIVACY,
            TROUBLESHOOTING,
        ]);
        for page in pages {
            assert!(guide.join(page).is_file(), "{page} is not in docs/guide");
            assert!(
                summary.contains(&format!("]({page})")),
                "{page} is not in SUMMARY.md"
            );
        }
    }
}
