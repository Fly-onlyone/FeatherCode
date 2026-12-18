# Notices

## Origin

Feather IDE is a modified version of the Zed editor (https://github.com/zed-industries/zed), based on release v1.31.0. Copyright Zed Industries, Inc. It has been modified by the Feather IDE contributors since 2026-12-03.

Zed's editor code is used under the GNU General Public License, version 3 or later (see `LICENSE-GPL`), and GPUI (`crates/gpui`) under the Apache License 2.0 (see `LICENSE-APACHE`). The licence files and copyright notices in the source tree remain in place.

Feather IDE is an independent project. It is not affiliated with, endorsed by or sponsored by Zed Industries. Zed is a trademark of its owner.

## Third-party assets in Feather IDE

Assets added on top of the upstream Zed code. Upstream Zed notices stay in the existing license files.

| Asset | Source (tag or commit) | Licence | Location |
|---|---|---|---|
| Inter 4.1 (Regular, Italic, Medium, SemiBold, Bold, Bold Italic) | https://github.com/rsms/inter, tag v4.1 (e3a3d4c57d5e), release zip `extras/ttf` | SIL OFL 1.1 | `assets/fonts/inter/` (licence: `OFL.txt`) |
| JetBrains Mono 2.304 (Regular, Italic, Bold, Bold Italic) | https://github.com/JetBrains/JetBrainsMono, tag v2.304 (cd5227bd1f61), release zip `fonts/ttf` | SIL OFL 1.1 | `assets/fonts/jetbrains-mono/` (licence: `OFL.txt`) |
| Material Oceanic and Material Oceanic Contrast colours (ported to a Zed theme) | https://github.com/AtomMaterialUI/material-theme-ui-lite, commit 177403842fdea09d38e0c30a9f2d4e655456ef3d (`themes/regular/Material Oceanic.theme.json`, `themes/contrast/Material Oceanic Contrast.theme.json`, `colors/Material Oceanic.xml`) | MIT, Copyright (c) 2015-2022 Elior Boukhobza | `assets/themes/material/material.json` (licence: `LICENSE`, also in `assets/themes/LICENSES`) |
| Material file icons, folder, json, markdown, yaml, toml, terminal, image, lock, document, settings, c, cpp (verbatim SVGs) | https://github.com/material-extensions/vscode-material-icon-theme, tag v5.41.0 (commit c983b865539c), `icons/` | MIT, Copyright (c) 2025 Material Extensions | `assets/icons/material_file_icons/` (licence: `LICENSE`, also in `assets/icons/LICENSES`) |
| Rust, Python, Go, Java, JavaScript, TypeScript, HTML, CSS, version-control and open-folder icons | Drawn for Feather IDE as plain letter badges; not taken from any third party, to avoid language logos | GPL-3.0-or-later (same as Feather IDE) | `assets/icons/feather_file_icons/` |

The icon theme `Material File Icons` is defined in `assets/icons/material_file_icons/material_file_icons.json`. Icons it does not define fall back to Zed's default file icons.
