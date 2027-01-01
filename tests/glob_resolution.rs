//! Black-box tests of the name resolution through many glob imports.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;

/// The modules of the generated `features` module.
const MODULES: usize = 200;

/// The modules that import each other. Ten were enough to exceed the time limit.
const FACADE_MODULES: usize = 30;

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create a folder");
    }
    fs::write(path, text).expect("write a file");
}

/// A workspace with the library `base` and the program `app`. The program
/// calls `T0::go` of its module `features`.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"base\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "base/Cargo.toml",
        "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(
        root,
        "base/src/lib.rs",
        "pub mod prelude {\n    pub struct Marker;\n    impl Marker {\n        pub fn touch() {}\n    }\n    pub fn unused() {}\n}\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nbase = { path = \"../base\" }\n",
    );
    write(
        root,
        "app/src/main.rs",
        "mod features;\nfn main() {\n    features::T0::go();\n}\n",
    );
    dir
}

/// The findings of the visibility rules, as JSON text. The run must end in time.
fn visibility_findings(root: &Path) -> String {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .timeout(Duration::from_secs(20))
        .output()
        .expect("run the binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "the run did not finish in time: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    report["sections"]["visibility"]["findings"].to_string()
}

/// A module declares many child modules and glob-imports each of them. Each
/// child glob-imports its parent and the prelude of a library crate, as the
/// generated bindings of `web-sys` do. The glob imports form a cycle through
/// each child. A lookup must not resolve the path of a glob import inside
/// the walk of another glob import, so the run ends quickly. A name from the
/// prelude must still give credit.
#[test]
fn many_glob_imports_through_a_cycle_resolve_quickly() {
    let dir = workspace();
    let root = dir.path();
    let mut features = String::new();
    for index in 0..MODULES {
        writeln!(features, "mod m{index};\npub use m{index}::*;").expect("write to a string");
        write(
            root,
            &format!("app/src/features/m{index}.rs"),
            &format!(
                "use super::*;\nuse base::prelude::*;\npub struct T{index};\n\
                 impl T{index} {{\n    pub fn go() {{\n        Marker::touch();\n    }}\n}}\n"
            ),
        );
    }
    write(root, "app/src/features/mod.rs", &features);

    let text = visibility_findings(root);
    assert!(!text.contains("Marker"), "{text}");
    assert!(text.contains("\"item\":\"prelude::unused\""), "{text}");
}

/// A module re-exports the names of its child modules with globs, and each
/// child imports the names of the other children from the module. The lookup of
/// a name goes through each child, and there through an import of the same name.
/// Without one result for each import of the cycle, the time grows with the
/// factorial of the number of modules. A name that goes through the cycle must
/// still give credit.
#[test]
fn modules_that_import_each_other_through_a_glob_reexport_resolve_quickly() {
    let dir = workspace();
    let root = dir.path();
    let mut features = String::from("pub use base::prelude::Marker;\n");
    for index in 0..FACADE_MODULES {
        writeln!(features, "mod m{index};\npub use m{index}::*;").expect("write to a string");
        let mut imports = String::from("use super::Marker;\n");
        for other in (0..FACADE_MODULES).filter(|&other| other != index) {
            writeln!(imports, "use super::T{other};").expect("write to a string");
        }
        write(
            root,
            &format!("app/src/features/m{index}.rs"),
            &format!(
                "{imports}pub struct T{index};\n\
                 impl T{index} {{\n    pub fn go() {{\n        Marker::touch();\n    }}\n}}\n"
            ),
        );
    }
    write(root, "app/src/features/mod.rs", &features);

    let text = visibility_findings(root);
    assert!(!text.contains("Marker"), "{text}");
    assert!(text.contains("\"item\":\"prelude::unused\""), "{text}");
}

/// Import cycles in which `helper::go` is the function of a module and not the
/// one of the crate with the same name. Each `run` calls that function, so it is
/// not dead. Only its own crate uses it, so a finding proves that the run judged it.
#[test]
fn a_function_that_an_import_cycle_leads_to_is_not_dead() {
    let cases = [
        (
            "a cycle ends before the sources of the globs are known",
            "pub mod a {
    pub mod child {
        #[allow(unused_imports)]
        use super::inner;
    }
    pub use child::*;
    pub use layer::*;
    pub mod layer {
        pub mod hub {
            pub mod inner {
                pub mod helper {
                    pub fn go() {}
                }
            }
        }
    }
    pub use hub::*;
    pub use inner::*;
    pub fn run() {
        helper::go();
        ::helper::other();
    }
}
",
        ),
        (
            "a cycle is a part of a larger cycle",
            "pub mod h { pub use crate::hub::helper; }
pub mod hub { pub use crate::i::*; pub use crate::a::*; pub use crate::def::*; }
pub mod i { pub use crate::hub2::helper; }
pub mod hub2 { pub use crate::j::*; pub use crate::h::*; }
pub mod j { pub use crate::i::helper; }
pub mod a { pub use crate::j::helper; pub fn run() { helper::go(); ::helper::other(); } }
pub mod def { pub mod helper { pub fn go() {} } }
",
        ),
        (
            "an import in a cycle has only its own item in the first round",
            "pub mod m3 { pub use crate::m4::helper; }
pub mod m4 { pub use crate::a::*; pub mod helper { pub fn go() {} } }
pub mod a { pub use crate::m7::helper; pub use crate::m3::*; pub fn run() { helper::go(); ::helper::other(); } }
pub mod m7 { pub use crate::a::helper; }
",
        ),
    ];
    for (case, facade) in cases {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let root = dir.path();
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"facade\", \"helper\"]\nresolver = \"3\"\n",
        );
        for (name, dependency) in [("app", "facade"), ("facade", "helper"), ("helper", "")] {
            let entry = if dependency.is_empty() {
                String::new()
            } else {
                format!("{dependency} = {{ path = \"../{dependency}\" }}\n")
            };
            write(
                root,
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\n{entry}"
                ),
            );
        }
        write(
            root,
            "app/src/main.rs",
            "fn main() {\n    facade::a::run();\n}\n",
        );
        write(root, "facade/src/lib.rs", facade);
        write(
            root,
            "helper/src/lib.rs",
            "pub fn go() {}\npub fn other() {}\n",
        );

        let findings: Value =
            serde_json::from_str(&visibility_findings(root)).expect("the findings are JSON");
        let kinds: Vec<&str> = findings
            .as_array()
            .expect("a list of findings")
            .iter()
            .filter(|finding| {
                finding["item"]
                    .as_str()
                    .is_some_and(|item| item.ends_with("::helper::go"))
            })
            .filter_map(|finding| finding["kind"].as_str())
            .collect();
        assert_eq!(kinds, ["unnecessary-public"], "{case}: {findings:#}");
    }
}

