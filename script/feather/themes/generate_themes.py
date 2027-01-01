"""Writes assets/themes/material/material.json from material-theme-ui-lite.

    python -I script/feather/themes/generate_themes.py <checkout of the pinned commit>
    python -I script/feather/themes/generate_themes.py --repair <theme family>...

The second form gives the same repairs of readability (`repair`) to themes that are written by
hand. A new version of the plugin is a new PINNED_COMMIT, one run, and a look at what it changed.
Only the Python standard library is used.
"""

import colorsys
import itertools
import json
import re
import subprocess
import sys
import xml.etree.ElementTree as ElementTree
from pathlib import Path

PINNED_COMMIT = "177403842fdea09d38e0c30a9f2d4e655456ef3d"
RESOURCES = Path("src/main/resources")
OUTPUT = Path(__file__).resolve().parents[3] / "assets/themes/material/material.json"

# (theme in the plugin, editor scheme). NOTICE-FEATHER.md says where each palette comes from.
THEMES = [
    ("Material Oceanic", "Material Oceanic"),
    ("Material Darker", "Material Darker"),
    ("Material Lighter", "Material Lighter"),
    ("Material Palenight", "Material Palenight"),
    ("Material Deep Ocean", "Material Deep Ocean"),
    ("Material Forest", "Material Forest"),
    ("Material Sky Blue", "Material Sky Blue"),
    ("Material Sandy Beach", "Material Sandy Beach"),
    ("Material Volcano", "Material Volcano"),
    ("Material Space", "Material Space"),
    ("Light Owl", "Light Owl"),
    ("Night Owl", "Night Owl"),
    ("Moonlight", "Moonlight"),
    ("Solarized Dark", "Solarized Dark"),
    ("Solarized Light", "Solarized Light"),
    ("SynthWave '84", "Synthwave"),
]

# Left out on purpose. The reason is checked, not guessed: see NOTICE-FEATHER.md.
LEFT_OUT = {
    "Arc Dark": "the palette is under version 3 of the GPL only, Feather is under 3 or later",
    "Atom One Dark": "carries GitHub's product name; the palette already ships as One Dark",
    "Atom One Light": "carries GitHub's product name; the palette already ships as One Light",
    "Dracula": "the editor scheme uses the colours of Dracula PRO, which is sold",
    "GitHub": "a trademark of GitHub, which the MIT licence of the palette does not grant",
    "GitHub Dark": "a trademark of GitHub, which the MIT licence of the palette does not grant",
    "Monokai Pro": "a commercial palette",
}

# The default of `indent_guides.background_opacity`: how much of an accent the background of an
# indentation level takes. The first six accents are used, one for each level.
INDENT_OPACITY = 0.1
INDENT_LEVELS = 6

# These two were ported by hand and have been on screen since, so `make_readable` does not touch
# them. The rules of `build` give their colours; where the port chose otherwise is listed below.
HAND_PORTED = ("Material Oceanic", "Material Oceanic Contrast")

# Syntax roles for which the hand port did not take the scheme attribute the role is named after:
# role: (attribute it takes instead, reason). Every theme follows, so that they all colour alike.
KEPT_FROM_HAND_PORT = {
    "type": (
        "DEFAULT_CLASS_NAME",
        "the schemes give DEFAULT_CLASS_REFERENCE the string colour, so a type would read as one",
    ),
}


def normalize(value):
    """'#abc', 'abc', '2b36' (the scheme files drop leading zeros) or 8 digits to #rrggbbaa."""
    digits = value.strip().lstrip("#").lower()
    if len(digits) == 3 and value.startswith("#"):
        digits = "".join(2 * digit for digit in digits)
    if len(digits) < 6:
        digits = digits.zfill(6)
    if len(digits) == 6:
        digits += "ff"
    if len(digits) != 8 or any(digit not in "0123456789abcdef" for digit in digits):
        raise ValueError(f"not a colour: {value!r}")
    return "#" + digits


def channels(color):
    return [int(color[index:index + 2], 16) for index in (1, 3, 5)]


def alpha(color):
    return int(color[7:9], 16) / 255


def with_alpha(color, suffix):
    return color[:7] + suffix


def mix(base, color, amount):
    mixed = [
        int(low + (high - low) * amount + 0.5)
        for low, high in zip(channels(base), channels(color))
    ]
    return "#" + "".join(f"{channel:02x}" for channel in mixed) + "ff"


