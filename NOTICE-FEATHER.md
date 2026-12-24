# Notices

## Origin

Feather is a modified version of the Zed editor (https://github.com/zed-industries/zed), based on release v1.33.0. Copyright Zed Industries, Inc. It has been modified by Fly since 2026-12-03.

Zed's editor code is used under the GNU General Public License, version 3 or later (see `LICENSE-GPL`), and GPUI (`crates/gpui`) under the Apache License 2.0 (see `LICENSE-APACHE`). The licence files and copyright notices in the source tree remain in place.

Feather is an independent project. It is not affiliated with, endorsed by or sponsored by Zed Industries. Zed is a trademark of its owner.

## Third-party assets in Feather

Assets added on top of the upstream Zed code. Upstream Zed notices stay in the existing license files.

| Asset | Source (tag or commit) | Licence | Location |
|---|---|---|---|
| Inter 4.1 (Regular, Italic, Medium, SemiBold, Bold, Bold Italic) | https://github.com/rsms/inter, tag v4.1 (e3a3d4c57d5e), release zip `extras/ttf` | SIL OFL 1.1 | `assets/fonts/inter/` (licence: `OFL.txt`) |
| JetBrains Mono 2.304 (Regular, Italic, Bold, Bold Italic) | https://github.com/JetBrains/JetBrainsMono, tag v2.304 (cd5227bd1f61), release zip `fonts/ttf` | SIL OFL 1.1 | `assets/fonts/jetbrains-mono/` (licence: `OFL.txt`) |
| Material theme colours and editor schemes (converted by `script/feather/themes/generate_themes.py`) | https://github.com/AtomMaterialUI/material-theme-ui-lite, commit 177403842fdea09d38e0c30a9f2d4e655456ef3d (`themes.yml`, `themes/regular`, `themes/contrast`, `colors/*.xml`) | MIT, Copyright (c) 2015-2022 Elior Boukhobza; the palettes under it are listed in Theme families | `assets/themes/material/material.json` (licences: `LICENSE`, also in `assets/themes/LICENSES`) |
| Material file icons for generic file types and the closed folder (verbatim SVGs, copied by `script/feather/themes/generate_icons.py`) | https://github.com/material-extensions/vscode-material-icon-theme, tag v5.41.0 (commit fc676cab6b20), `icons/` | MIT, Copyright (c) 2025 Material Extensions | `assets/icons/material_file_icons/` (licence: `LICENSE`, also in `assets/icons/LICENSES`) |
| Letter badges for languages, tools and companies, named folders in closed and open form, the open folder and the version-control icon | Drawn for Feather; not taken from any third party, to avoid logos | GPL-3.0-or-later (same as Feather) | `assets/icons/feather_file_icons/` |
| Icons for the kinds of symbol in code completion | Drawn for Feather; not taken from any third party | GPL-3.0-or-later (same as Feather) | `assets/icons/feather_symbol_icons/` |
| The feather of the agent, the signs for predictions and settings sources, the logo images, stamps and badge, which replace the upstream logo under the upstream file names (the Copilot mark in `zed_x_copilot.svg` and the frames and words of the stamps are upstream's) | Drawn for Feather; not taken from any third party | GPL-3.0-or-later (same as Feather) | `assets/icons/ai_zed.svg`, `assets/icons/zed_*.svg`, `assets/images/`, `assets/badge/` |
| Icons of a temporary breakpoint, enabled and disabled | Drawn for Feather; not taken from any third party | GPL-3.0-or-later (same as Feather) | `assets/icons/debug_temporary_breakpoint.svg`, `assets/icons/debug_disabled_temporary_breakpoint.svg` |
| IntelliJ action ids and default shortcuts, the names of editor colour keys, and the keymap and colour scheme file formats | https://github.com/JetBrains/intellij-community (commit e9f89f829bd3) | Apache-2.0, Copyright JetBrains s.r.o. and contributors | `crates/feather_import/src/` (the import from JetBrains IDEs) |
| QuickJS-NG 0.18.0, the JavaScript engine for scripts of `.http` files (C source that the crate `rquickjs-sys` 0.15.0 compiles in) | https://github.com/quickjs-ng/quickjs, commit d06a85c11f3cb8827be25414bcfe14eca40faf4e | MIT, Copyright (c) 2017-2026 Fabrice Bellard, 2017-2024 Charlie Gordon, 2023-2026 Ben Noordhuis, 2023-2026 Saúl Ibarra Corretgé | the crate; licence: `crates/feather_http_script/vendor/quickjs/LICENSE` |
| xmldom 0.9.12, the DOM for scripts of `.http` files (unchanged `lib` folder of the npm package `@xmldom/xmldom`) | https://github.com/xmldom/xmldom, commit 0af8cf829d8a92bbac612903422c6947f5458f06 | MIT, Copyright 2019 - present Christopher J. Brody and other contributors, 2012 - 2017 @jindw and other contributors | `crates/feather_http_script/vendor/xmldom/` (licence: `LICENSE`) |
| xpath 0.1.0, XPath for scripts of `.http` files (unchanged `xpath.js` of the npm package) | https://github.com/goto100/xpath, commit d9772954a8e66ae919b758e2f995ce6cc33b803a | MIT, Copyright (c) 2018 Cameron McCormack | `crates/feather_http_script/vendor/xpath/` (licence: `LICENSE`) |
| Names and structure of the grammar that colours `.http` files (extended and mostly rewritten; the C parser is generated from it) | https://github.com/rest-nvim/tree-sitter-http, commit db8b4398de90b6d0b6c780aba96aaa2cd8e9202c | MIT, Copyright (c) 2021 NTBBloodbath | `crates/tree_sitter_http/` (licence: `LICENSE-MIT`) |

The icon theme `Material File Icons` is defined in `assets/icons/material_file_icons/material_file_icons.json`, which `script/feather/themes/generate_icons.py` writes. It has an icon for every file type of Zed's default icon theme; the chevrons are Zed's.

## Theme families

The themes come from what Material Theme UI Lite ships under MIT. A family is included when its palette also has a free licence of its own and its name is not a mark that the licence does not cover. Each family has a normal and a contrast theme; "Compact" in the plugin is the density of its user interface, which Feather has anyway.

| Family | Included | Palette source | Licence | Evidence |
|---|---|---|---|---|
| Material Oceanic, Darker, Lighter, Palenight, Deep Ocean | yes | Community Material Theme (commit 597509e9dbf0), where Oceanic is "Default" and Deep Ocean is "Ocean" | Apache-2.0 | https://github.com/myambitions/vsc-community-material-theme/blob/597509e9dbf097e4f1ca394e12cb5d224483d591/LICENSE |
| Material Forest, Sky Blue, Sandy Beach, Volcano, Space | yes | The plugin itself | MIT | https://github.com/AtomMaterialUI/material-theme-ui-lite/blob/177403842fdea09d38e0c30a9f2d4e655456ef3d/LICENSE |
| Light Owl, Night Owl | yes | Night Owl by Sarah Drasner (commit cc291eba7976) | MIT | https://github.com/sdras/night-owl-vscode-theme/blob/cc291eba7976b20d7c66bde6883c27b902196b07/LICENSE |
| Moonlight | yes | Moonlight by atomiks, the colours of its 2019 versions | MIT | https://github.com/atomiks/moonlight-vscode-theme/blob/05c2cdb1fbd65b6e58ab0e8abdea0db7619f2acf/LICENSE |
| Solarized Dark, Solarized Light | yes | Solarized by Ethan Schoonover (commit 62f656a02f93) | MIT | https://github.com/altercation/solarized/blob/62f656a02f93c5190a8753159e34b385588d5ff3/LICENSE |
| SynthWave '84 | yes | SynthWave '84 by Robb Owen (commit ecfa2fe1279f) | MIT | https://github.com/robb0wen/synthwave-vscode/blob/ecfa2fe1279f7233663fa3f98a96e6756000567b/LICENSE |
| Arc Dark | no | Interface: Arc. Editor colours: TextMate's Twilight | Arc is under version 3 of the GPL only, Feather is under version 3 or later | https://github.com/horst3180/arc-theme/blob/master/COPYING |
| Dracula | no | The interface uses Dracula's colours, the editor scheme those of Dracula PRO (#9580ff, #8aff80, #80ffea) | Dracula PRO is sold | https://draculatheme.com/pro |
| Monokai Pro | no | Monokai Pro | Commercial | https://monokai.pro |
| GitHub, GitHub Dark | no | Primer | MIT, but the name is a trademark of GitHub | https://github.com/logos |
| Atom One Dark, Atom One Light | no | atom/one-dark-syntax and one-light-syntax | MIT, but the name carries GitHub's product name; the palettes already ship as One Dark and One Light | https://github.com/atom/one-dark-syntax/blob/master/LICENSE.md |

Light Owl has no contrast theme: its contrast colour is its background colour, so the two would be the same.
