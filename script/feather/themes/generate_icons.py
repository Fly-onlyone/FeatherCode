"""Writes the `Material File Icons` icon theme and the icons Feather draws for it.

    python -I script/feather/themes/generate_icons.py <checkout of the pinned tag>

The checkout is https://github.com/material-extensions/vscode-material-icon-theme. Its SVGs are
copied byte for byte. Languages, tools and companies whose icon there is their logo get a plain
letter badge instead. Only the Python standard library is used.

Feather draws icons in one colour, from their shape and opacity alone. The set's named folders
differ from each other only by colour, and it keeps no open form of them, so those are drawn
here as well.
"""

import json
import subprocess
import sys
from pathlib import Path

PINNED_COMMIT = "fc676cab6b20f7db908c22bebc518a51349bf8e0"  # tag v5.41.0
ICONS = Path(__file__).resolve().parents[3] / "assets/icons"
FROM_SET = "icons/material_file_icons"
DRAWN = "icons/feather_file_icons"

# File name here: file name in the set.
COPIED = {
    "audio": "audio",
    "c": "c",
    "cpp": "cpp",
    "database": "database",
    "diff": "diff",
    "document": "document",
    "folder": "folder-base",
    "font": "font",
    "image": "image",
    "json": "json",
    "lock": "lock",
    "log": "log",
    "markdown": "markdown",
    "settings": "settings",
    "template": "template",
    "terminal": "console",
    "toml": "toml",
    "video": "video",
    "xml": "xml",
    "yaml": "yaml",
}

# File type of the default icon theme: copied icon.
FROM_SET_BY_TYPE = {
    "audio": "audio",
    "backup": "document",
    "c": "c",
    "code": "xml",
    "cpp": "cpp",
    "default": "document",
    "diff": "diff",
    "document": "document",
    "font": "font",
    "image": "image",
    "json": "json",
    "lock": "lock",
    "log": "log",
    "markdown": "markdown",
    "settings": "settings",
    "storage": "database",
    "template": "template",
    "terminal": "terminal",
    "toml": "toml",
    "video": "video",
    "yaml": "yaml",
}

# File type of the default icon theme: the letters on its badge.
BADGES = {
    "astro": "AS", "ballerina": "BA", "bicep": "BI", "bun": "BN", "cairo": "CA",
    "coffeescript": "CF", "crystal": "CR", "csharp": "C#", "csproj": "CP", "css": "#",
    "cue": "CU", "dart": "DA", "docker": "DK", "editorconfig": "EC", "elixir": "EX",
    "elm": "EL", "erlang": "ER", "eslint": "ES", "fsharp": "F#", "fsproj": "FP",
    "gitlab": "GL", "gleam": "GM", "go": "GO", "graphql": "GQ", "haskell": "HS", "hcl": "HC",
    "helm": "HM", "heroku": "HK", "html": "<>", "ipynb": "NB", "java": "JV",
    "javascript": "JS", "julia": "JL", "kdl": "KD", "kotlin": "KT", "lua": "LU", "luau": "LA",
    "metal": "MT", "nim": "NM", "nix": "NX", "ocaml": "ML", "odin": "OD", "phoenix": "PX",
    "php": "PH", "prettier": "PT", "prisma": "PM", "puppet": "PP", "python": "PY", "r": "R",
    "react": "RX", "roc": "RC", "ruby": "RB", "rust": "RS", "sass": "SS", "scala": "SC",
    "solidity": "SO", "stylelint": "ST", "surrealql": "SQ", "svelte": "SV", "swift": "SW",
    "tcl": "TL", "terraform": "TF", "typescript": "TS", "v": "V", "vbproj": "VP",
    "vs_sln": "SN", "vs_suo": "SU", "vue": "VU", "vyper": "VY", "wgsl": "WG", "zig": "ZG",
}

