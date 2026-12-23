---
description: The shortcuts of the default JetBrains keymap, grouped by task.
---

# Keyboard shortcuts

These shortcuts work with the default base keymap, **JetBrains**. To change the base keymap or a single shortcut, press `Ctrl+Alt+S` and open **Keymap**.

Some shortcuts mean something else inside a tool window, such as the Commit window or a database console.

## Navigate

| Task | Shortcut |
| --- | --- |
| Search Everywhere | `Shift` `Shift` |
| Run an action | `Ctrl+Shift+A` |
| Open a file | `Ctrl+Shift+N` |
| Go to a class or symbol | `Ctrl+N` |
| File structure | `Ctrl+F12` |
| Go to line | `Ctrl+G` |
| Recent files | `Ctrl+E` |
| Recent locations | `Ctrl+Shift+E` |
| Switch tabs | `Ctrl+Tab` |
| Previous or next tab | `Alt+Left`, `Alt+Right` |
| Back or forward | `Ctrl+Alt+Left`, `Ctrl+Alt+Right` |
| Go to definition | `Ctrl+B` |
| Go to implementation | `Ctrl+Alt+B` |
| Go to type definition | `Ctrl+Shift+B` |
| Go to super method | `Ctrl+U` |
| Find usages | `Alt+F7` |
| Call hierarchy | `Ctrl+Alt+H` |
| Next or previous problem | `F2`, `Shift+F2` |
| Set or remove a bookmark | `F11` |
| Bookmark with a description | `Ctrl+F11` |
| Show bookmarks | `Shift+F11` |

## Search

| Task | Shortcut |
| --- | --- |
| Find in this file | `Ctrl+F` |
| Replace in this file | `Ctrl+R` |
| Find in files | `Ctrl+Shift+F` |
| Replace in files | `Ctrl+Shift+R` |

## Edit

| Task | Shortcut |
| --- | --- |
| Complete code | `Ctrl+Space` |
| Show parameters | `Ctrl+P` |
| Show documentation | `Ctrl+Q` |
| Quick fixes and actions | `Alt+Enter` |
| Complete the statement | `Ctrl+Shift+Enter` |
| Split the line | `Ctrl+Enter` |
| New line below or above | `Shift+Enter`, `Ctrl+Alt+Enter` |
| Duplicate | `Ctrl+D` |
| Delete line | `Ctrl+Y` |
| Join lines | `Ctrl+Shift+J` |
| Move line up or down | `Ctrl+Shift+Up`, `Ctrl+Shift+Down` |
| Extend or shrink the selection | `Ctrl+W`, `Ctrl+Shift+W` |
| Add the next match to the selection | `Alt+J` |
| Line comment | `Ctrl+/` |
| Block comment | `Ctrl+Shift+/` |
| Change case | `Ctrl+Shift+U` |
| Paste from history | `Ctrl+Shift+V` |
| Surround with | `Ctrl+Alt+T` |
| Insert a live template | `Ctrl+J` |
| Undo or redo | `Ctrl+Z`, `Ctrl+Shift+Z` |
| Save | `Ctrl+S` |

## Refactor

| Task | Shortcut |
| --- | --- |
| Rename | `Shift+F6` |
| Reformat code | `Ctrl+Alt+L` |
| Organize imports | `Ctrl+Alt+O` |

Other refactorings come from the language server. Press `Alt+Enter` to see what it offers.

## Run

| Task | Shortcut |
| --- | --- |
| Run the selected configuration | `Shift+F10` |
| Choose a configuration | `Alt+Shift+F10` |
| Run the last task again | `Ctrl+F5` |

## Debug

| Task | Shortcut |
| --- | --- |
| Debug the selected configuration | `Shift+F9` |
| Set or remove a breakpoint | `Ctrl+F8` |
| Edit a log breakpoint | `Ctrl+Shift+F8` |
| Step over | `F8` |
| Step into | `F7` |
| Step out | `Shift+F8` |
| Resume | `F9` |
| Pause | `F6` |
| Stop | `Ctrl+F2` |

## Git

| Task | Shortcut |
| --- | --- |
| Commit | `Ctrl+K` |
| Push | `Ctrl+Shift+K` |
| Pull | `Ctrl+T` |
| Branches | ``Alt+` `` |
| Git log | `Alt+9` |
| Roll back a change | `Ctrl+Alt+Z` |

## Tool windows and files

| Task | Shortcut |
| --- | --- |
| Main menu | `F10` |
| Project | `Alt+1` |
| Bookmarks | `Alt+2` |
| Search in project | `Alt+3` |
| Debugger | `Alt+5` |
| Problems | `Alt+6` |
| Structure | `Alt+7` |
| Commit | `Alt+0` |
| Terminal | `Alt+F12` |
| Hide the current tool window | `Shift+Escape` |
| Hide all tool windows | `Ctrl+Shift+F12` |
| New file or folder (in the project tree) | `Alt+Insert` |
| New scratch file | `Ctrl+Alt+Shift+Insert` |
| Close the tab | `Ctrl+F4` |
| Reopen a closed tab | `Ctrl+Shift+T` |
| Settings | `Ctrl+Alt+S` |
| Quick Switch Scheme | ``Ctrl+` `` |
| Project settings | `Ctrl+Alt+Shift+S` |

## Change the shortcuts

The **Keymap** page shows all actions in a tree by category. Search by name, or select the keyboard icon and press a shortcut.

Select an action, then **Add Keyboard Shortcut**, or right-click it. When other actions have the shortcut already, Feather names them and asks: **Remove** takes it from them, **Keep** leaves them. **Reset Shortcuts** gives an action its shortcuts of the keymap back. Only your changes are written to `keymap.json`, and your comments stay.

The list at the top chooses the keymap. **Duplicate** makes a copy of your own, which you can rename or delete. **Restore Defaults** removes your changes. Mouse shortcuts cannot be set.
