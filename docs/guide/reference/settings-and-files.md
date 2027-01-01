---
description: Change settings in the dialog or the settings file, and find your files.
---

# Settings and where files are kept

## Change a setting

Press `Ctrl+Alt+S` to open Settings. Search for the setting you want. The search shows only the pages that have it, marks the matching options and dims the others. It also knows some other words for an option: `zoom`, for example, finds **Font Size** too.

Feather opens the best hit and marks it. The tree shows the number of hits. `Enter` or `F3` goes to the next one, `Shift+F3` back.

The pages are sorted as in JetBrains IDEs. The path at the top shows where you are. The arrows beside it, or `Alt+Left` and `Alt+Right`, go back and forward. A change takes effect at once. **OK** keeps it. **Cancel** gives back what was there when the dialog opened, or at the last **Apply**. This also holds for the keymap, color schemes and templates. **Reset** in the path line takes back the changes of one page.

**Editor**, **Code Style** has one page for each language: indentation, right margin, format on save and trailing spaces. A value that `.editorconfig` sets says so, and wins.

**Editor**, **Inspections** sets which problems are shown. You can switch off the reports of one language server or one source. The server keeps running.

To edit the file instead, click **Edit in settings.json** on a settings page, or open the menu button at the top left, then **File**, **Settings**, **Open Settings File**. The file holds only what you changed. **Open Default Settings** shows all keys with their defaults.

For the settings of one project, press `Ctrl+Alt+Shift+S`. Feather keeps them in `.idea/feather.xml`.

## Common settings

| Key | Default | Meaning |
| --- | --- | --- |
| `base_keymap` | `JetBrains` | The set of shortcuts. |
| `auto_update` | `true` | Check for and install updates. |
| `autosave` | `on_window_change` | When files are saved by themselves. `off` turns it off. |
| `restore_on_startup` | `last_session` | What opens when Feather starts. |
| `telemetry.diagnostics` | `false` | Send crash reports. |
| `disable_ai` | `false` | Turn off all AI features. |

## Where files are

Type a path into the address bar of File Explorer to open it.

| What | Where |
| --- | --- |
| Settings and keymap | `%APPDATA%\FeatherCode\settings.json` and `keymap.json` |
| Tasks and debug configurations | `%APPDATA%\FeatherCode\tasks.json` and `debug.json` |
| Themes, snippets, file templates | `%APPDATA%\FeatherCode\themes`, `snippets`, `fileTemplates` |
| Copies of the keymap | `%APPDATA%\FeatherCode\keymaps` (on this computer only) |
| Logs | `%LOCALAPPDATA%\FeatherCode\logs\FeatherCode.log` |
| Scratch files | `%LOCALAPPDATA%\FeatherCode\scratches` |
| Local History | `%LOCALAPPDATA%\FeatherCode\local_history` |
| Pictures from the web, for the [background image](../the-window/background-image.md) | `%LOCALAPPDATA%\FeatherCode\background_images` |
| Connection of the [code tools](../agents/code-tools.md), only while agents with tools run | `%LOCALAPPDATA%\FeatherCode\agent_tools` |
| Window layouts and recent projects | `%LOCALAPPDATA%\FeatherCode\db` |
| Language support and language servers | `%LOCALAPPDATA%\FeatherCode\extensions` and `languages` |
| The program | `%LOCALAPPDATA%\Programs\Feather` |

Database passwords are kept in Windows Credential Manager.
