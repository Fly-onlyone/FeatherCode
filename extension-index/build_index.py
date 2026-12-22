#!/usr/bin/env python3
"""Builds the extension archives and index.json from the reviewed list.

`build` fetches each pinned commit, runs the extension builder and writes the
archives and the index into the output folder. `verify` checks such a folder
against the list again, without running any code from the extensions.
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path, PurePosixPath

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent
RELEASE_TAG = "extensions-v1"
INDEX_FORMAT = 1
# The app refuses a larger archive.
MAXIMUM_ARCHIVE_SIZE = 64 * 1024 * 1024
# The newest extension API that the app's stable and preview channels load.
MAXIMUM_API_VERSION = (0, 7, 0)
ALLOWED_LICENSES = {
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "CC0-1.0",
    "GPL-3.0-or-later",
    "ISC",
    "MIT",
    "MPL-2.0",
    "Unlicense",
    "Zlib",
}
CAPABILITY_FIELDS = {
    "process:exec": {"kind", "command", "args"},
    "download_file": {"kind", "host", "path"},
    "npm:install": {"kind", "package"},
}
MIT_TEXT = """Permission is hereby granted, free of charge, to any person
obtaining a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including without
limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions: The above
copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT
WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE
FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR
THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
# Room for a title and the copyright lines, not for extra terms.
MAXIMUM_PREAMBLE = 600
# The target that the extension builder compiles for.
WASM_TARGET = "wasm32-wasip2"
CRATE_LICENSES = "licenses/crates/"
# Of a crate with a choice, one of these is taken, since there is a text for it
# when the crate ships none.
TEXT_LICENSES = ("Apache-2.0", "MIT")
LICENSE_FILE = re.compile(r"(licen[cs]e|copying|unlicense)([-._].*)?", re.IGNORECASE)
NOTICE_FILE = re.compile(r"notice([-._].*)?", re.IGNORECASE)
COMMIT = re.compile(r"[0-9a-f]{40}")
IDENTIFIER = re.compile(r"[a-z0-9][a-z0-9_-]*")
REPOSITORY = re.compile(r"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
VERSION = re.compile(r"[0-9A-Za-z][0-9A-Za-z.-]*")


class CheckError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise CheckError(message)


def normalize(text):
    return re.sub(r"[^a-z0-9]+", "", text.lower())


def apache_terms(text):
    start = normalize("TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION")
    end = normalize("END OF TERMS AND CONDITIONS")
    normalized = normalize(text)
    first = normalized.find(start)
    last = normalized.find(end)
    return normalized[first:last] if 0 <= first < last else None


def identify_license(text, apache_reference):
    """Returns the SPDX identifier of a licence text, or None when unsure.

    Only the licences that a listed extension or grammar uses are known. A new
    one needs its own exact text check here before it can be listed.
    """
    normalized = normalize(text)
    if "commonsclause" in normalized:
        return None
    terms = apache_terms(text)
    if terms is not None and terms == apache_terms(apache_reference):
        return "Apache-2.0"
    body = normalize(MIT_TEXT)
    # SPDX counts the text with these words as MIT too.
    normalized = normalized.replace(normalize("(including the next paragraph)"), "", 1)
    position = normalized.find(body)
    if 0 <= position <= MAXIMUM_PREAMBLE and position + len(body) == len(normalized):
        return "MIT"
    return None


def satisfying_licenses(expression, allowed=ALLOWED_LICENSES):
    """The licences under which a crate can be used, or None when it cannot.

    `expression` is SPDX, or the older form in which `/` means OR. An exception
    after WITH only adds permissions, so the licence before it decides.
    """
    tokens = re.findall(r"\(|\)|/|[A-Za-z0-9.+-]+|\S", expression)

    def take(*expected):
        if tokens and tokens[0] in expected:
            return tokens.pop(0)
        return None

    def atom():
        if take("("):
            choices = either()
            require(take(")"), f"bad licence expression {expression!r}")
            return choices
        require(
            tokens and re.fullmatch(r"[A-Za-z0-9.+-]+", tokens[0]),
            f"bad licence expression {expression!r}",
        )
        identifier = tokens.pop(0).removesuffix("+")
        if take("WITH"):
            require(tokens, f"bad licence expression {expression!r}")
            tokens.pop(0)
        return [{identifier}] if identifier in allowed else []

    def both():
        choices = atom()
        while take("AND"):
            others = atom()
            choices = [first | second for first in choices for second in others]
        return choices

    def either():
        choices = both()
        while take("OR", "/"):
            choices = choices + both()
        return choices

    choices = either()
    require(not tokens, f"bad licence expression {expression!r}")
    if not choices:
        return None
    best = min(
        choices,
        key=lambda choice: (len(choice - set(TEXT_LICENSES)), len(choice), sorted(choice)),
    )
    return sorted(best)


def standard_license(spdx, authors, apache_reference):
    holders = ", ".join(authors) or "the authors of the crate"
    if spdx == "MIT":
        return f"MIT License\n\nCopyright (c) {holders}\n\n{MIT_TEXT}\n"
    require(spdx == "Apache-2.0", f"there is no standard text for {spdx} yet")
    start = apache_reference.index("TERMS AND CONDITIONS FOR USE")
    end_marker = "END OF TERMS AND CONDITIONS"
    end = apache_reference.index(end_marker) + len(end_marker)
    return (
        "Apache License\nVersion 2.0, January 2004\nhttp://www.apache.org/licenses/\n\n"
        f"Authors: {holders}\n\n{apache_reference[start:end]}\n"
    )


def parse_tree(output):
    """Reads `cargo tree --prefix none --format {p}`: the root, then the rest."""
    packages = []
    for line in output.splitlines():
        fields = line.split()
        if not fields:
            continue
        require(len(fields) > 1 and fields[1].startswith("v"), f"cannot read {line!r}")
        package = (fields[0], fields[1].removeprefix("v"))
        if package not in packages:
            packages.append(package)
    require(packages, "cargo tree named no package")
    return packages[0], packages[1:]


def locked_crates(lock):
    """The crates from outside in a Cargo.lock, each with its version and checksum.

    A lock file whose own package has an old version or lacks a dependency that is
    pinned already is still a complete one. The build corrects only that part.
    """
    return {
        (package["name"], package["version"], package["source"], package.get("checksum"))
        for package in tomllib.loads(lock.decode("utf-8")).get("package", [])
        if "source" in package
    }


def capability_key(capability):
    return json.dumps(capability, sort_keys=True)


def covers(declared, granted):
    """Whether a manifest's process:exec entry allows all that a grant allows."""
    if declared["command"] not in ("*", granted["command"]):
        return False
    for index, argument in enumerate(declared["args"]):
        if argument == "**":
            return True
        if index >= len(granted["args"]) or granted["args"][index] == "**":
            return False
        if argument not in ("*", granted["args"][index]):
            return False
    return len(declared["args"]) >= len(granted["args"])


def check_list(data):
    require(data.get("format") == INDEX_FORMAT, "unknown list format")
    seen = set()
    for entry in data["extensions"]:
        identifier = entry["id"]
        require(IDENTIFIER.fullmatch(identifier), f"bad id {identifier!r}")
        require(identifier not in seen, f"{identifier}: listed twice")
        seen.add(identifier)

        source = entry["source"]
        path = PurePosixPath(source["path"])
        require(
            not path.is_absolute() and ".." not in path.parts and "\\" not in source["path"],
            f"{identifier}: the source path must stay inside the repository",
        )
        # A source without a repository is a folder of this repository.
        if "repository" in source:
            require(
                REPOSITORY.fullmatch(source["repository"]),
                f"{identifier}: the repository must be an https://github.com/ URL",
            )
            require(
                COMMIT.fullmatch(source.get("commit", "")),
                f"{identifier}: the commit must be 40 hexadecimal digits",
            )
        else:
            require(source["path"], f"{identifier}: a local source needs a path")

        licenses = entry["licenses"]
        for spdx in [licenses["extension"], *licenses["grammars"].values()]:
            require(spdx in ALLOWED_LICENSES, f"{identifier}: {spdx} is not on the allow-list")

        for program in entry["host_programs"]:
            require(
                set(program) == {"command", "args", "reason"} and program["reason"].strip(),
                f"{identifier}: a host program has a command, args and a reason",
            )
            require(
                re.fullmatch(r"[A-Za-z0-9_.-]+", program["command"]),
                f"{identifier}: name the program, without a path or a wildcard",
            )
            for argument in program["args"]:
                require(
                    isinstance(argument, str)
                    or set(argument) == {"file", "sha256"}
                    and re.fullmatch(r"[0-9a-f]{64}", argument["sha256"]),
                    f"{identifier}: bad argument {argument}",
                )

        for capability in [*entry["manifest_capabilities"], *entry["capabilities"]]:
            kind = capability.get("kind")
            require(
                set(capability) == CAPABILITY_FIELDS.get(kind),
                f"{identifier}: bad capability {capability}",
            )

        require(isinstance(entry["preinstalled"], bool), f"{identifier}: preinstalled")
        toolchain = entry["toolchain"]
        require(
            toolchain is None or set(toolchain) == {"program", "message"},
            f"{identifier}: a toolchain has a program and a message",
        )
        for language in entry["languages"]:
            require(
                set(language) == {"name", "path_suffixes", "first_line_pattern"},
                f"{identifier}: bad language {language}",
            )
    return data["extensions"]


def supported_queries(queries_source):
    """Reads the query file names that the app knows from its own source."""
    names = set(re.findall(r'serialize = "([a-z_]+\.scm)"', queries_source))
    require("highlights.scm" in names, "cannot read the list of query files")
    return names


def language_record(configuration):
    return {
        "name": configuration["name"],
        "path_suffixes": configuration.get("path_suffixes", []),
        "first_line_pattern": configuration.get("first_line_pattern"),
    }


def read_archive(data):
    files = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for member in archive:
            if member.isdir():
                continue
            path = PurePosixPath(member.name)
            require(
                member.isfile() and not path.is_absolute() and ".." not in path.parts,
                f"unexpected archive member {member.name!r}",
            )
            files[path.as_posix()] = archive.extractfile(member).read()
    return files


def pack(files):
    """Packs the files so that the same content always gives the same bytes."""
    directories = {
        parent.as_posix()
        for name in files
        for parent in PurePosixPath(name).parents
        if parent.as_posix() != "."
    }
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.GNU_FORMAT) as archive:
        for name in sorted(directories | files.keys()):
            member = tarfile.TarInfo(name)
            if name in files:
                member.size = len(files[name])
                member.mode = 0o644
                archive.addfile(member, io.BytesIO(files[name]))
            else:
                member.type = tarfile.DIRTYPE
                member.mode = 0o755
                archive.addfile(member)
    return gzip.compress(buffer.getvalue(), mtime=0)