def over(top, bottom):
    return mix(bottom, top, alpha(top))


def luminance(color):
    def linear(channel):
        channel /= 255
        return channel / 12.92 if channel <= 0.04045 else ((channel + 0.055) / 1.055) ** 2.4

    red, green, blue = (linear(channel) for channel in channels(color))
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue


def contrast(first, second):
    high, low = sorted((luminance(first), luminance(second)), reverse=True)
    return (high + 0.05) / (low + 0.05)


def at_least(color, backgrounds, ratio):
    """`color`, moved toward white or black only as far as it takes to read on `backgrounds`."""
    opaque = with_alpha(color, "ff")
    if all(contrast(over(color, background), background) >= ratio for background in backgrounds):
        return color
    darkest = min(luminance(background) for background in backgrounds)
    target = "#ffffffff" if darkest < 0.18 else "#000000ff"
    for step in range(1, 51):
        candidate = mix(opaque, target, step / 50)
        if all(contrast(candidate, background) >= ratio for background in backgrounds):
            return candidate
    return target


def parse_theme_list(path):
    """The flat `key: value` entries of themes.yml; the standard library reads no YAML."""
    themes = {}
    current = None
    for line in path.read_text(encoding="utf-8").splitlines():
        if re.match(r"\s*- ", line):
            current = {}
            continue
        match = re.match(r"\s+(\w+):\s*(.*?)\s*$", line)
        if match and current is not None:
            current[match[1]] = match[2].strip("'\"")
            if match[1] == "name":
                themes[current["name"]] = current
    return themes


class Scheme:
    def __init__(self, path):
        root = ElementTree.parse(path).getroot()
        self.colors = {
            option.get("name"): option.get("value")
            for option in root.find("colors").findall("option")
        }
        self.attributes = {}
        for option in root.find("attributes").findall("option"):
            value = option.find("value")
            self.attributes[option.get("name")] = (
                {entry.get("name"): entry.get("value") for entry in value.findall("option")}
                if value is not None
                else {}
            )

    def color(self, name, fallback):
        value = self.colors.get(name)
        return normalize(value) if value else fallback

    def attribute(self, name, part, fallback):
        value = self.attributes.get(name, {}).get(part)
        return normalize(value) if value else fallback

    def style(self, name, fallback, italic=False):
        """A syntax entry. JetBrains' FONT_TYPE is a bit set: 1 bold, 2 italic."""
        entry = self.attributes.get(name, {})
        foreground = entry.get("FOREGROUND")
        if foreground:
            italic = bool(int(entry.get("FONT_TYPE", "0")) & 2)
        return highlight(normalize(foreground) if foreground else fallback, italic)


def highlight(color, italic=False, weight=None):
    return {"color": color, "font_style": "italic" if italic else None, "font_weight": weight}


