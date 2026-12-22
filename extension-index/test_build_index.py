import copy
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import build_index
from build_index import CheckError

APACHE = (build_index.REPOSITORY_ROOT / "LICENSE-APACHE").read_text(encoding="utf-8")
MIT = "The MIT License (MIT)\n\nCopyright (c) 2020 Someone\n\n" + build_index.MIT_TEXT
COMMIT = "a" * 40

MANIFEST = f"""
id = "example"
name = "Example"
version = "1.2.3"
schema_version = 1
languages = ["languages/example"]

[lib]
kind = "Rust"
version = "0.7.0"

[grammars.example]
repository = "https://github.com/owner/tree-sitter-example"
rev = "{COMMIT}"

[[capabilities]]
kind = "process:exec"
command = "gem"
args = ["list", "*"]
"""


def example_entry():
    return {
        "id": "example",
        "source": {"repository": "https://github.com/owner/example", "commit": COMMIT, "path": ""},
        "licenses": {"extension": "Apache-2.0", "grammars": {"example": "MIT"}},
        "languages": [
            {"name": "Example", "path_suffixes": ["ex"], "first_line_pattern": None}
        ],
        "manifest_capabilities": [
            {"kind": "process:exec", "command": "gem", "args": ["list", "*"]}
        ],
        "capabilities": [{"kind": "process:exec", "command": "gem", "args": ["list", "*"]}],
        "host_programs": [],
        "preinstalled": False,
        "toolchain": None,
    }


def example_files(manifest=MANIFEST):
    return {
        "extension.toml": manifest.encode(),
        "extension.wasm": b"wasm",
        "grammars/example.wasm": b"grammar",
        "languages/example/config.toml": b'name = "Example"\npath_suffixes = ["ex"]\n',
        "licenses/extension/LICENSE": APACHE.encode(),
        "licenses/grammars/example/LICENSE": MIT.encode(),
        "licenses/crates/serde-1.0.0/LICENSE-MIT": MIT.encode(),
    }


def describe(entry, files, texts=None):
    return build_index.describe(
        entry, build_index.pack(files), entry["source"], "owner/index", APACHE, texts or {}
    )


class LicenseTest(unittest.TestCase):
    def test_known_texts(self):
        self.assertEqual(build_index.identify_license(APACHE, APACHE), "Apache-2.0")
        self.assertEqual(build_index.identify_license(MIT, APACHE), "MIT")
        longer = MIT.replace(
            "this permission notice shall", "this permission notice (including the next\nparagraph) shall"
        )
        self.assertNotEqual(longer, MIT)
        self.assertEqual(build_index.identify_license(longer, APACHE), "MIT")

    def test_changed_texts_are_not_recognized(self):
        for text in [
            MIT + "\nThe Software shall be used for good, not evil.",
            "Commons Clause\n" + MIT,
            MIT.replace("sublicense, and/or sell", "but not sell"),
            APACHE.replace("perpetual", "temporary"),
            "Licensed under the Apache License, Version 2.0.",
            "",
        ]:
            self.assertIsNone(build_index.identify_license(text, APACHE), text[:60])


class CapabilityTest(unittest.TestCase):
    def test_covers(self):
        def capability(command, *arguments):
            return {"command": command, "args": list(arguments)}

        self.assertTrue(
            build_index.covers(capability("dotnet", "**"), capability("dotnet", "build", "**"))
        )
        self.assertTrue(build_index.covers(capability("*", "-version"), capability("*", "-version")))
        self.assertTrue(build_index.covers(capability("gem", "*"), capability("gem", "list")))
        self.assertFalse(build_index.covers(capability("gem", "*"), capability("ruby", "list")))
        self.assertFalse(build_index.covers(capability("gem", "*"), capability("gem", "**")))
        self.assertFalse(build_index.covers(capability("gem", "list"), capability("*", "list")))
        self.assertFalse(
            build_index.covers(capability("gem", "list"), capability("gem", "list", "x"))
        )


class ArchiveTest(unittest.TestCase):
    def test_packing_is_stable_and_complete(self):
        files = example_files()
        data = build_index.pack(files)
        self.assertEqual(data, build_index.pack(dict(reversed(list(files.items())))))
        self.assertEqual(build_index.read_archive(data), files)

    def test_archive_name_follows_the_content(self):
        self.assertEqual(
            build_index.archive_name("java", "6.8.30", "0123456789abcdef"),
            "java-6.8.30-0123456789ab.tar.gz",
        )


