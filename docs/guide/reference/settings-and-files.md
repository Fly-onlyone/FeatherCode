---
description: Change settings in the dialog or the settings file, and find your files.
---

# Settings and where files are kept

## Change a setting

Press `Ctrl+Alt+S` to open Settings. Search for the setting you want.

To edit the file instead, open the menu button at the top left, then **Feather**, **Settings**, **Open Settings File**. The file holds only what you changed. **Open Default Settings** shows all keys with their defaults.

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
| Logs | `%LOCALAPPDATA%\FeatherCode\logs\FeatherCode.log` |
| Scratch files | `%LOCALAPPDATA%\FeatherCode\scratches` |
| Local History | `%LOCALAPPDATA%\FeatherCode\local_history` |
| Window layouts and recent projects | `%LOCALAPPDATA%\FeatherCode\db` |
| Language support and language servers | `%LOCALAPPDATA%\FeatherCode\extensions` and `languages` |
| The program | `%LOCALAPPDATA%\Programs\Feather` |

Database passwords are kept in Windows Credential Manager.