def build(name, palette, metadata, scheme):
    def pick(key):
        return normalize(palette[key] if key in palette else metadata[key])

    accent = pick("accent")
    base = pick("bg")
    # The only colour in which the plugin's normal and contrast themes differ.
    surface = pick("hc")
    side = pick("cs")
    text = pick("fg")
    muted = pick("text")
    gray = pick("gray")
    disabled = pick("dis")
    excluded = pick("excl")
    button = pick("button")
    second = pick("second")
    selected = pick("hl")
    border = pick("border")
    blue = pick("blue")
    red = pick("red")
    yellow = pick("yellow")
    green = pick("green")
    purple = pick("purple")
    orange = pick("orange")
    cyan = normalize(metadata["cyan"])
    white = pick("white")
    link = normalize(metadata["links"])
    error = normalize(metadata["error"])

    foreground = scheme.attribute("TEXT", "FOREGROUND", text)
    editor = scheme.attribute("TEXT", "BACKGROUND", base)
    gutter = scheme.color("GUTTER_BACKGROUND", editor)
    added = scheme.color("ADDED_LINES_COLOR", green)
    modified = scheme.color("MODIFIED_LINES_COLOR", yellow)
    deleted = scheme.color("DELETED_LINES_COLOR", red)
    line_number = scheme.color("LINE_NUMBERS_COLOR", muted)
    active_line_number = scheme.color("LINE_NUMBER_ON_CARET_ROW_COLOR", text)
    margin = scheme.color("RIGHT_MARGIN_COLOR", border)
    caret = scheme.color("CARET_COLOR", accent)
    terminal = scheme.color("CONSOLE_BACKGROUND_KEY", editor)
    transparent = "#00000000"
    # The plugin's swatch names are slots, not hues: Solarized puts yellow in `blue`. Where the
    # hue carries meaning, the console colours of the scheme name it truthfully.
    console = {
        hue: scheme.attribute(f"CONSOLE_{hue.upper()}_OUTPUT", "FOREGROUND", fallback)
        for hue, fallback in (
            ("red", red), ("green", green), ("yellow", yellow), ("blue", blue),
            ("magenta", purple), ("cyan", cyan),
        )
    }

    style = {
        "border": border,
        "border.variant": excluded,
        "border.focused": accent,
        "border.selected": with_alpha(accent, "80"),
        "border.transparent": transparent,
        "border.disabled": excluded,
        "elevated_surface.background": second,
        "surface.background": surface,
        "background": surface,
        "element.background": button,
        "element.hover": second,
        "element.active": selected,
        "element.selected": selected,
        "element.disabled": excluded,
        "drop_target.background": with_alpha(accent, "66"),
        "ghost_element.background": transparent,
        "ghost_element.hover": second,
        "ghost_element.active": selected,
        "ghost_element.selected": selected,
        "ghost_element.disabled": excluded,
        "text": text,
        "text.muted": muted,
        "text.placeholder": gray,
        "text.disabled": disabled,
        "text.accent": link,
        "icon": text,
        "icon.muted": muted,
        "icon.disabled": disabled,
        "icon.placeholder": gray,
        "icon.accent": link,
        "status_bar.background": surface,
        "title_bar.background": surface,
        "title_bar.inactive_background": surface,
        "toolbar.background": base,
        "tab_bar.background": side,
        "tab.inactive_background": side,
        "tab.active_background": base,
        "search.match_background": with_alpha(accent, "66"),
        "search.active_match_background": with_alpha(yellow, "66"),
        "panel.background": surface,
        "panel.focused_border": None,
        "pane.focused_border": None,
        "scrollbar.thumb.background": with_alpha(accent, "80"),
        "scrollbar.thumb.hover_background": accent,
        "scrollbar.thumb.border": transparent,
        "scrollbar.track.background": transparent,
        "scrollbar.track.border": border,
        "editor.foreground": foreground,
        "editor.background": editor,
        "editor.gutter.background": gutter,
        "editor.subheader.background": button,
        "editor.active_line.background": scheme.color("CARET_ROW_COLOR", excluded),
        "editor.highlighted_line.background": excluded,
        "editor.line_number": line_number,
        "editor.active_line_number": active_line_number,
        "editor.hover_line_number": active_line_number,
        "editor.invisible": scheme.color("WHITESPACES", gray),
        "editor.wrap_guide": margin,
        "editor.active_wrap_guide": gray,
        "editor.document_highlight.read_background": with_alpha(
            scheme.attribute("DEFAULT_HIGHLIGHTED_REFERENCE", "BACKGROUND", selected), "80"),
        "editor.document_highlight.write_background": with_alpha(accent, "80"),
        "terminal.background": terminal,
        "terminal.foreground": foreground,
        "terminal.bright_foreground": white,
        "terminal.dim_foreground": gray,
    }

    ansi = [
        ("black", margin, gray),
        *((hue, color, None) for hue, color in console.items()),
        ("white", scheme.attribute("CONSOLE_WHITE_OUTPUT", "FOREGROUND", foreground),
         "#ffffffff"),
    ]
    for ansi_name, color, bright in ansi:
        style[f"terminal.ansi.{ansi_name}"] = color
        style[f"terminal.ansi.bright_{ansi_name}"] = bright or color
        style[f"terminal.ansi.dim_{ansi_name}"] = mix(terminal, color, 0.6)

    style.update({
        "link_text.hover": cyan,
        "version_control.added": added,
        "version_control.modified": modified,
        "version_control.word_added": with_alpha(added, "40"),
        "version_control.word_deleted": with_alpha(deleted, "40"),
        "version_control.deleted": deleted,
        "version_control.conflict_marker.ours": with_alpha(added, "1a"),
        "version_control.conflict_marker.theirs": with_alpha(console["blue"], "1a"),
    })

    statuses = {
        "conflict": scheme.color("FILESTATUS_IDEA_FILESTATUS_MERGED_WITH_CONFLICTS", orange),
        "created": added,
        "deleted": deleted,
        "error": error,
        "hidden": gray,
        "hint": muted,
        "ignored": scheme.color("FILESTATUS_IDEA_FILESTATUS_IGNORED", gray),
        "info": console["blue"],
        "modified": modified,
        "predictive": gray,
        "renamed": console["blue"],
        "success": console["green"],
        "unreachable": muted,
        "warning": console["yellow"],
    }
    for status, color in statuses.items():
        style[status] = color
        style[f"{status}.background"] = with_alpha(color, "1a")
        style[f"{status}.border"] = mix(base, color, 0.35)
    # The names of changed files are drawn in these colours, on every surface of a light theme.
    if luminance(editor) > 0.18:
        surfaces = [style[key] for key in (
            "background", "panel.background", "tab_bar.background", "tab.active_background",
            "element.selected")]
        for status in ("conflict", "created", "deleted", "modified"):
            style[status] = at_least(statuses[status], surfaces, 4.5)

    players = [{
        "cursor": caret,
        "background": caret,
        "selection": scheme.color("SELECTION_BACKGROUND", selected),
    }]
    for color in (blue, purple, orange, red, yellow, green, cyan):
        players.append({
            "cursor": color,
            "background": color,
            "selection": with_alpha(color, "3d"),
        })
    style["players"] = players

    comment = scheme.style("DEFAULT_LINE_COMMENT", gray, italic=True)
    class_name = scheme.style("DEFAULT_CLASS_NAME", yellow)
    keyword = scheme.style("DEFAULT_KEYWORD", purple, italic=True)
    function = scheme.style("DEFAULT_FUNCTION_DECLARATION", blue)
    string = scheme.style("DEFAULT_STRING", green)
    number = scheme.style("DEFAULT_NUMBER", orange)
    constant = scheme.style("DEFAULT_CONSTANT", orange)
    operator = scheme.style("DEFAULT_OPERATION_SIGN", cyan)
    tag = scheme.style("DEFAULT_TAG", red)

    style["syntax"] = {
        "attribute": scheme.style("DEFAULT_ATTRIBUTE", yellow, italic=True),
        "boolean": constant,
        "comment": comment,
        "comment.doc": scheme.style("DEFAULT_DOC_COMMENT", comment["color"], italic=True),
        "constant": constant,
        "constructor": class_name,
        "embedded": highlight(foreground),
        "emphasis": highlight(red, italic=True),
        "emphasis.strong": highlight(red, weight=700),
        "enum": class_name,
        "function": function,
        "hint": highlight(muted),
        "keyword": keyword,
        "label": scheme.style("DEFAULT_LABEL", foreground),
        "link_text": highlight(blue),
        "link_uri": highlight(orange),
        "namespace": highlight(foreground),
        "number": number,
        "operator": operator,
        "predictive": highlight(gray, italic=True),
        "preproc": highlight(purple),
        "primary": highlight(foreground),
        "property": scheme.style("DEFAULT_INSTANCE_FIELD", white),
        "punctuation": operator,
        "punctuation.bracket": scheme.style("DEFAULT_BRACKETS", operator["color"]),
        "punctuation.delimiter": scheme.style("DEFAULT_COMMA", operator["color"]),
        "punctuation.list_marker": highlight(red),
        "punctuation.markup": highlight(gray),
        "punctuation.special": operator,
        "selector": highlight(yellow),
        "selector.pseudo": highlight(purple),
        "string": string,
        "string.escape": scheme.style("DEFAULT_VALID_STRING_ESCAPE", cyan),
        "string.regex": string,
        "string.special": highlight(orange),
        "string.special.symbol": highlight(orange),
        "tag": tag,
        "text.literal": highlight(purple),
        "title": highlight(green, weight=700),
        "type": scheme.style(KEPT_FROM_HAND_PORT["type"][0], yellow),
        "variable": scheme.style("DEFAULT_LOCAL_VARIABLE", foreground),
        "variable.parameter": scheme.style("DEFAULT_PARAMETER", orange),
        "variable.special": scheme.style("JS.THIS_SUPER", red),
        "variant": class_name,
        "diff.plus": highlight(green),
        "diff.minus": highlight(red),
    }

    # What rainbow brackets and indent guides take their colours from.
    accents = []
    candidates = [
        class_name["color"], keyword["color"], function["color"], string["color"],
        number["color"], operator["color"], tag["color"],
    ]
    for color in candidates + [yellow, purple, blue, green, orange, cyan, red]:
        if color not in accents and contrast(color, editor) >= 1.5:
            if len(accents) < 7:
                accents.append(color)
    if len(accents) < 6:
        raise ValueError(f"{name}: only {len(accents)} accent colours can be seen")

    return {"accents": accents, **style}


