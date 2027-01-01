## Testing in a virtual machine

Unfinished builds of Feather are installed and tested only in the Hyper-V guest, never on the host. A run restores the guest's checkpoint, so the guest must be off before it starts.

```
$env:FEATHER_VM_USER = '<guest account>'   # and FEATHER_VM_PASSWORD, unless the account has none
pwsh script\feather\vm\test-feather.ps1 -Installer target\FeatherCode-x86_64.exe
pwsh script\feather\vm\test-feather.ps1 -Installer target\FeatherCode-x86_64.exe -Gpu
```

Add `-UpdateFrom <older installer>` to also check the in-app update: on a fresh checkpoint the older version is installed and updates itself to the newest GitHub release (`inconclusive` when no newer one is published).

`-Only T8,T9` runs chosen groups (`-Only T46.3` one step of a group, with its setup): the tool windows and run configurations (T8), editor colours (T5), Git (T9), agent sessions (T10), Backup and Sync with the JetBrains import (T7), databases (T11, with the host's Python), the HTTP client (T12), closing the window while agents work (T13, with the made-up agent `made-up-agent.ps1`), agents in a terminal (T14, with the made-up `made-up-claude.ps1`) and the tray program (T6, and T6.4 for its versions). The header of `test-feather.ps1` says how long each takes. The guest has no git, so the run copies in MinGit, kept in `target\vm-cache`.

`-Only T15` to `-Only T58` run one group for each package of the JetBrains behaviour (`package-groups.ps1`): saving and stopping runs, Commit, Find, merge, Run window, HTTP and terminal, database, branches, editor, settings, Project window, search, history, welcome screen, debugger and agent sessions, then the second wave: run results, table tools, terminal completion, view modes of tool windows and more Git; then the main toolbar, navigation bar and welcome screen (T36), Switcher, color schemes, abbreviations and long names (T37), bookmarks, TODO filters and popups (T38), one log of several repositories (T39) and agent sessions started outside Feather (T40, from made-up session files in the guest, never real ones, and the made-up claude), windows of their own (T41), repairs that a user notices (T42) scheduled jobs of agents (T43, with the made-up claude) projects on other computers being off (T44), real language servers and debuggers (T45), and what is new in 1.0.1: zoom, the keys of the background dialog and the file questions (T46, also with `-Screen 1920x1080`), background image (T47), other repairs (T48), the update helper with locked files (T49, with `-UpdateFrom`), what later builds add (T50) and the usage limit of an agent with what Windows lists as the reason not to sleep (T58); the code tools that Feather gives Claude Code and sessions kept after the window closes, with the made-up claude and a second Windows account (T56), and the same tools with real language servers (T57, which needs the internet as T45 does). The groups find controls by their accessible names, which the app gives only when it is started with `ZED_EXPERIMENTAL_A11Y=1`; `Start-Feather` sets it, so start the app through it and never click at a fixed place. The guest has no `cargo`, language server or debug adapter: the Run group brings a made-up `cargo`. Only T45 and T57 let Feather download servers and adapters, so they need the internet; it installs Python and rustup in the guest, each from a checked download kept in `target\vm-cache`.

`-Only T60` takes before and after pictures of ten small UI changes in the two default themes, named by their picture without the run's number: run it once with each installer, each with its own `-Report`; its steps `T60.<picture>` run alone, and only `T60.4` (the debugger, besides T45 and T57) needs the internet.

`real-claude.ps1` checks the code tools with the real Claude Code in one running guest after one sign-in by the user, in phases (`-Prepare`, `-Check`, `-Install`, `-Finish`); its header says how, and no checkpoint ever holds the sign-in.

The reports land in `target\vm-reports\<date>\` and `target\vm-reports\<date>-gpu\`, outside git; `cargo clean` deletes them. Start with `logs\results.json`, then read every picture in `screenshots\`.

`guide-pictures.ps1 -Installer <setup>` takes the pictures of the user guide from one sample project on a screen of 1440x900, into `target\vm-reports\guide\screenshots`; they are cut to the window or dialog before they go into `docs/guide`. `-Interactive` keeps the guest up and runs each script put into the report's `commands` folder, until a file `stop` is there.
