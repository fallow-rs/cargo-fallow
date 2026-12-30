//! Black-box tests of a workspace proc macro that declares each file of a
//! folder. The references in these files count, and no check reports a finding
//! in them.
//!
//! The package `app` has one module file for each form of a macro call. The
//! folder of the module has a file that uses its own dependency, so a missed
//! file gives an `unused-dependency` finding.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command as Process;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// Each macro lists a folder in the module `list`. The `folder` attribute uses
/// the same function.
const MACROS: &str = "use proc_macro::TokenStream;\nmod list;\n\
    #[proc_macro]\npub fn modules(_: TokenStream) -> TokenStream { list::expand() }\n\
    #[proc_macro_attribute]\npub fn folder(_: TokenStream, _: TokenStream) -> TokenStream { list::expand() }\n";

const LIST: &str = "pub fn expand() -> TokenStream { let items = std::fs::read_dir(\"src\").unwrap().map(|name| quote! { pub mod #name; }); quote! { #(#items)* }.into() }\n";

/// This crate writes a module, but it reads no folder.
const PLAIN: &str = "#[proc_macro]\npub fn plain(input: TokenStream) -> TokenStream { let name = ident(input); quote! { mod #name; }.into() }\n";

/// This crate lists a folder, but it declares no file.
const COUNT: &str = "#[proc_macro]\npub fn count(_: TokenStream) -> TokenStream { let n = std::fs::read_dir(\"src\").unwrap().count(); quote! { mod count { const N: usize = #n; } }.into() }\n";

/// The module files of `app` whose macro call declares the files of a folder,
/// with the file in that folder.
const DECLARED: [(&str, &str, &str); 16] = [
    (
        "import",
        "use macros::modules;\nmod leaf;\nmodules! { kind: \"a\" }\n",
        "other.rs",
    ),
    ("path", "::macros::modules!();\n", "leaf.rs"),
    (
        "rename",
        "use macros::{modules as list};\nlist!();\n",
        "leaf.rs",
    ),
    ("krate", "use macros as m;\nm::modules!();\n", "leaf.rs"),
    ("glob", "use macros::*;\nmodules!();\n", "leaf.rs"),
    ("reexport", "facade::prelude::declare!();\n", "leaf.rs"),
    (
        "alias",
        "use facade::inner;\ninner::modules!();\n",
        "leaf.rs",
    ),
    ("parent", "super::shared!();\n", "leaf.rs"),
    (
        "nested",
        "mod outer { use macros::modules;\nmodules!(); }\n",
        "outer/leaf.rs",
    ),
    ("folder", "macros::modules!();\n", "deep/mod.rs"),
    ("subfolder", "macros::modules!();\n", "sub/leaf.rs"),
    (
        "attribute",
        "#[macros::folder]\nmod outer {}\n",
        "outer/leaf.rs",
    ),
    ("include", "include!(\"include/calls.in\");\n", "leaf.rs"),
    (
        "input",
        "macro_rules! ap { ($m:path, $n:ident) => { $m!($n); } }\nap!(macros::modules, rules);\n",
        "leaf.rs",
    ),
    (
        "chosen",
        "macro_rules! pick { ($c:ident) => { macros::$c!(); } }\npick!(modules);\n",
        "leaf.rs",
    ),
    (
        "wrapper",
        "macro_rules! wrap { () => { macros::modules!(); } }\nwrap!();\n",
        "leaf.rs",
    ),
];

/// The module files of `app` whose macro call declares no file.
const UNDECLARED: [(&str, &str); 3] = [
    ("plain", "plain::plain!(stale);\n"),
    ("count", "count::count!();\n"),
    ("body", "fn f() { macros::modules!(); }\n"),
];

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn package(root: &Path, folder: &str, manifest: &str, lib: &str) {
    let name = folder.rsplit('/').next().unwrap_or(folder);
    let text = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n{manifest}"
    );
    write(root, &format!("{folder}/Cargo.toml"), &text);
    write(root, &format!("{folder}/src/lib.rs"), lib);
}