def make_readable(style):
    """Some palettes put roles the IDE draws small so close to the background that they vanish."""
    editor = style["editor.background"]
    surface = style["background"]

    def raise_to(keys, backgrounds, ratio):
        for key in keys:
            style[key] = at_least(style[key], backgrounds, ratio)

    raise_to(["text", "icon"], [editor, surface], 4.5)
    raise_to(["editor.foreground"], [editor], 4.5)
    raise_to(["terminal.foreground"], [style["terminal.background"]], 4.5)
    raise_to(["text.muted", "icon.muted"], [editor, surface], 3.0)
    raise_to(["text.accent", "icon.accent"], [editor, surface], 3.0)
    raise_to(["editor.line_number"], [style["editor.gutter.background"]], 2.0)
    raise_to(["editor.active_line_number"], [style["editor.gutter.background"]], 3.0)
    style["editor.hover_line_number"] = style["editor.active_line_number"]
    for key in ("comment", "comment.doc"):
        entry = style["syntax"][key]
        style["syntax"][key] = {**entry, "color": at_least(entry["color"], [editor], 2.0)}

    # A selection has to show against the editor and leave the text on it readable.
    player = style["players"][0]
    selection = player["selection"]
    foreground = style["editor.foreground"]
    for step in range(0, 51):
        candidate = mix(over(selection, editor), foreground, step / 50)
        if contrast(candidate, editor) >= 1.2:
            break
    for step in range(0, 51):
        if contrast(foreground, candidate) >= 3.0:
            break
        candidate = mix(candidate, editor, 0.08)
    if candidate != over(selection, editor):
        player["selection"] = candidate


