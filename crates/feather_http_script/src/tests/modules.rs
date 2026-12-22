use pretty_assertions::assert_eq;

use super::{Project, error, log};
use crate::sources::has_module_syntax;

#[tokio::test]
async fn imports_scripts_of_the_project() {
    let project = Project::new().await;
    project.write(
        "scripts/values.js",
        "export const one = 1; export let two = 2; const three = 3; export { three as drei };\n\
         export default function name() { return \"default\"; }\n\
         client.log(\"loaded\");",
    );
    project.write(
        "scripts/tests.mjs",
        "import { one } from './values';\nclient.test('imported', () => client.assert(one === 1));",
    );
    project.write("root.js", "export const place = 'root';");
    let report = project
        .before(
            r#"import name, { one, two as zwei } from "./scripts/values.js";
import * as all from "scripts/values";
import 'scripts/tests'
import { place } from "root"; client.log(name(), one, zwei, all.drei, place);
const again = await import("./scripts/../scripts/values.js");
client.log(again.one === one, again === all);"#,
        )
        .await;
    assert_eq!(log(&report), ["loaded", "default 1 2 3 root", "true true"]);
    assert_eq!(report.tests.len(), 1);
    assert_eq!(report.tests[0].failure, None);
}

#[tokio::test]
async fn common_scripts_reach_every_script() {
    let project = Project::new().await;
    project.write(
        "http/logger.js",
        "export function logMessage(text) { client.log('logged ' + text); }",
    );
    project.write("after.js", "logMessage(\"file\");\nlogMessage(missing);");
    let file = project.write(
        "http/test.http",
        format!(
            "={{%\n import {{ logMessage }} from \"logger\"\n%}}\n###\n\
             < {{% logMessage(\"before\"); %}}\nGET {}\n\n\
             > {{% logMessage(\"after\"); %}}\n> ../after.js\n",
            project.server.url("/")
        ),
    );
    let request = feather_http::RunRequest::new(file, feather_http::Selection::All, true);
    let report = project
        .session
        .run(request, &feather_http::NoInteraction)
        .await
        .unwrap();
    let scripts = &report.results[0].scripts;
    assert_eq!(
        scripts.log,
        ["logged before", "logged after", "logged file"]
    );
    assert!(
        error(scripts).starts_with("ReferenceError: missing is not defined (after.js, line 2, "),
        "{}",
        error(scripts)
    );
    assert_eq!(
        scripts.error_place.as_ref().unwrap().path,
        project.root().join("after.js")
    );
}

#[tokio::test]
async fn modules_can_import_each_other() {
    let project = Project::new().await;
    project.write(
        "a.js",
        "import { b } from './b.js'; export const a = () => 'a' + b(); export const name = 'A';",
    );
    project.write(
        "b.js",
        "import { name } from './a.js'; export const b = () => 'b' + name;",
    );
    project.write(
        "self.js",
        "import * as me from './self.js'; export const own = 5; client.log(typeof me);",
    );
    let report = project
        .before(
            "import { a } from './a.js';\nimport { own } from './self.js';\nclient.log(a(), own);",
        )
        .await;
    assert_eq!(log(&report), ["object", "abA 5"]);
}

#[tokio::test]
async fn nothing_outside_the_project_is_imported() {
    let project = Project::new().await;
    let outside = project.directory.path().join("outside.js");
    std::fs::write(&outside, "client.log('outside')").unwrap();
    project.write("inside.js", "import '../outside.js';");
    let absolute = outside.to_string_lossy().replace('\\', "/");
    for (script, expected) in [
        (
            "import '../outside.js';".to_string(),
            "lies outside the project",
        ),
        (
            "import './folder/../../outside.js';".to_string(),
            "lies outside the project",
        ),
        (
            "import './inside.js';".to_string(),
            "lies outside the project",
        ),
        (format!("import '{absolute}';"), "lies outside the project"),
        (
            "import '//server/share/a.js';".to_string(),
            "JavaScript files of the project only",
        ),
        (
            r"import '\\\\server\\share\\a.js';".to_string(),
            "JavaScript files of the project only",
        ),
        (
            "import 'https://example.org/a.js';".to_string(),
            "JavaScript files of the project only",
        ),
        (
            "import 'node:fs';".to_string(),
            "JavaScript files of the project only",
        ),
        ("import 'fs';".to_string(), "There is no file \"fs\""),
    ] {
        let report = project.before(&script).await;
        assert!(
            error(&report).contains(expected),
            "{script}: {}",
            error(&report)
        );
        assert!(report.log.is_empty(), "{script}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_out_of_the_project_is_not_followed() {
    let project = Project::new().await;
    let outside = project.directory.path().join("outside.js");
    std::fs::write(&outside, "client.log('outside')").unwrap();
    std::os::unix::fs::symlink(&outside, project.root().join("link.js")).unwrap();
    let report = project.before("import './link.js';").await;
    assert!(error(&report).contains("lies outside the project"));
}

#[tokio::test]
async fn only_javascript_is_imported() {
    let project = Project::new().await;
    project.write("typed.ts", "export const a: number = 1;");
    project.write("data.json", "{}");
    project.write("binary.js", b"\xff\xfe");
    for (name, expected) in [
        ("typed.ts", "\"typed.ts\" is TypeScript"),
        ("./typed", "\"./typed\" is TypeScript"),
        ("./data.json", "is not a JavaScript file"),
        ("./binary.js", "is not a UTF-8 text"),
    ] {
        let report = project.before(&format!("import '{name}';")).await;
        assert!(error(&report).contains(expected), "{}", error(&report));
        assert_eq!(project.marked(&report), name);
    }

    let text = format!("< typed.ts\nGET {}\n", project.server.url("/"));
    let result = project.run_one(&text).await;
    assert_eq!(
        error(&result.scripts),
        "This script is TypeScript, and Feather runs JavaScript only"
    );
    assert!(project.server.received().is_empty());
}

#[tokio::test]
async fn an_import_can_fail_without_ending_the_script() {
    let project = Project::new().await;
    let report = project
        .before(
            "try { await import('./missing.js'); } catch (error) { client.log(error.message); }",
        )
        .await;
    assert_eq!(
        log(&report),
        ["There is no file \"./missing.js\" for this import."]
    );
}

#[tokio::test]
async fn errors_in_modules_name_their_file() {
    let project = Project::new().await;
    project.write("broken.js", "export const a = 1;\nexport const b = ;\n");
    project.write("throws.js", "export function f() {\n  return missing;\n}\n");
    let report = project.before("import { a } from './broken.js';").await;
    assert!(
        error(&report).contains("(broken.js, line 2, column 18)"),
        "{}",
        error(&report)
    );
    let report = project
        .before("import { f } from './throws.js';\nf();")
        .await;
    assert!(
        error(&report).starts_with("ReferenceError: missing is not defined (throws.js, line 2,"),
        "{}",
        error(&report)
    );
    assert_eq!(project.marked(&report), "missing");
}

#[test]
fn finds_module_syntax() {
    for code in [
        "import 'a'",
        "\n  import { a } from 'a'",
        "a(); import * as b from 'b'",
        "/* c */ import d from 'd'",
        "import{a}from'a'",
        "export const a = 1",
        "export { a }",
        "export default 1",
    ] {
        assert!(has_module_syntax(code), "{code}");
    }
    for code in [
        "await import('a')",
        "import('a')",
        "important = 1",
        "x.import = 1",
        "reimport()",
        "exported()",
        "const a = 'export this'",
    ] {
        assert!(!has_module_syntax(code), "{code}");
    }
}