class DescribeTest(unittest.TestCase):
    def test_record(self):
        record = describe(example_entry(), example_files())
        self.assertEqual(record["version"], "1.2.3")
        self.assertEqual(record["wasm_api_version"], "0.7.0")
        self.assertEqual(record["archive"]["size"], len(build_index.pack(example_files())))
        self.assertTrue(
            record["archive"]["url"].startswith(
                "https://github.com/owner/index/releases/download/extensions-v1/example-1.2.3-"
            )
        )
        self.assertNotIn("manifest_capabilities", record)

    def test_differences_fail(self):
        changes = {
            "language": lambda entry: entry["languages"][0]["path_suffixes"].append("other"),
            "capability": lambda entry: entry["manifest_capabilities"].clear(),
            "undeclared grant": lambda entry: entry["capabilities"][0].update(command="ruby"),
            "grammar": lambda entry: entry["licenses"]["grammars"].update(other="MIT"),
            "licence": lambda entry: entry["licenses"].update(extension="MIT"),
        }
        for name, change in changes.items():
            with self.subTest(name):
                entry = copy.deepcopy(example_entry())
                change(entry)
                with self.assertRaises(CheckError):
                    describe(entry, example_files())

    def test_newer_api_fails(self):
        manifest = MANIFEST.replace('version = "0.7.0"', 'version = "0.8.0"')
        with self.assertRaises(CheckError):
            describe(example_entry(), example_files(manifest))

    def test_unpinned_grammar_fails(self):
        manifest = MANIFEST.replace(f'rev = "{COMMIT}"', 'rev = "main"')
        with self.assertRaises(CheckError):
            describe(example_entry(), example_files(manifest))

    def test_missing_licence_fails(self):
        for name in [
            "licenses/grammars/example/LICENSE",
            "licenses/crates/serde-1.0.0/LICENSE-MIT",
        ]:
            files = example_files()
            del files[name]
            with self.subTest(name), self.assertRaises(CheckError):
                describe(example_entry(), files)

    def test_host_programs_need_no_declaration_in_the_manifest(self):
        script = "console.log('proxy')"
        digest = build_index.text_digest(script)
        entry = example_entry()
        entry["host_programs"] = [
            {
                "command": "node",
                "args": ["-e", {"file": "src/proxy.mjs", "sha256": digest}, "*"],
                "reason": "the host starts it",
            }
        ]
        record = describe(entry, example_files(), {digest: script})
        self.assertEqual(
            record["capabilities"],
            entry["capabilities"]
            + [{"kind": "process:exec", "command": "node", "args": ["-e", script, "*"]}],
        )
        self.assertNotIn("host_programs", record)
        with self.assertRaises(CheckError):
            describe(entry, example_files(), {build_index.text_digest("other"): "other"})