def lab(color):
    """CIELAB, in which the distance of two colours is close to how different they look."""
    def linear(channel):
        channel /= 255
        return channel / 12.92 if channel <= 0.04045 else ((channel + 0.055) / 1.055) ** 2.4

    def curve(value):
        return value ** (1 / 3) if value > 0.008856 else 7.787 * value + 16 / 116

    red, green, blue = (linear(channel) for channel in channels(color))
    x = curve((0.4124 * red + 0.3576 * green + 0.1805 * blue) / 0.95047)
    y = curve(0.2126 * red + 0.7152 * green + 0.0722 * blue)
    z = curve((0.0193 * red + 0.1192 * green + 0.9505 * blue) / 1.08883)
    return 116 * y - 16, 500 * (x - y), 200 * (y - z)


def spread(accents, editor):
    """The same accents in the order in which neighbouring indentation levels differ most."""
    levels = {color: lab(mix(editor, color, INDENT_OPACITY)) for color in accents}

    def least_difference(order):
        return min(
            sum((first - second) ** 2 for first, second in zip(levels[color], levels[following]))
            for color, following in zip(order, order[1:] + order[:1])
        )

    # The indentation starts again after its last level, rainbow brackets after the last accent.
    return list(max(
        itertools.permutations(accents),
        key=lambda order: (least_difference(order[:INDENT_LEVELS]), least_difference(order)),
    ))


def raise_muted(style):
    """The plugin's quiet text is too faint for whole sentences, as in the description of a dialog."""
    backgrounds = [style[key] for key in (
        "editor.background", "background", "panel.background", "elevated_surface.background")]
    style["text.muted"] = at_least(style["text.muted"], backgrounds, 4.0)
    style["icon.muted"] = at_least(style["icon.muted"], backgrounds, 3.0)