/// A workspace with the package `macros` and the packages in `members`.
fn workspace(members: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let manifest = format!("[workspace]\nmembers = [\"macros\", {members}]\nresolver = \"3\"\n");
    write(dir.path(), "Cargo.toml", &manifest);
    package(dir.path(), "macros", "[lib]\nproc-macro = true\n", MACROS);
    write(dir.path(), "macros/src/list.rs", LIST);
    dir
}

/// A workspace with the package `app` that has a folder macro and `files`.
fn small(lib: &str, files: &[(&str, &str)]) -> TempDir {
    let dir = workspace("\"app\"");
    let manifest = "[dependencies]\nmacros = { path = \"../macros\" }\n";
    package(dir.path(), "app", manifest, lib);
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn run(dir: &TempDir, args: &[&str]) -> Value {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args(args)
        .args(["--offline", "--report-only", "--format", "json", "--quiet"])
        .output()
        .expect("run the binary");
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout is JSON ({err}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The rule, the path and the message of each finding.
fn findings(report: &Value) -> Vec<[String; 3]> {
    let text = |value: &Value| value.as_str().unwrap_or("?").to_owned();
    report["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .map(|finding| {
            [
                text(&finding["rule"]),
                text(&finding["location"]["path"]),
                text(&finding["message"]),
            ]
        })
        .collect()
}

#[test]
fn a_dependency_in_a_file_of_a_folder_macro_is_used() {
    let dir = workspace("\"plain\", \"count\", \"facade\", \"app\", \"deps/*\"");
    let root = dir.path();
    package(root, "plain", "[lib]\nproc-macro = true\n", PLAIN);
    package(root, "count", "[lib]\nproc-macro = true\n", COUNT);
    package(
        root,
        "facade",
        "[dependencies]\nmacros = { path = \"../macros\" }\n",
        "pub mod prelude { pub use macros::modules as declare; }\npub use macros as inner;\n",
    );
    let mut manifest = "[dependencies]\n".to_owned();
    for name in ["macros", "plain", "count", "facade"] {
        let _ = writeln!(manifest, "{name} = {{ path = \"../{name}\" }}");
    }
    let mut lib = "use macros::modules as shared;\n\
        #[path = \"../../shared/calls.rs\"]\nmod calls;\n"
        .to_owned();
    let undeclared = UNDECLARED.map(|(name, text)| (name, text, "stale.rs"));
    for (name, text, file) in DECLARED.iter().chain(&undeclared) {
        let _ = writeln!(manifest, "dep_{name} = {{ path = \"../deps/dep_{name}\" }}");
        let _ = writeln!(lib, "mod {name};");
        package(root, &format!("deps/dep_{name}"), "", "pub fn f() {}\n");
        write(root, &format!("app/src/{name}.rs"), text);
        write(
            root,
            &format!("app/src/{name}/{file}"),
            &format!("pub fn f() {{ dep_{name}::f(); }}\n"),
        );
    }
    write(root, "app/src/import/leaf.rs", "");
    write(root, "app/src/include/calls.in", "macros::modules!();\n");
    manifest.push_str("dep_calls = { path = \"../deps/dep_calls\" }\n");
    package(root, "deps/dep_calls", "", "pub fn f() {}\n");
    write(root, "shared/calls.rs", "macros::modules!();\n");
    write(root, "shared/leaf.rs", "pub fn f() { dep_calls::f(); }\n");
    package(root, "app", &manifest, &lib);

    let report = run(&dir, &["dead-code"]);
    let unused: Vec<String> = findings(&report)
        .into_iter()
        .filter(|[rule, ..]| rule.ends_with("-dependency"))
        .map(|[_, _, message]| message)
        .collect();
    assert_eq!(unused.len(), UNDECLARED.len(), "{unused:#?}");
    for (name, _) in UNDECLARED {
        let entry = format!("`dep_{name}`");
        assert!(unused.iter().any(|text| text.contains(&entry)), "{entry}");
    }
}

#[test]
fn a_file_of_a_folder_macro_uses_items_and_has_no_findings() {
    let dir = small(
        "pub mod helper;\nmod rules { macros::modules!(); }\n",
        &[
            (
                "app/src/helper.rs",
                "pub fn imported() {}\npub fn by_module() {}\npub fn by_path() {}\npub fn unused() {}\n",
            ),
            (
                "app/src/rules/leaf.rs",
                "use crate::helper::{self, imported};\n\
                 pub fn dead() { imported(); helper::by_module(); crate::helper::by_path(); }\n",
            ),
        ],
    );
    let report = run(&dir, &["dead-code"]);
    let found = findings(&report);
    assert!(
        found
            .iter()
            .all(|[_, path, _]| path != "app/src/rules/leaf.rs"),
        "{found:#?}"
    );
    let dead: Vec<&str> = found
        .iter()
        .filter(|[rule, ..]| rule == "dead-public")
        .map(|[_, _, message]| message.as_str())
        .collect();
    assert_eq!(dead.len(), 1, "{found:#?}");
    assert!(dead[0].contains("unused"), "{dead:?}");
}

#[test]
fn a_package_with_a_folder_macro_has_no_unused_file_findings() {
    let two_quotes = "pub fn expand() -> TokenStream { let m = name(); let items = std::fs::read_dir(\"src\").unwrap().map(|name| quote! { pub mod #name; }); quote! { pub mod #m { #(#items)* } }.into() }\n";
    let subfolders = "pub fn expand() -> TokenStream { let items = std::fs::read_dir(\"src\").unwrap().map(|name| { let inner = expand(); quote! { pub mod #name { #inner } pub mod #name; } }); quote! { #(#items)* }.into() }\n";
    for (list, call) in [
        (LIST, "macros::modules!();\n"),
        (LIST, "#[macros::folder]\nmod files {}\n"),
        (two_quotes, "macros::modules!();\n"),
        (subfolders, "macros::modules!();\n"),
    ] {
        let dir = small(
            call,
            &[
                ("macros/src/list.rs", list),
                ("app/src/files/leaf.rs", "pub fn f() {}\n"),
                ("app/src/files/sub/leaf.rs", "pub fn f() {}\n"),
            ],
        );
        let report = run(&dir, &["dead-code"]);
        let found = findings(&report);
        assert!(
            found.iter().all(|[rule, ..]| rule != "unused-file"),
            "{call}: {found:#?}"
        );
        let skipped = &report["sections"]["files"]["summary"]["skipped_packages"];
        assert!(
            skipped.as_array().is_some_and(|list| !list.is_empty()),
            "{call}: {skipped}"
        );
    }
}

#[test]
fn a_folder_macro_does_not_declare_the_root_of_a_target() {
    let dir = small("", &[("app/src/tool.rs", "fn main() { dep::f(); }\n")]);
    package(dir.path(), "dep", "", "pub fn f() {}\n");
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    write(
        dir.path(),
        "Cargo.toml",
        &manifest.replace("\"app\"", "\"app\", \"dep\""),
    );
    package(
        dir.path(),
        "app",
        "[[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\n\
         [dependencies]\nmacros = { path = \"../macros\" }\ndep = { path = \"../dep\" }\n",
        "macros::modules!();\n",
    );
    let used = run(&dir, &["trace", "dep::f"]);
    let text = used.to_string();
    assert!(text.contains("app/src/tool.rs"), "{text}");
    assert!(!text.contains("app/src/lib.rs"), "{text}");
}

#[test]
fn the_api_check_does_not_read_the_files_of_a_folder_macro() {
    let dir = small(
        "macros::modules!();\npub fn stays() {}\n",
        &[("app/src/leaf.rs", "pub fn removed() {}\n")],
    );
    let manifest = fs::read_to_string(dir.path().join("app/Cargo.toml")).expect("read a manifest");
    let published = manifest.replace("publish = false\n", "");
    write(dir.path(), "app/Cargo.toml", &published);
    let git = |args: &[&str]| {
        let status = Process::new("git")
            .current_dir(dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "--message", "base"]);
    write(dir.path(), "app/src/leaf.rs", "");
    let report = run(&dir, &["api", "--base", "main"]);
    assert_eq!(report["summary"]["crates"], 1, "{report:#}");
    assert_eq!(findings(&report), Vec::<[String; 3]>::new());
}