class CrateTest(unittest.TestCase):
    def test_licence_expressions(self):
        satisfying = build_index.satisfying_licenses
        self.assertEqual(satisfying("MIT OR Apache-2.0"), ["Apache-2.0"])
        self.assertEqual(satisfying("MIT/Apache-2.0"), ["Apache-2.0"])
        self.assertEqual(
            satisfying("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"), ["Apache-2.0"]
        )
        self.assertEqual(satisfying("Unlicense OR MIT"), ["MIT"])
        self.assertEqual(satisfying("Zlib"), ["Zlib"])
        self.assertEqual(satisfying("(MIT OR Apache-2.0) AND ISC"), ["Apache-2.0", "ISC"])
        self.assertIsNone(satisfying("(MIT OR Apache-2.0) AND Unicode-3.0"))
        self.assertIsNone(satisfying("BUSL-1.1"))
        for broken in ["", "MIT OR", "(MIT", "MIT Apache-2.0", "MIT; Apache-2.0"]:
            with self.subTest(broken), self.assertRaises(CheckError):
                satisfying(broken)

    def test_standard_texts_are_recognized(self):
        for spdx in build_index.TEXT_LICENSES:
            text = build_index.standard_license(spdx, ["Someone"], APACHE)
            self.assertIn("Someone", text)
            self.assertEqual(build_index.identify_license(text, APACHE), spdx)
        with self.assertRaises(CheckError):
            build_index.standard_license("ISC", [], APACHE)

    def test_tree(self):
        output = "example v1.0.0 (/work)\nserde v1.0.1\nlocal v0.1.0 (/work/local)\nserde v1.0.1 (*)\n"
        self.assertEqual(
            build_index.parse_tree(output),
            (("example", "1.0.0"), [("serde", "1.0.1"), ("local", "0.1.0")]),
        )

    def test_crate_files(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)

            def package(name, expression, licence_text):
                (root / name).mkdir()
                if licence_text:
                    (root / name / "LICENSE").write_text(licence_text, encoding="utf-8")
                return {
                    "name": name,
                    "version": "1.0.0",
                    "license": expression,
                    "authors": ["Author"],
                    "manifest_path": str(root / name / "Cargo.toml"),
                    "source": "registry",
                }

            packages = [
                package("shipped", "MIT", MIT),
                package("bare", "MIT OR Apache-2.0", None),
                package("unicode", "Unicode-3.0", "text"),
            ]

            def run(names):
                tree = "".join(f"{name} v1.0.0\n" for name in ["example", *names])
                output = {"tree": tree, "metadata": json.dumps({"packages": packages})}
                with mock.patch.object(
                    build_index, "cargo", lambda directory, command, *rest: output[command]
                ):
                    return build_index.crate_license_files(root, root, APACHE)

            self.assertEqual(
                sorted(run(["shipped", "bare"])),
                [
                    "licenses/crates/bare-1.0.0/LICENSE-Apache-2.0",
                    "licenses/crates/shipped-1.0.0/LICENSE",
                ],
            )
            with self.assertRaises(CheckError):
                run(["shipped", "unicode"])


class ListTest(unittest.TestCase):
    def test_the_committed_list_is_valid(self):
        entries = build_index.read_list(
            build_index.REPOSITORY_ROOT / "extension-index/extensions.json"
        )
        self.assertTrue(entries)

    def test_unpinned_or_foreign_entries_fail(self):
        for change in [
            {"id": "../example"},
            {"source": {"repository": "git@github.com:a/b", "commit": COMMIT, "path": ""}},
            {"source": {"repository": "https://github.com/a/b", "commit": "main", "path": ""}},
            {"source": {"path": "../outside"}},
            {"licenses": {"extension": "BUSL-1.1", "grammars": {}}},
            {"host_programs": [{"command": "gem", "args": [], "reason": " "}]},
            {"host_programs": [{"command": "*", "args": [], "reason": "any"}]},
            {"host_programs": [{"command": "gem", "args": [{"file": "a"}], "reason": "any"}]},
        ]:
            with self.subTest(change=change):
                data = {"format": 1, "extensions": [{**example_entry(), **change}]}
                with self.assertRaises(CheckError):
                    build_index.check_list(data)

    def test_supported_queries(self):
        source = '#[strum(serialize = "highlights.scm")]\n#[strum(serialize = "outline.scm")]'
        self.assertEqual(
            build_index.supported_queries(source), {"highlights.scm", "outline.scm"}
        )


class LockedCratesTest(unittest.TestCase):
    OWN = '[[package]]\nname = "extension"\nversion = "{}"\n'
    CRATE = (
        '[[package]]\nname = "{}"\nversion = "{}"\n'
        'source = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "{}"\n'
    )

    def crates(self, *packages):
        return build_index.locked_crates("\n".join(packages).encode())

    def test_only_crates_from_outside_have_to_stay(self):
        crate = self.CRATE.format("semver", "1.0.0", "aa")
        locked = self.crates(self.OWN.format("0.1.7"), crate)
        self.assertLessEqual(self.crates(self.OWN.format("0.2.1"), crate), locked)
        self.assertLessEqual(self.crates(self.OWN.format("0.2.1")), locked)
        for changed in [
            self.CRATE.format("semver", "1.0.1", "aa"),
            self.CRATE.format("semver", "1.0.0", "bb"),
            self.CRATE.format("other", "1.0.0", "aa"),
        ]:
            self.assertFalse(self.crates(crate, changed) <= locked, changed)


if __name__ == "__main__":
    unittest.main()