def raise_contrast(style):
    """What a contrast variant owes its name. The plugin only gives it another panel colour."""
    backgrounds = [style["editor.gutter.background"], style["editor.background"]]
    style["editor.line_number"] = at_least(style["editor.line_number"], backgrounds, 3.0)
    style["editor.active_line_number"] = at_least(
        style["editor.active_line_number"], backgrounds, 4.5)
    style["editor.hover_line_number"] = style["editor.active_line_number"]
    style["accents"] = spread(style["accents"], style["editor.background"])


# The opacity of the layer over a hovered row, as in `crates/ui/src/styles/material.rs`.
HOVER_OPACITY = 0.13
# What comments and hints reach on every line they can be on, with room for rounding.
NOTE_CONTRAST = 4.55
# How far a fill has to be from what is under it to be seen (CIELAB).
LINE_DIFFERENCE = {"dark": 10, "light": 9}
WORD_DIFFERENCE = {"dark": 6, "light": 5}
DEBUGGER_DIFFERENCE = {"dark": 18, "light": 12}
# Blue first, as in JetBrains IDEs; the others where a theme's selection is already that blue.
DEBUGGER_HUES = {
    "dark": ("#1459d9ff", "#7b2fc9ff", "#8a5a00ff"),
    "light": ("#5c9dffff", "#b97ee0ff", "#ffc233ff"),
}


def difference(first, second):
    return sum((a - b) ** 2 for a, b in zip(lab(first), lab(second))) ** 0.5


def with_opacity(color, opacity):
    return with_alpha(color, f"{int(opacity * 255 + 0.5):02x}")


def deepened(color, is_dark):
    """The hue of `color`, dark enough in a dark theme that a tint of it barely lightens a line."""
    red, green, blue = (channel / 255 for channel in channels(color))
    hue, _, _ = colorsys.rgb_to_hls(red, green, blue)
    mixed = colorsys.hls_to_rgb(hue, 0.28 if is_dark else 0.80, 0.85)
    return "#" + "".join(f"{int(channel * 255 + 0.5):02x}" for channel in mixed) + "ff"


def tint(color, under, needed):
    """`color` with the least opacity that shows on `under`."""
    for percent in range(3, 90):
        candidate = with_opacity(color, percent / 100)
        if difference(under, over(candidate, under)) >= needed:
            return candidate
    return with_opacity(color, 0.9)


def repair(style, appearance):
    """Comments and hints that can be read on every line, and rows under the pointer, selected
    rows and the line of the debugger that can be told apart."""
    is_dark = appearance == "dark"
    editor = over(style["editor.background"], "#000000ff")
    text = style["text"]
    accent = style.get("text.accent") or text

    added = deepened(
        style.get("version_control.added") or style.get("created") or "#2ea043ff", is_dark)
    deleted = deepened(
        style.get("version_control.deleted") or style.get("deleted") or "#d1242fff", is_dark)
    lines = [editor]
    for key, color in (("added", added), ("deleted", deleted)):
        fill = tint(color, editor, LINE_DIFFERENCE[appearance])
        line = over(fill, editor)
        word = tint(color, line, WORD_DIFFERENCE[appearance])
        style[f"editor.diff_hunk.{key}.background"] = fill
        style[f"version_control.word_{key}"] = word
        lines += [line, over(word, line)]
    lines.append(over(style["editor.active_line.background"], editor))

    surfaces = [
        over(style[key], editor)
        for key in ("panel.background", "editor.background", "elevated_surface.background")
    ]
    hovers = [over(with_opacity(text, HOVER_OPACITY), surface) for surface in surfaces]

    def stands_out(selected):
        return all(
            difference(surface, over(selected, surface)) >= difference(surface, hover) + 4
            and difference(hover, over(selected, surface)) >= 4
            for surface, hover in zip(surfaces, hovers)
        )

    current = over(style["ghost_element.selected"], surfaces[0])
    needed = min(4.5, contrast(over(text, current), current))
    extreme, opposite = ("#ffffffff", "#000000ff") if is_dark else ("#000000ff", "#ffffffff")
    candidates = []
    targets = (accent, mix(accent, opposite, 0.4), text, mix(accent, extreme, 0.4))
    for order, target in enumerate(targets):
        for step in range(0, 61):
            candidate = mix(current, with_alpha(target, "ff"), step / 100)
            if stands_out(candidate):
                is_unreadable = contrast(over(text, candidate), candidate) < needed - 0.3
                candidates.append((is_unreadable, step, order, candidate))
                break
    selected = min(candidates)[3] if candidates else current

    foreground = over(style.get("editor.foreground") or text, editor)
    readable = min(4.5, contrast(foreground, editor) * 0.75)

    def debugger_line():
        for hue in DEBUGGER_HUES[appearance]:
            for percent in range(12, 75):
                fill = with_opacity(hue, percent / 100)
                line = over(fill, editor)
                if (
                    difference(editor, line) >= DEBUGGER_DIFFERENCE[appearance]
                    and difference(over(selected, editor), line) >= 12
                    and difference(hovers[1], line) >= 12
                ):
                    if contrast(foreground, line) >= readable:
                        return fill
                    break
        raise ValueError("no color for the line of the debugger")

    debugger = debugger_line()
    lines.append(over(debugger, editor))

    style["editor.debugger_active_line.background"] = debugger
    for key in ("ghost_element.selected", "element.selected"):
        style[key] = selected
    # For the few lists that take the theme's color instead of the shared layer.
    for key in ("ghost_element.hover", "element.hover"):
        style[key] = hovers[0]

    target = "#ffffffff" if is_dark else "#000000ff"
    for name in ("comment", "comment.doc", "hint"):
        entry = style["syntax"][name]
        note = over(entry["color"], editor)
        for percent in range(0, 101):
            candidate = mix(note, target, percent / 100)
            if all(contrast(candidate, line) >= NOTE_CONTRAST for line in lines):
                break
        style["syntax"][name] = {**entry, "color": candidate}
    style["hint"] = style["syntax"]["hint"]["color"]