def archive_name(identifier, version, digest):
    # The digest keeps a published archive from ever being replaced, so that an
    # older index stays valid.
    return f"{identifier}-{version}-{digest[:12]}.tar.gz"


def check_license_members(files, folder, spdx, apache_reference):
    texts = {
        name: data
        for name, data in files.items()
        if name.startswith(folder) and not NOTICE_FILE.fullmatch(PurePosixPath(name).name)
    }
    require(texts, f"no licence file for {folder}")
    for name, data in texts.items():
        found = identify_license(data.decode("utf-8-sig"), apache_reference)
        require(found == spdx, f"{name}: expected {spdx}, the text is {found or 'not recognized'}")


def text_digest(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def index_capabilities(entry, texts):
    """The entry's own capabilities, then those for what the app starts for it.

    `texts` maps a digest to the script that an argument of the list stands for.
    """
    capabilities = list(entry["capabilities"])
    for program in entry["host_programs"]:
        arguments = []
        for argument in program["args"]:
            if not isinstance(argument, str):
                require(argument["sha256"] in texts, f"{argument['file']} is not the listed one")
                argument = texts[argument["sha256"]]
            arguments.append(argument)
        capabilities.append(
            {"kind": "process:exec", "command": program["command"], "args": arguments}
        )
    return capabilities


def describe(entry, data, source, repository, apache_reference, texts):
    """Checks an archive against its list entry and returns its index record."""
    identifier = entry["id"]
    require(len(data) <= MAXIMUM_ARCHIVE_SIZE, "the archive is too large for the app")
    files = read_archive(data)
    manifest = tomllib.loads(files["extension.toml"].decode("utf-8"))
    require(manifest["id"] == identifier, f"the manifest's id is {manifest['id']!r}")
    version = manifest["version"]
    require(VERSION.fullmatch(version), f"bad version {version!r}")

    library = manifest.get("lib", {})
    api_version = library.get("version")
    if library.get("kind") == "Rust":
        require(api_version is not None, "no extension API version")
        require("extension.wasm" in files, "no extension.wasm")
        require(
            tuple(int(part) for part in api_version.split(".")) <= MAXIMUM_API_VERSION,
            f"extension API {api_version} is newer than the app accepts",
        )

    grammars = manifest.get("grammars", {})
    licenses = entry["licenses"]
    require(
        set(grammars) == set(licenses["grammars"]),
        f"the manifest's grammars are {sorted(grammars)}",
    )
    for name, grammar in grammars.items():
        revision = grammar.get("rev") or grammar.get("commit") or ""
        require(COMMIT.fullmatch(revision), f"grammar {name} is not pinned to a commit")
        require(f"grammars/{name}.wasm" in files, f"grammar {name} is missing")

    languages = []
    for path in manifest.get("languages", []):
        configuration = files[f"languages/{PurePosixPath(path).name}/config.toml"]
        languages.append(language_record(tomllib.loads(configuration.decode("utf-8"))))

    def by_name(records):
        return sorted(records, key=lambda record: record["name"])

    require(
        by_name(languages) == by_name(entry["languages"]),
        "the languages differ from the list, the manifest has: "
        + json.dumps(by_name(languages)),
    )

    declared = manifest.get("capabilities", [])
    require(
        sorted(map(capability_key, declared))
        == sorted(map(capability_key, entry["manifest_capabilities"])),
        "the capabilities differ from the list, the manifest has: " + json.dumps(declared),
    )
    for capability in entry["capabilities"]:
        if capability["kind"] == "process:exec":
            require(
                any(
                    other["kind"] == "process:exec" and covers(other, capability)
                    for other in declared
                ),
                f"the manifest does not declare {capability}",
            )

    if library.get("kind") == "Rust":
        require(
            any(name.startswith(CRATE_LICENSES) for name in files),
            "no licence texts of the crates in extension.wasm",
        )
    check_license_members(files, "licenses/extension/", licenses["extension"], apache_reference)
    for name, spdx in licenses["grammars"].items():
        check_license_members(files, f"licenses/grammars/{name}/", spdx, apache_reference)

    digest = hashlib.sha256(data).hexdigest()
    return {
        "id": identifier,
        "name": manifest["name"],
        "version": version,
        "schema_version": manifest["schema_version"],
        "wasm_api_version": api_version,
        "archive": {
            "url": f"https://github.com/{repository}/releases/download/{RELEASE_TAG}/"
            + archive_name(identifier, version, digest),
            "sha256": digest,
            "size": len(data),
        },
        "source": source,
        "licenses": licenses,
        "languages": entry["languages"],
        "capabilities": index_capabilities(entry, texts),
        "preinstalled": entry["preinstalled"],
        "toolchain": entry["toolchain"],
    }


def source_record(entry, repository, commit):
    source = entry["source"]
    return {
        "repository": source.get("repository", f"https://github.com/{repository}"),
        "commit": source.get("commit", commit),
        "path": source["path"],
    }


def git(directory, *arguments):
    return subprocess.run(
        ["git", "-C", str(directory), *arguments],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        env={**os.environ, "GIT_TERMINAL_PROMPT": "0"},
    ).stdout.strip()


def fetch(repository, commit, directory):
    directory.mkdir(parents=True)
    git(directory, "init", "--quiet")
    git(directory, "fetch", "--quiet", "--depth", "1", repository, commit)
    git(directory, "checkout", "--quiet", "--detach", "FETCH_HEAD")
    require(git(directory, "rev-parse", "HEAD") == commit, "fetched another commit")


def inside(path, root):
    require(
        path.resolve().is_relative_to(root.resolve()),
        f"{path.name} links out of its repository",
    )
    return path


def check_links(directory, root):
    # The builder follows links while it copies, so a link could put any file of
    # this computer into an archive.
    for current, directories, names in os.walk(directory):
        if ".git" in directories:
            directories.remove(".git")
        for name in [*directories, *names]:
            path = Path(current, name)
            if path.is_symlink():
                inside(path, root)


def license_files(directory, root):
    if not directory.is_dir():
        return {}
    return {
        path.name: inside(path, root).read_bytes()
        for path in sorted(directory.iterdir())
        if (LICENSE_FILE.fullmatch(path.name) or NOTICE_FILE.fullmatch(path.name))
        and path.is_file()
    }


def cargo(directory, *arguments):
    return subprocess.run(
        ["cargo", *arguments],
        cwd=directory,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    ).stdout


def crate_license_files(directory, root, apache_reference):
    """The licence texts of every crate that is compiled into extension.wasm."""
    tree = cargo(
        directory,
        "tree",
        "--locked",
        "--target",
        WASM_TARGET,
        # A procedural macro runs in the compiler and is not part of the result.
        "--edges",
        "normal,no-proc-macro",
        "--prefix",
        "none",
        "--format",
        "{p}",
    )
    metadata = json.loads(
        cargo(
            directory,
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            WASM_TARGET,
        )
    )
    packages = {(package["name"], package["version"]): package for package in metadata["packages"]}

    files = {}
    refused = []
    for name, version in parse_tree(tree)[1]:
        package = packages[(name, version)]
        expression = package.get("license")
        chosen = satisfying_licenses(expression) if expression else None
        if chosen is None:
            refused.append(f"{name} {version} ({expression or 'no SPDX expression'})")
            continue

        folder = Path(package["manifest_path"]).parent
        # A path dependency may link to a licence elsewhere in its repository.
        boundary = root if package.get("source") is None else folder
        texts = license_files(folder, boundary)
        if package.get("license_file"):
            path = inside(folder / package["license_file"], boundary)
            texts[path.name] = path.read_bytes()
        if all(NOTICE_FILE.fullmatch(file_name) for file_name in texts):
            for spdx in chosen:
                text = standard_license(spdx, package.get("authors", []), apache_reference)
                texts[f"LICENSE-{spdx}"] = text.encode("utf-8")
        for file_name, data in texts.items():
            files[f"{CRATE_LICENSES}{name}-{version}/{file_name}"] = data
    require(not refused, "crates outside the allow-list: " + ", ".join(refused))
    return files


def read_scripts(entry, directory, root):
    texts = {}
    for program in entry["host_programs"]:
        for argument in program["args"]:
            if not isinstance(argument, str):
                text = inside(directory / argument["file"], root).read_bytes().decode("utf-8")
                require(
                    text_digest(text) == argument["sha256"],
                    f"{argument['file']} changed, review it and update its sha256",
                )
                texts[argument["sha256"]] = text
    return texts


def remove_unsupported_queries(extension_directory, supported):
    # The builder rejects a query file that the app does not read. Extensions
    # made for other editor versions carry some, and the app would ignore them.
    for path in sorted(extension_directory.glob("languages/*/*.scm")):
        if path.name not in supported:
            print(f"leaving out {path.relative_to(extension_directory).as_posix()}")
            path.unlink()


def build_extension(entry, arguments, apache_reference, supported):
    identifier = entry["id"]
    work = arguments.work / identifier
    source = entry["source"]
    if "repository" in source:
        root = work / "source"
        fetch(source["repository"], source["commit"], root)
    else:
        root = REPOSITORY_ROOT
    directory = root / source["path"]
    check_links(directory, root)
    scripts = read_scripts(entry, directory, root)
    remove_unsupported_queries(directory, supported)

    lock_file = (directory if "repository" in source else root) / "Cargo.lock"
    lock = None
    if (directory / "Cargo.toml").is_file():
        require(lock_file.is_file(), "no Cargo.lock, the dependencies are not pinned")
        lock = lock_file.read_bytes()

    output = work / "output"
    output.mkdir(parents=True)
    subprocess.run(
        [
            str(arguments.cli),
            "--source-dir",
            str(directory),
            "--output-dir",
            str(output),
            "--scratch-dir",
            str(arguments.work / "scratch"),
        ],
        check=True,
    )
    require(
        lock is None or locked_crates(lock_file.read_bytes()) <= locked_crates(lock),
        "the build changed Cargo.lock, the dependencies are not pinned",
    )

    files = read_archive((output / "archive.tar.gz").read_bytes())
    require(
        not any(name.startswith("licenses/") for name in files),
        "the extension already has a licenses folder",
    )
    texts = license_files(directory, root) or license_files(root, root)
    files.update({f"licenses/extension/{name}": data for name, data in texts.items()})

    manifest = tomllib.loads(files["extension.toml"].decode("utf-8"))
    if manifest.get("lib", {}).get("kind") == "Rust":
        files.update(crate_license_files(directory, root, apache_reference))
    for name, grammar in manifest.get("grammars", {}).items():
        require(IDENTIFIER.fullmatch(name), f"bad grammar name {name!r}")
        checkout = directory / "grammars" / name
        folders = {"": checkout}
        if grammar.get("path"):
            folders[grammar["path"] + "/"] = inside(checkout / grammar["path"], checkout)
        for prefix, folder in folders.items():
            for file_name, data in license_files(folder, checkout).items():
                files[f"licenses/grammars/{name}/{prefix}{file_name}"] = data

    data = pack(files)
    record = describe(
        entry,
        data,
        source_record(entry, arguments.repository, arguments.commit),
        arguments.repository,
        apache_reference,
        scripts,
    )
    name = record["archive"]["url"].rsplit("/", 1)[1]
    (arguments.output / name).write_bytes(data)
    return record


def read_list(path):
    return check_list(json.loads(path.read_text(encoding="utf-8")))


def build(arguments, entries, apache_reference):
    queries = REPOSITORY_ROOT / "crates/language_core/src/queries.rs"
    supported = supported_queries(queries.read_text(encoding="utf-8"))
    for name in ("cli", "work", "output"):
        setattr(arguments, name, getattr(arguments, name).resolve())
    arguments.output.mkdir(parents=True, exist_ok=True)

    records = []
    failures = []
    for entry in entries:
        print(f"== {entry['id']}", flush=True)
        try:
            records.append(build_extension(entry, arguments, apache_reference, supported))
        except (
            CheckError,
            KeyError,
            OSError,
            ValueError,
            subprocess.CalledProcessError,
            tarfile.TarError,
        ) as error:
            print(f"::error::{entry['id']}: {error!r}", flush=True)
            failures.append(entry["id"])
    # An index with a missing extension would take it away from the app.
    require(not failures, f"failed: {', '.join(failures)}")

    index = {"format": INDEX_FORMAT, "source_commit": arguments.commit, "extensions": records}
    text = json.dumps(index, indent=2) + "\n"
    (arguments.output / "index.json").write_text(text, encoding="utf-8", newline="\n")


def verify(arguments, entries, apache_reference):
    index = json.loads((arguments.output / "index.json").read_text(encoding="utf-8"))
    require(set(index) == {"format", "source_commit", "extensions"}, "unexpected index fields")
    require(index["format"] == INDEX_FORMAT, "unknown index format")
    require(index["source_commit"] == arguments.commit, "the index is from another commit")
    records = index["extensions"]
    require(
        [record["id"] for record in records] == [entry["id"] for entry in entries],
        "the index and the list name different extensions",
    )
    expected_files = {"index.json"}
    for entry, record in zip(entries, records):
        name = record["archive"]["url"].rsplit("/", 1)[1]
        data = (arguments.output / name).read_bytes()
        # A listed script is known by its digest, so the index is its source here.
        scripts = {
            text_digest(argument): argument
            for capability in record["capabilities"]
            if capability["kind"] == "process:exec"
            for argument in capability["args"]
        }
        expected = describe(
            entry,
            data,
            source_record(entry, arguments.repository, arguments.commit),
            arguments.repository,
            apache_reference,
            scripts,
        )
        require(record == expected, f"{entry['id']}: the index does not match the list")
        expected_files.add(name)
    found = {path.name for path in arguments.output.iterdir()}
    require(found == expected_files, f"unexpected files: {sorted(found ^ expected_files)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("build", "verify"):
        command = commands.add_parser(name)
        command.add_argument("--list", type=Path, required=True)
        command.add_argument("--repository", required=True, help="owner/name that publishes")
        command.add_argument("--commit", required=True, help="commit of this repository")
        command.add_argument("--output", type=Path, required=True)
        if name == "build":
            command.add_argument("--cli", type=Path, required=True)
            command.add_argument("--work", type=Path, required=True)
    arguments = parser.parse_args()

    try:
        entries = read_list(arguments.list)
        apache_reference = (REPOSITORY_ROOT / "LICENSE-APACHE").read_text(encoding="utf-8")
        if arguments.command == "build":
            build(arguments, entries, apache_reference)
        else:
            verify(arguments, entries, apache_reference)
    except (CheckError, KeyError, OSError, ValueError, tarfile.TarError) as error:
        sys.exit(f"::error::{error}")


if __name__ == "__main__":
    main()