# Strokes on a 3.4 by 5.6 grid.
LETTERS = {
    "#": "M1.2 0L0.6 5.6M2.8 0L2.2 5.6M0 1.8H3.4M0 3.8H3.4",
    "<": "M3.4 0L0 2.8L3.4 5.6",
    ">": "M0 0L3.4 2.8L0 5.6",
    "A": "M0 5.6V2Q0 0 1.7 0Q3.4 0 3.4 2V5.6M0 3.4H3.4",
    "B": "M0 0V5.6H2.2Q3.4 5.6 3.4 4.2Q3.4 2.8 2.2 2.8H0M0 0H2Q3.1 0 3.1 1.4Q3.1 2.8 2 2.8",
    "C": "M3.4 1Q3 0 1.7 0Q0 0 0 2.8Q0 5.6 1.7 5.6Q3 5.6 3.4 4.6",
    "D": "M0 0V5.6H1.4Q3.4 5.6 3.4 2.8Q3.4 0 1.4 0Z",
    "E": "M3.4 0H0V5.6H3.4M0 2.8H2.6",
    "F": "M3.4 0H0V5.6M0 2.8H2.6",
    "G": "M3.4 1Q3 0 1.7 0Q0 0 0 2.8Q0 5.6 1.7 5.6Q3.4 5.6 3.4 3.2H1.9",
    "H": "M0 0V5.6M3.4 0V5.6M0 2.8H3.4",
    "I": "M0.5 0H2.9M1.7 0V5.6M0.5 5.6H2.9",
    "J": "M3.4 0V4Q3.4 5.6 1.7 5.6Q0.4 5.6 0 4.6",
    "K": "M0 0V5.6M3.4 0L0 3.4M1.2 2.3L3.4 5.6",
    "L": "M0 0V5.6H3.4",
    "M": "M0 5.6V0L1.7 2.8L3.4 0V5.6",
    "N": "M0 5.6V0L3.4 5.6V0",
    "O": "M1.7 0Q0 0 0 2.8Q0 5.6 1.7 5.6Q3.4 5.6 3.4 2.8Q3.4 0 1.7 0Z",
    "P": "M0 5.6V0H2.4Q3.4 0 3.4 1.5Q3.4 3 2.4 3H0",
    "Q": "M1.7 0Q0 0 0 2.8Q0 5.6 1.7 5.6Q3.4 5.6 3.4 2.8Q3.4 0 1.7 0ZM2.2 4L3.4 5.6",
    "R": "M0 5.6V0H2.4Q3.4 0 3.4 1.4Q3.4 2.8 2.4 2.8H0M2 2.8L3.4 5.6",
    "S": "M3.4 0.9Q3 0 1.7 0Q0 0 0 1.4Q0 2.6 1.7 2.8Q3.4 3 3.4 4.2Q3.4 5.6 1.7 5.6"
         "Q0.4 5.6 0 4.7",
    "T": "M0 0H3.4M1.7 0V5.6",
    "U": "M0 0V3.8Q0 5.6 1.7 5.6Q3.4 5.6 3.4 3.8V0",
    "V": "M0 0L1.7 5.6L3.4 0",
    "W": "M0 0L0.8 5.6L1.7 2.4L2.6 5.6L3.4 0",
    "X": "M0 0L3.4 5.6M3.4 0L0 5.6",
    "Y": "M0 0L1.7 3L3.4 0M1.7 3V5.6",
    "Z": "M0 0H3.4L0 5.6H3.4",
}

# Signs on the named folders, on a 6 by 4.8 grid.
SIGNS = {
    "assets": "M0.4 4.4L2.2 2L3.4 3.2L4.2 2.4L5.6 4.4ZM4.4 0.6V0.8",
    "build": "M3 4.6V0.6M0.8 2.6L3 0.4L5.2 2.6",
    "ci": "M1.6 0.4L5 2.4L1.6 4.4Z",
    "config": "M0.4 1.2H5.6M0.4 3.6H5.6M2 0.4V2M4 2.8V4.4",
    "docs": "M0.4 0.4H5.6M0.4 2.4H5.6M0.4 4.4H3.6",
    "git": "M1.4 0.2V4.6M4.6 0.6V1.4Q4.6 2.8 1.4 3.4",
    "ide": "M3 0.2L5.4 2.4L3 4.6L0.6 2.4Z",
    "include": "M2 0.2L1.2 4.6M4.8 0.2L4 4.6M0.6 1.6H5.8M0.2 3.2H5.4",
    "packages": "M0.6 0.6H5.4V4.4H0.6ZM0.6 1.9H5.4",
    "scripts": "M0.6 0.6L2.6 2.4L0.6 4.2M3.2 4.4H5.6",
    "source": "M1.8 0.4L0 2.4L1.8 4.4M4.2 0.4L6 2.4L4.2 4.4",
    "test": "M0.4 2.6L2.2 4.4L5.6 0.6",
}

FOLDERS = {
    "assets": ["assets", "icons", "images", "img", "media", "public", "res", "resources", "static"],
    "build": ["bin", "build", "dist", "obj", "out", "output", "target"],
    "ci": [".circleci", ".github", ".gitlab", "ci"],
    "config": [".config", "config", "configs", "settings"],
    "docs": ["doc", "docs", "documentation"],
    "git": [".git"],
    "ide": [".idea", ".vscode", ".zed"],
    "include": ["include"],
    "packages": ["lib", "libs", "node_modules", "third_party", "vendor"],
    "scripts": ["script", "scripts", "tools"],
    "source": ["source", "sources", "src"],
    "test": ["__tests__", "spec", "specs", "test", "tests"],
}


