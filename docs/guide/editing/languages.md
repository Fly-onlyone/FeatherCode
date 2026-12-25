---
description: How Feather gets support for a language, and what you may need to install.
---

# Languages

Feather gets completion, navigation, diagnostics and formatting from language servers. There is one Feather for all languages.

## Built in

Rust, Python, JavaScript, TypeScript, Go, C, C++, CSS, JSON, YAML, Markdown and Bash are built in.

## Added by itself

Support for twenty more languages installs itself when you open the first file of the language in a trusted project.

* **Comes with the installer:** HTML, TOML, XML, SQL, Dockerfile, Java, Kotlin, C#, PHP and Ruby.
* **Downloaded when needed:** Vue, Svelte, SCSS, Dart, Swift, Scala, Lua, Terraform, PowerShell and Protocol Buffers.

The language server itself is often downloaded on first use. You need a network connection then. If a server needs Node.js and you have no recent version, Feather downloads it.

Versions in `package.json` need the Microsoft Visual C++ Redistributable.

## What you install yourself

Some languages need their own tools for completion and navigation.

| Language | Install |
| --- | --- |
| Java | A JDK, version 25 or newer |
| Kotlin | A JDK, to read Gradle and Maven projects |
| C# | The .NET SDK, version 10 or newer |
| PHP | PHP |
| Ruby | Ruby |
| Dart | The Dart or Flutter SDK |
| Swift | A Swift toolchain |
| Scala | Metals, with `cs install metals` (needs Coursier) |
| PowerShell | PowerShell 7 (`pwsh`). Windows does not include it. |

There is no plugin system. You cannot add more languages from a marketplace.

## Format on save

Format on save is off for most languages. Some languages turn it on. It runs when you press `Ctrl+S`, not when Feather saves a file by itself. To format a file now, press `Ctrl+Alt+L`. To set it for yourself, use `format_on_save` in your settings.
