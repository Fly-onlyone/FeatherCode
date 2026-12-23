---
description: Change the theme, accent color, fonts and how tight the interface is.
---

# Themes, fonts and density

Feather starts with the Material Oceanic Contrast theme, the Inter font for the interface, JetBrains Mono for code and Material file icons. You do not have to set up anything.

Open Settings with `Ctrl+Alt+S` to change these. Or edit your settings file.

## Theme

To pick a theme, open the menu button at the top left, then **Feather**, **Settings**, **Select Theme...**.

Included are the Material themes (Oceanic, Darker, Lighter, Palenight, Deep Ocean, Forest, Sky Blue, Sandy Beach, Volcano, Space), Night Owl, Light Owl, Moonlight, Solarized and SynthWave '84. Most have a normal and a contrast variant.

To follow the Windows light or dark mode, set the mode to `system`:

```json
{
  "theme": {
    "mode": "system",
    "light": "Material Lighter Contrast",
    "dark": "Material Oceanic Contrast"
  }
}
```

## Accent color

To change the accent of any theme, set `accent_color`:

```json
{
  "accent_color": "#ff9800"
}
```

## Fonts

| Setting | Default |
| --- | --- |
| `buffer_font_family` | `JetBrains Mono` |
| `buffer_font_size` | `12` |
| `ui_font_family` | `Inter` |
| `ui_font_size` | `16` |

To zoom the code for now, press `Ctrl+=` or `Ctrl+-`. Press `Ctrl+0` to reset.

## Density

**UI Density** in Settings sets how much space the interface takes. Choose **Default** or **Compact**. In the settings file, the key is `unstable.ui_density`.
