---
description: Change the theme, zoom, accent color, fonts and how tight the interface is.
---

# Themes, fonts and density

Feather starts with the Material Oceanic Contrast theme, the Inter font for the interface, JetBrains Mono for code and Material file icons. You do not have to set up anything.

Open Settings with `Ctrl+Alt+S` to change these. Or edit your settings file.

## Theme

To pick a theme, open the menu button at the top left, then **File**, **Settings**, **Select Theme...**.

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

![The window with the light theme Material Lighter Contrast](../.gitbook/assets/light-theme.png)

## Color schemes

A color scheme is a theme. In Settings, open **Editor**, **Color Scheme**. Choose a scheme and change the colors of the text, the language elements and version control. A preview shows them.

Your changes are kept in your settings file, under `theme_overrides`. The theme itself stays as it is. **Restore Defaults** removes your changes. **Duplicate** makes a theme file of your own, also from a theme that an extension brings. A scheme of your own has a **Name** field, which renames it, and **Delete**, which asks first.

## Quick Switch Scheme

Press ``Ctrl+` `` to change the color scheme, the light or dark mode, the keymap, the indentation or the density without opening Settings. The terminal stays on `Alt+F12`.

## Zoom

The zoom makes the whole window larger or smaller: text, icons, rows, tabs and bars. It holds for all windows and is kept after a restart. The steps are 75, 80, 90, 100, 110, 125, 150, 175 and 200 percent. A small bubble near the top of the window shows the percent, with **Reset** when it is not 100.

| Task | Shortcut | In **View**, **Appearance** |
| --- | --- | --- |
| Zoom in | `Ctrl+=` or `Alt+Shift+=` | **Zoom In** |
| Zoom out | `Ctrl+-` or `Alt+Shift+-` | **Zoom Out** |
| Back to 100 percent | `Ctrl+0` or `Alt+Shift+0` | **Reset Zoom** |

The plus and minus of the number pad work too. They no longer unfold and fold in the editor: see [Keyboard shortcuts](shortcuts.md).

An image and a database diagram have a zoom of their own on `Ctrl+=` and `Ctrl+-`. The `Alt+Shift` keys zoom the window there too.

The zoom does not change your font sizes. You can also set it in Settings, on the page **Appearance**, as **IDE Zoom**, or in the settings file as `ide_zoom`. Above 100 percent, a tool window can be drawn wider than you set it, so that its header fits. The window of the [tray application](../tray.md) keeps its size.

To change the size of the code alone, in all editors:

| Task | Shortcut | In **View**, **Appearance** |
| --- | --- | --- |
| Larger code | `Alt+Shift+.` | **Increase Code Font Size** |
| Smaller code | `Alt+Shift+,` | **Decrease Code Font Size** |

**Reset Code Font Size** in the same menu goes back to the size of your settings. It has no shortcut in the editor, as in JetBrains IDEs. A bubble shows the size. It lasts until you restart Feather. With the setting `mouse_wheel_zoom` turned on, `Ctrl` and the mouse wheel change the code size too. It is off by default, as in JetBrains IDEs.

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

Ligatures are under **Editor**, **Font** in Settings, with a preview.

![The Settings window on the page Appearance, with the theme mode and the themes](../.gitbook/assets/settings-window.png)

## Density

**UI Density** in Settings sets how much space the interface takes. Choose **Default** or **Compact**. **View**, **Appearance**, **Compact Mode** switches between the two. In the settings file, the key is `unstable.ui_density`.

To put a picture behind the code, see [Background image](background-image.md).