def svg(body):
    return ('<svg width="16" height="16" viewBox="0 0 16 16" fill="none" '
            f'xmlns="http://www.w3.org/2000/svg">{body}</svg>\n')


def strokes(paths):
    return ('<g stroke="#000" stroke-width="1.4" stroke-linecap="round" '
            f'stroke-linejoin="round">{paths}</g>')


def badge(letters):
    first = 6.3 if len(letters) == 1 else 3.6
    paths = "".join(
        f'<path transform="translate({first + 5.4 * index:.2f} 5.20)" d="{LETTERS[letter]}"/>'
        for index, letter in enumerate(letters)
    )
    return svg('<rect x="1" y="1" width="14" height="14" rx="3" fill="#000" fill-opacity="0.35"/>'
               + strokes(paths))


def closed_folder(sign):
    return svg(
        '<path d="M1 4Q1 3 2 3H5.8L7.4 4.5H14Q15 4.5 15 5.5V12Q15 13 14 13H2Q1 13 1 12Z" '
        'fill="#000" fill-opacity="0.35"/>'
        + strokes(f'<path transform="translate(5.00 6.35)" d="{SIGNS[sign]}"/>')
    )


def open_folder(sign):
    return svg(
        '<polygon points="1,13 1,3.5 6.2,3.5 7.7,5 13.5,5 13.5,7.5 3.5,7.5" '
        'fill="#000" fill-opacity="0.35"/>'
        '<polygon points="1.8,13.2 3.6,7.2 15,7.2 13.2,13.2" fill="#000" fill-opacity="0.35"/>'
        + strokes(f'<path transform="translate(5.20 7.80)" d="{SIGNS[sign]}"/>')
    )


def git(checkout, *arguments):
    return subprocess.run(
        ["git", "-C", str(checkout), *arguments], check=True, capture_output=True
    ).stdout


def write(path, text):
    with open(path, "w", encoding="utf-8", newline="\n") as output:
        output.write(text)


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    checkout = Path(sys.argv[1])
    head = git(checkout, "rev-parse", "HEAD").decode().strip()
    if head != PINNED_COMMIT:
        sys.exit(f"the checkout is at {head}, not at the pinned commit {PINNED_COMMIT}")

    for name, source in COPIED.items():
        content = git(checkout, "cat-file", "blob", f"HEAD:icons/{source}.svg")
        (ICONS / f"material_file_icons/{name}.svg").write_bytes(content)

    file_icons = {
        file_type: {"path": f"{FROM_SET}/{name}.svg"}
        for file_type, name in FROM_SET_BY_TYPE.items()
    }
    for file_type, letters in BADGES.items():
        write(ICONS / f"feather_file_icons/{file_type}.svg", badge(letters))
        file_icons[file_type] = {"path": f"{DRAWN}/{file_type}.svg"}
    # A branch, drawn by hand: the set's icon for it is the logo of Git.
    file_icons["vcs"] = {"path": f"{DRAWN}/vcs.svg"}

    named_folders = {}
    for sign, names in FOLDERS.items():
        write(ICONS / f"feather_file_icons/folder_{sign}.svg", closed_folder(sign))
        write(ICONS / f"feather_file_icons/folder_{sign}_open.svg", open_folder(sign))
        for name in names:
            named_folders[name] = {
                "collapsed": f"{DRAWN}/folder_{sign}.svg",
                "expanded": f"{DRAWN}/folder_{sign}_open.svg",
            }

    family = {
        "name": "Material File Icons",
        "author": "Feather",
        "themes": [{
            "name": "Material File Icons",
            "appearance": "dark",
            "directory_icons": {
                "collapsed": f"{FROM_SET}/folder.svg",
                "expanded": f"{DRAWN}/folder_open.svg",
            },
            "named_directory_icons": dict(sorted(named_folders.items())),
            "chevron_icons": {
                "collapsed": "icons/file_icons/chevron_right.svg",
                "expanded": "icons/file_icons/chevron_down.svg",
            },
            "file_icons": dict(sorted(file_icons.items())),
        }],
    }
    write(ICONS / "material_file_icons/material_file_icons.json",
          json.dumps(family, indent=2) + "\n")
    print(f"copied {len(COPIED)}, drew {len(BADGES)} badges and {2 * len(FOLDERS)} folders, "
          f"mapped {len(file_icons)} file types and {len(named_folders)} folder names")


if __name__ == "__main__":
    main()
