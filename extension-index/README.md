# Extension index

`extensions.json` is the reviewed list of the language extensions that Feather
installs. The `Feather extensions` workflow builds each one from its pinned
source. A push or a pull request only builds and checks them; the archives and
`index.json` are a workflow artifact. To publish them as assets of the
`extensions-v1` release, start the workflow by hand on `feather`:

```
gh workflow run feather_extensions.yml --ref feather -f publish=true
```

That run builds again. Nothing follows an extension's upstream on its own: a
change here is the only way to change what gets installed. The installer takes
`index.json` and the `preinstalled` archives from the release.

## An entry

| Field | Meaning |
|---|---|
| `id` | The id in the extension's `extension.toml` |
| `source` | `repository`, `commit` (40 hexadecimal digits) and `path` inside it. Without `repository`, `path` is a folder of this repository |
| `licenses` | SPDX identifier of the extension and of every grammar in its manifest |
| `languages` | `name`, `path_suffixes` (suffixes and whole file names) and `first_line_pattern` of every language |
| `manifest_capabilities` | A copy of the `capabilities` in the manifest |
| `capabilities` | What the extension itself may do: run, download and install |
| `host_programs` | What Feather may start for it: `command`, `args` and `reason` |
| `preinstalled` | Whether the installer bundles it |
| `toolchain` | `program` and `message` when the user must install something, otherwise `null` |

## Two kinds of programs

A silently installed extension is confined to the `capabilities` of its index
entry. The index gets them from two fields, so that a reviewer can tell them
apart:

- `capabilities`: what the extension does itself. A `process:exec` here is a
  `process::Command` in its code, and the build fails unless the manifest
  declares it too.
- `host_programs`: what the extension only names and Feather then starts: a
  language server or debugger found with `worktree.which`, or one that it returns
  by name, such as `docker`. No manifest declares these, so each needs a `reason`
  that points at the source line. The index gets them as `process:exec`.

The `toolchain.program` needs no entry: Feather may start it with any arguments.
A program in the extension's own folder needs none either, nor does the Node.js
that Feather gives an extension with a download or npm capability.

An argument that is a whole script is written as `{"file": "...", "sha256":
"..."}`: the build puts the file's text into the index, so that the entry allows
that script and no other.

A download capability also covers what only reads: a `fetch` of an address, and a
release lookup, for which `api.github.com` with `repos`, owner, name is enough. A
confined extension can only read, and only over https. The one exception is a
server that it started itself on this computer: `"host": "localhost"`, named
exactly like that, also allows plain http and sending. It counts as no way to get
a program. List it only when the code talks to such a server, for example to
debug.

## Add or update an entry

1. Choose the commit. The one that `zed-industries/extensions` pins as its
   submodule is a good start. `zed_extension_api` in its `Cargo.toml` must not be
   newer than 0.7.0, and a Rust extension needs a `Cargo.lock`.
2. Read the licence files of the extension and of every grammar at the pinned
   commits.
3. Read the whole source that changed, not only the manifest.
4. Set `capabilities` from the code: every `download_file`, `npm_install_package`,
   `npm_package_latest_version`, `latest_github_release`,
   `github_release_by_tag_name`, `fetch` and `process::Command` call.
5. Set `host_programs` from every `which` and every command that the extension
   returns for a language server or a debugger.
6. Run the tests, then open a pull request. The workflow builds it without
   publishing and fails with the manifest's own values when `languages`,
   grammars or `manifest_capabilities` differ.

```
python -m unittest discover -s extension-index
```

## What a reviewer checks

- The repository is the one the extension's users know, and the commit is in it.
- Each licence file says what the entry says. Allowed: Apache-2.0, MIT,
  BSD-2-Clause, BSD-3-Clause, ISC, MPL-2.0, Unlicense, CC0-1.0, Zlib, 0BSD and
  GPL-3.0-or-later. A missing file means the extension is left out, whatever a
  package manifest claims.
- `build_index.py` recognizes only the exact MIT and Apache-2.0 texts. Another
  licence needs its own check there, with a test.
- Each `host_programs` entry is as narrow as the code allows. A `*` or `**`
  argument can let the extension run anything through that program (`pwsh
  -Command`, a debugger, a script runner), so its reason has to say why.
- Each capability is as narrow as the code allows: exact npm package names, a
  host with the owner and repository in the path, a command with its fixed
  arguments. No `*` host or package. A `*` command is acceptable only where the
  program is found at run time and its arguments are fixed.
- Capabilities that the code no longer needs are removed. A download address can
  change with no change to the manifest, so check the addresses at every update.
- A new download source or package publisher is one the reviewer would trust to
  run programs on a user's computer.

## What the build does beyond the list

- It leaves out query files that the app does not read, since the builder
  rejects them.
- It adds the licence texts to each archive under `licenses/`: of the extension,
  of its grammars, and of every crate compiled into `extension.wasm`. A crate
  without a licence file gets the standard text and its authors. A crate whose
  licence expression the allow-list cannot satisfy fails the build.
- It names each archive after its content, so a published archive is never
  replaced. A GitHub release holds at most 1000 assets.