def repair_families(paths):
    for path in paths:
        family = json.loads(path.read_text(encoding="utf-8"))
        for theme in family["themes"]:
            repair(theme["style"], theme["appearance"])
        with open(path, "w", encoding="utf-8", newline="\n") as output:
            output.write(json.dumps(family, indent=2, ensure_ascii=False) + "\n")
        print(f"repaired {len(family['themes'])} themes in {path}")


def main():
    if len(sys.argv) > 2 and sys.argv[1] == "--repair":
        repair_families([Path(argument) for argument in sys.argv[2:]])
        return
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    checkout = Path(sys.argv[1])
    head = subprocess.run(
        ["git", "-C", str(checkout), "rev-parse", "HEAD"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    if head != PINNED_COMMIT:
        sys.exit(f"the checkout is at {head}, not at the pinned commit {PINNED_COMMIT}")

    resources = checkout / RESOURCES
    metadata = parse_theme_list(resources / "themes.yml")
    unknown = set(metadata) - {name for name, _scheme in THEMES} - set(LEFT_OUT)
    if unknown:
        sys.exit(f"decide about these themes before including or leaving them: {sorted(unknown)}")

    themes = []
    for name, scheme_name in THEMES:
        scheme = Scheme(resources / f"colors/{scheme_name}.xml")
        normal = None
        for folder, variant in (("regular", name), ("contrast", f"{name} Contrast")):
            path = resources / f"themes/{folder}/{variant}.theme.json"
            content = json.loads(path.read_text(encoding="utf-8"))
            style = build(variant, content["colors"], metadata[name], scheme)
            if variant not in HAND_PORTED:
                make_readable(style)
            raise_muted(style)
            # A palette whose contrast colour is its background would list one theme twice.
            if style == normal:
                print(f"skipped {variant}: it looks exactly like {name}")
                continue
            normal = style
            if folder == "contrast":
                raise_contrast(style)
            themes.append({
                "name": variant,
                "appearance": "dark" if content["dark"] else "light",
                "style": style,
            })

    # Last, so that the comparison above stays between the palettes of the plugin.
    for theme in themes:
        repair(theme["style"], theme["appearance"])

    family = {
        "$schema": "https://zed.dev/schema/themes/v0.2.0.json",
        "name": "Material",
        "author": "Elior Boukhobza (Material Theme UI Lite), ported for Feather",
        "themes": themes,
    }
    with open(OUTPUT, "w", encoding="utf-8", newline="\n") as output:
        output.write(json.dumps(family, indent=2) + "\n")
    print(f"wrote {len(themes)} themes to {OUTPUT}")


if __name__ == "__main__":
    main()