/// When a glob chain exceeds the glob depth limit, visibility holds the enum
/// of a re-exported variant instead of emitting a breaking `pub(crate)` step.
#[test]
fn long_glob_chain_beyond_depth_limit_holds_reexported_enum() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"facade\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nfacade = { path = \"../facade\" }\n",
    );
    write(root, "app/src/main.rs", "fn main() { facade::g(); }\n");
    write(
        root,
        "facade/Cargo.toml",
        "[package]\nname = \"facade\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    let mut lib = String::from(
        "pub mod types { pub enum Deep { A } pub enum Aliased { A } pub enum Plain { B } }\n\
         mod m1 { pub use crate::types::*; }\n",
    );
    for index in 2..=17 {
        writeln!(lib, "mod m{index} {{ pub use crate::m{}::*; }}", index - 1)
            .expect("write to a string");
    }
    lib.push_str(
        "use m17::Aliased as Alias;\n\
         pub use m17::Deep::A;\n\
         pub use crate::Alias::A as AliasedA;\n\
         pub fn g() { let _ = (types::Deep::A, types::Aliased::A, types::Plain::B); }\n",
    );
    write(root, "facade/src/lib.rs", &lib);

    let text = visibility_findings(root);
    assert!(!text.contains("\"item\":\"types::Deep\""), "{text}");
    assert!(!text.contains("\"item\":\"types::Aliased\""), "{text}");
    assert!(text.contains("\"item\":\"types::Plain\""), "{text}");
}

/// In edition 2015, when a root glob probe hits the depth limit, a child module
/// with a same-named local module still holds the re-exported enum.
#[test]
fn edition_2015_root_glob_beyond_depth_limit_holds_reexported_enum() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"facade\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nfacade = { path = \"../facade\" }\n",
    );
    write(root, "app/src/main.rs", "fn main() { facade::g(); }\n");
    write(
        root,
        "facade/Cargo.toml",
        "[package]\nname = \"facade\"\nversion = \"0.1.0\"\nedition = \"2015\"\npublish = false\n",
    );
    let mut lib = String::from(
        "pub mod types { pub enum Deep { A } pub enum Plain { B } }\n\
         mod m1 { pub use types::*; }\n",
    );
    for index in 2..=17 {
        writeln!(lib, "mod m{index} {{ pub use m{}::*; }}", index - 1).expect("write to a string");
    }
    lib.push_str(
        "use m17::*;\n\
         pub mod view { mod Deep {} pub use Deep::A; }\n\
         pub fn g() { let _ = (types::Deep::A, types::Plain::B, view::A); }\n",
    );
    write(root, "facade/src/lib.rs", &lib);

    let text = visibility_findings(root);
    assert!(!text.contains("\"item\":\"types::Deep\""), "{text}");
    assert!(text.contains("\"item\":\"types::Plain\""), "{text}");
}
