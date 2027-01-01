//! Black-box tests of the visibility rules: the uses that the code does not
//! write as a plain path, and the step for an item that only tests need.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;

use assert_cmd::Command;
use serde_json::Value;

const MANIFESTS: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"tool\"]\nresolver = \"3\"\n",
    ),
    (
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [build-dependencies]\ntool = { path = \"../tool\" }\n",
    ),
    (
        "tool/Cargo.toml",
        "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    ),
    ("tool/src/lib.rs", ""),
];

/// The findings of a workspace with `files`, as `item: step`.
fn steps(files: &[(&str, &str)]) -> Vec<String> {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    for (path, text) in MANIFESTS.iter().chain(files) {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("create a folder");
        fs::write(path, text).expect("write a file");
    }
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args(["dead-code", "--only-rules", "visibility"])
        .args(["--format", "json", "--report-only", "--offline"])
        .current_dir(dir.path())
        .output()
        .expect("run the command");
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    report["sections"]["visibility"]["findings"]
        .as_array()
        .expect("a list of findings")
        .iter()
        .map(|row| {
            let item = row["item"].as_str().expect("an item");
            let action = &row["actions"][0];
            let text = action["description"].as_str().expect("a description");
            assert!(row["test_only"] != true || action["auto_fixable"] == false);
            let step = match action["to"].as_str() {
                Some(to) if text.contains("you can also put") => {
                    return format!("{item}: '{to}' or cfg(test)");
                }
                _ if text.contains("and on that code") => "cfg(test) on each",
                _ if row["test_only"] == true => "cfg(test)",
                Some("") => "private",
                Some(to) => to,
                None => "remove",
            };
            format!("{item}: {step}")
        })
        .collect()
}

/// Each build of a package runs its build script, so the items that the script
/// needs are no test code.
#[test]
fn an_item_that_a_build_script_reaches_is_not_test_only() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("app/build.rs", "fn main() { tool::gather(); }\n"),
        (
            "tool/src/lib.rs",
            "pub mod info;\npub fn gather() { info::plain(); }\n",
        ),
        ("tool/src/info.rs", "pub fn plain() {}\n"),
    ]);
    assert_eq!(found, ["info::plain: pub(crate)", "info: pub(crate)"]);
}

/// `#[cfg(test)]` on an item breaks the build when a function or a `use` without
/// that attribute names the item. A `use` in a test module has the attribute.
#[test]
fn the_step_of_a_test_only_item_tells_when_other_code_names_it() {
    let found = steps(&[
        (
            "app/src/main.rs",
            "mod part;\nuse part::used;\nfn main() { used(); }\n\
             #[cfg(test)]\nmod t { #[test] fn t() { crate::part::outer(); } }\n",
        ),
        (
            "app/src/part.rs",
            "pub(crate) fn used() {}\npub(crate) fn outer() { inner(); }\npub(crate) fn inner() {}\n",
        ),
        (
            "tool/src/lib.rs",
            "pub mod util;\n#[cfg(test)]\nmod t {\n    use crate::util::{Made, outer};\n    \
             #[test] fn t() { use crate::util::block; outer(); block(); Made::new(); }\n}\n",
        ),
        (
            "tool/src/util.rs",
            "pub fn outer() { inner(); }\npub fn inner() {}\npub fn block() {}\n\
             pub struct Made;\nimpl Made { pub fn new() -> Made { Made } }\n",
        ),
    ]);
    assert_eq!(
        found,
        [
            "part::inner: cfg(test) on each",
            "util: pub(crate)",
            "util::outer: cfg(test)",
            "util::inner: cfg(test) on each",
            "util::block: cfg(test)",
            "util::Made: cfg(test) on each",
            "util::Made::new: cfg(test)",
        ]
    );
}

/// `cfg(test)` on a module or an enum removes its items too. So it is not the step
/// when production code uses one of the items through an import, and only a test
/// names the module or the enum itself.
#[test]
fn a_holder_of_a_production_item_is_not_test_only() {
    let found = steps(&[
        ("app/src/main.rs", "mod a;\nfn main() { a::g(); }\n"),
        (
            "app/src/a.rs",
            "use self::path::f;\nuse self::outer::inner;\nuse self::inner::chain;\n\
             use self::Choice::One;\nuse self::helper::only_a_test;\n\
             pub(super) mod path { pub(super) fn f() {} }\n\
             pub(super) mod outer { pub(crate) mod inner { pub(crate) fn chain() {} } }\n\
             pub(super) mod block { pub(super) fn local() {} }\n\
             pub(super) enum Choice { One }\n\
             pub(super) mod helper { pub(super) fn only_a_test() {} }\n\
             pub(super) fn g() { use self::block::local; f(); chain(); local(); let _ = One; }\n\
             fn unused() { only_a_test(); }\n\
             #[cfg(test)]\nmod t {\n#[test]\nfn t() {\n\
             super::path::f(); super::outer::inner::chain(); super::block::local();\n\
             let _ = super::Choice::One; super::helper::only_a_test(); super::unused();\n}\n}\n",
        ),
    ]);
    assert_eq!(
        found,
        [
            "a::path: private",
            "a::outer: private",
            "a::block: private",
            "a::Choice: private",
            "a::helper: '' or cfg(test)",
        ]
    );
}

/// Production code can need a module, an enum or a trait in a way that the check does
/// not see. So `#[cfg(test)]` is never the only step.
#[test]
fn a_module_an_enum_and_a_trait_get_the_smaller_keyword() {
    let test = "#[cfg(test)]\nmod t { #[test] fn t() { super::u::f(); let _ = super::E::A; super::T::m(&1u8); } }\n";
    let code = format!(
        "use self::u::f;\nuse self::E::A;\npub(super) mod u {{ pub(super) fn f() {{}} }}\n\
         #[derive(Debug)]\npub(super) enum E {{ A }}\n\
         pub(super) trait T {{ fn s() {{}} fn m(&self) {{}} }}\nimpl T for u8 {{}}\n\
         macro_rules! m {{ () => {{ f() }} }}\n\
         pub fn g() {{ m!(); println!(\"{{:?}}\", A); <u8>::s(); }}\n{test}"
    );
    let found = steps(&[
        ("app/src/main.rs", "mod a;\nfn main() { a::g(); }\n"),
        ("app/src/a.rs", &code),
    ]);
    assert_eq!(
        found,
        [
            "a::u: '' or cfg(test)",
            "a::E: '' or cfg(test)",
            "a::T: '' or cfg(test)",
        ]
    );
}

/// rustc rejects a `pub(crate) use` of a variant when its enum is private.
#[test]
fn an_enum_with_re_exported_variants_keeps_its_keyword() {
    for path in ["{A, B}", "A", "*"] {
        let code = format!(
            "mod a {{ pub(crate) enum E {{ A, B }} pub(crate) use self::E::{path}; }}\n\
             fn main() {{ let _ = a::A; }}\n"
        );
        let found = steps(&[("app/src/main.rs", &code)]);
        assert!(
            found.iter().all(|row| !row.starts_with("a::E:")),
            "{found:?}"
        );
    }
}

/// rustc rejects a `pub use` of a variant when its enum is `pub(crate)`.
#[test]
fn an_enum_with_publicly_re_exported_variants_stays_pub() {
    let shared = "#[path = \"../src/p.rs\"]\nmod p;\npub use p::E::A;\nfn main() {}\n";
    let call = "fn main() { tool::p::r(); }\n";
    for (code, example, stays) in [
        ("pub use self::E::A;", call, true),
        ("mod q { pub use crate::p::E::A; }", call, true),
        ("use self as me;\npub use me::E::A;", call, true),
        ("", shared, true),
        ("pub(crate) use self::E::A;", call, false),
        ("pub use crate::other::E::A;", call, false),
    ] {
        let part =
            format!("pub enum E {{ A, B }}\n{code}\npub fn r() {{ let _ = (E::A, E::B); }}\n");
        let found = steps(&[
            ("app/src/main.rs", "fn main() {}\n"),
            (
                "tool/src/lib.rs",
                "pub mod p;\npub mod other { pub enum E { A } }\n",
            ),
            ("tool/src/p.rs", &part),
            ("tool/examples/e.rs", example),
        ]);
        let narrowed = found.contains(&"p::E: pub(crate)".to_owned());
        assert_eq!(narrowed, !stays, "{code} {example}: {found:?}");
    }
}

/// Production code can use an `impl` block and not name the items in its header. An
/// alias as the self type is such an item, but a struct as the self type is not.
#[test]
fn a_test_item_in_the_header_of_an_impl_has_no_finding() {
    for keyword in ["pub", "pub(super)"] {
        let part = format!(
            "{keyword} struct S;\n{keyword} struct Own;\n{keyword} struct Gated;\n\
             {keyword} type D = R;\n{keyword} const K: usize = 1;\n\
             trait P<T> {{ fn m(&self) {{}} }}\ntrait Q<const N: usize> {{ fn n(&self) {{}} }}\n\
             struct R;\nimpl P<S> for R {{}}\nimpl Q<{{ K }}> for R {{}}\n\
             impl D {{ fn d(&self) {{}} }}\nimpl Own {{ fn o(&self) {{}} }}\n\
             #[cfg(test)]\nimpl P<Gated> for u8 {{}}\n\
             pub fn g() {{ R.m(); R.n(); R.d(); }}\n\
             #[cfg(test)]\nmod t {{ #[test] fn t() {{\n\
             let _: super::D = super::R; let _ = (super::S, super::K, super::Gated);\n\
             super::Own.o();\n}} }}\n"
        );
        let found = steps(&[
            ("app/src/main.rs", "fn main() {}\n"),
            ("tool/src/lib.rs", "pub mod a;\n"),
            ("tool/src/a.rs", &part),
            ("tool/examples/e.rs", "fn main() { tool::a::g(); }\n"),
        ]);
        assert_eq!(
            found,
            ["a::Own: cfg(test) on each", "a::Gated: cfg(test)"],
            "{keyword}"
        );
    }
}

/// One `#[cfg(test)]` applies to each target that holds the file, and Cargo builds an
/// example without `cfg(test)`. A test target has `cfg(test)`.
#[test]
fn an_item_in_a_shared_file_gets_a_step_that_is_correct_in_each_target() {
    for (path, code, steps_of_item) in [
        (
            "tool/examples/e.rs",
            "fn main() { p::part(); }",
            ["p::part: 'pub(crate)' or cfg(test)", "p::inner: private"].as_slice(),
        ),
        (
            "tool/tests/e.rs",
            "#[test]\nfn t() { p::part(); }",
            ["p::part: cfg(test)", "p::inner: cfg(test) on each"].as_slice(),
        ),
    ] {
        let target = format!("#[path = \"../src/p.rs\"]\nmod p;\n{code}\n");
        let mut found = steps(&[
            ("app/src/main.rs", "fn main() {}\n"),
            (
                "tool/src/lib.rs",
                "pub mod p;\n#[cfg(test)]\nmod t { #[test] fn t() { crate::p::part(); } }\n",
            ),
            (
                "tool/src/p.rs",
                "pub fn part() { inner(); }\npub(crate) fn inner() {}\n",
            ),
            (path, &target),
        ]);
        found.retain(|row| row.starts_with("p::"));
        found.dedup();
        assert_eq!(found, steps_of_item, "{path}");
    }
}

/// A `use` in an example can supply a name of a shared file, and the code of the example
/// then does not name the item of the file.
#[test]
fn an_item_that_a_use_of_another_target_needs_stays_available() {
    let test = "pub mod p;\n#[test]\nfn t() { let _ = p::Alias::A; }\n";
    let alias = "pub enum E { A }\npub use E as Alias;\n";
    let step = ["p::Alias: 'pub(crate)' or cfg(test)"].as_slice();
    let call = "pub mod p;\npub fn f() {}\npub fn g() { p::api(); }\n";
    for (lib, part, example, expected) in [
        (
            test,
            alias,
            "use p::Alias::A;\nfn main() { let _ = A; }",
            step,
        ),
        (
            test,
            alias,
            "use p::Alias::*;\nfn main() { let _ = A; }",
            step,
        ),
        (
            call,
            "pub use crate::f as api;\n",
            "pub fn f() {}\npub use p::api;\nfn main() { tool::g(); p::api(); }",
            &[],
        ),
    ] {
        let example = format!("#[path = \"../src/p.rs\"]\nmod p;\n{example}\n");
        let found = steps(&[
            ("app/src/main.rs", "fn main() {}\n"),
            ("tool/src/lib.rs", lib),
            ("tool/src/p.rs", part),
            ("tool/examples/e.rs", &example),
        ]);
        assert_eq!(found, expected, "{example}");
    }
}

/// A `pub use` of a module at the crate root holds the module, and the report
/// first gives the `use`. When another crate uses the re-exported module, both
/// keep `pub`. A `pub use` of an external crate root is not a local re-export.
#[test]
fn a_module_reexport_at_the_crate_root_keeps_the_module_public() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        (
            "tool/src/lib.rs",
            "pub mod api { pub fn f() {} }\npub use api as service;\n\
             pub fn g() { service::f(); }\n",
        ),
        ("tool/examples/e.rs", "fn main() { tool::g(); }\n"),
    ]);
    assert_eq!(found, ["api::f: pub(crate)", "service: pub(crate)"]);

    let used = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        (
            "tool/src/lib.rs",
            "pub mod api { pub fn f() {} }\npub use api as service;\n",
        ),
        ("tool/examples/e.rs", "fn main() { tool::service::f(); }\n"),
    ]);
    assert_eq!(used, Vec::<String>::new());

    let external_crate_root = steps(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"tool\", \"dep\"]\nresolver = \"3\"\n",
        ),
        (
            "dep/Cargo.toml",
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
        ),
        ("dep/src/lib.rs", "pub fn d() {}\n"),
        (
            "tool/Cargo.toml",
            "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [dependencies]\ndep = { path = \"../dep\" }\n",
        ),
        ("app/src/main.rs", "fn main() {}\n"),
        (
            "tool/src/lib.rs",
            "pub use dep as alias;\npub fn g() { alias::d(); }\n",
        ),
        ("tool/examples/e.rs", "fn main() { tool::g(); }\n"),
    ]);
    assert!(
        external_crate_root
            .iter()
            .all(|row| !row.starts_with("alias: ")),
        "{external_crate_root:?}"
    );

    let private_reexport_chain = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        (
            "tool/src/lib.rs",
            "mod impls { pub mod api { pub fn f() {} } }\n\
             pub use impls::api as service;\n\
             mod internal { pub use crate::service as hidden; }\n\
             pub fn g() { internal::hidden::f(); }\n",
        ),
        ("tool/examples/e.rs", "fn main() { tool::g(); }\n"),
    ]);
    assert!(
        private_reexport_chain
            .iter()
            .all(|row| !row.starts_with("service: ")),
        "{private_reexport_chain:?}"
    );

    let cfg_twin_super = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        (
            "tool/src/lib.rs",
            "#[cfg(unix)]\npub mod api { pub mod paths { pub use super as service; } pub fn f() {} }\n\
             #[cfg(not(unix))]\npub mod api { pub mod paths { pub use super as service; } pub fn f() {} }\n\
             pub fn g() { api::paths::service::f(); }\n",
        ),
        ("tool/examples/e.rs", "fn main() { tool::g(); }\n"),
    ]);
    assert!(
        cfg_twin_super.iter().all(|row| !row.starts_with("api: ")),
        "{cfg_twin_super:?}"
    );
}

/// Cargo builds a library without `cfg(test)` for an example and for a test of another
/// crate, and it builds the modules of an example without it too.
#[test]
fn an_item_that_an_example_or_another_crate_needs_keeps_out_of_cfg_test() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("tool/src/lib.rs", "pub mod p;\n"),
        (
            "tool/src/p.rs",
            "pub fn part() { inner(); }\npub(crate) fn inner() {}\npub(crate) fn unit() {}\n\
             #[cfg(test)]\nmod t { #[test] fn t() { super::unit(); } }\n",
        ),
        ("tool/tests/it.rs", "#[test]\nfn t() { tool::p::part(); }\n"),
        ("tool/examples/e/main.rs", "mod a;\nfn main() { a::g(); }\n"),
        (
            "tool/examples/e/a.rs",
            "pub fn g() { f(); }\npub(super) fn f() {}\n",
        ),
    ]);
    assert_eq!(
        found,
        ["a::f: private", "p::inner: private", "p::unit: cfg(test)"]
    );
}

/// Two `mod` items with opposite conditions are one module, and each of them needs
/// the same step.
#[test]
fn each_cfg_twin_of_a_needed_module_keeps_its_production_step() {
    let found = steps(&[
        (
            "app/src/main.rs",
            "use self::imp::f;\n#[cfg(unix)]\n#[path = \"one.rs\"]\npub(crate) mod imp;\n\
             #[cfg(not(unix))]\n#[path = \"two.rs\"]\npub(crate) mod imp;\n\
             fn main() { f(); }\n#[cfg(test)]\nmod t { #[test] fn t() { super::imp::f(); } }\n",
        ),
        ("app/src/one.rs", "pub(super) fn f() {}\n"),
        ("app/src/two.rs", "pub(super) fn f() {}\n"),
    ]);
    assert_eq!(found, ["imp: private", "imp: private"]);
}

/// The string of an attribute can hold a type, bounds or an expression. The words
/// of a sentence are no uses.
#[test]
fn the_code_in_an_attribute_string_is_a_use() {
    let found = steps(&[
        (
            "app/src/main.rs",
            "mod schema;\n#[derive(Schema)]\nstruct A {\n\
             #[schemars(with = \"Option<Vec<schema::Listed>>\")]\na: u8,\n\
             #[builder(default = \"schema::build(1)\")]\nb: u8,\n\
             #[serde(bound = \"u8: schema::Bound\")]\nc: u8,\n\
             #[educe(bound = \"where u8: schema::Where\")]\ne: u8,\n\
             #[educe(bound = \" where\\tu8: schema::Spaced\")]\nf: u8,\n\
             #[arg(help = \"Use a Sentence (schema::Sentence) for this\")]\nd: u8,\n}\n\
             fn main() {}\n",
        ),
        (
            "app/src/schema.rs",
            "pub(super) struct Listed;\npub(super) fn build(x: u8) -> u8 { x }\n\
             pub(super) trait Bound {}\npub(super) trait Where {}\npub(super) trait Spaced {}\npub(super) struct Sentence;\n\
             fn _own(_: Listed, _: Sentence) -> u8 where u8: Bound + Where + Spaced { build(2) }\n",
        ),
    ]);
    assert_eq!(found, ["schema::Sentence: private"]);
}

/// `write!` and `writeln!` call the method `write_fmt` of their first argument,
/// which can be an inherent method.
#[test]
fn a_write_macro_uses_the_method_write_fmt() {
    let out = |name: &str| {
        format!(
            "pub struct {name};\nimpl {name} {{\n    pub fn write_fmt(&mut self, _: std::fmt::Arguments<'_>) \
             -> std::fmt::Result {{ Ok(()) }}\n}}\n"
        )
    };
    for call in [
        "write!(out, \"x\").ok();",
        "assert!(writeln!(out, \"x\").is_ok());",
    ] {
        let main = format!("mod out;\nfn main() {{ let mut out = out::Out; {call} }}\n");
        let found = steps(&[("app/src/main.rs", &main), ("app/src/out.rs", &out("Out"))]);
        assert!(
            !found.iter().any(|row| row.contains("write_fmt")),
            "{call}: {found:?}"
        );
    }
}

/// In edition 2015, a `use` path starting with `::` or a name from a root glob
/// import resolves from the crate root and holds the enum of a re-exported variant.
#[test]
fn edition_2015_global_and_root_glob_imports_hold_reexported_enums() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("app/build.rs", "fn main() { tool::g(); }\n"),
        (
            "tool/Cargo.toml",
            "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2015\"\npublish = false\n",
        ),
        (
            "tool/src/lib.rs",
            "pub enum Global { A }\n\
             use ::Global as New;\n\
             pub use New::A;\n\
             pub mod types { pub enum Status { Good } }\n\
             use types::*;\n\
             pub mod view { pub struct Status; pub use Status::Good as Item; }\n\
             pub enum Unused { B }\n\
             pub fn g() { let _ = (Global::A, types::Status::Good, view::Item, Unused::B); }\n",
        ),
    ]);
    assert!(
        !found.iter().any(|row| row.starts_with("Global:")),
        "{found:?}"
    );
    assert!(
        !found.iter().any(|row| row.starts_with("types::Status:")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|row| row == "Unused: pub(crate)"),
        "{found:?}"
    );
}

/// A module declared inside a function resolves `super` to the enclosing module,
/// preserves public imports, and keeps shared files out of `#[cfg(test)]`.
#[test]
fn function_declared_inline_and_file_modules_hold_reexports_and_shared_items() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("app/build.rs", "fn main() { tool::g(); }\n"),
        (
            "tool/src/lib.rs",
            "pub enum Inline { A }\n\
             pub enum FileMod { A }\n\
             pub enum Plain { A }\n\
             pub mod p;\n\
             pub fn g() {\n\
                 mod view { pub use super::Inline::A; }\n\
                 #[path = \"file_view.rs\"] mod file_view;\n\
                 let _ = (view::A, Inline::A, file_view::A, FileMod::A, Plain::A);\n\
             }\n\
             #[test] fn unit() { p::part(); p::only_unit(); }\n",
        ),
        ("tool/src/file_view.rs", "pub use crate::FileMod::A;\n"),
        ("tool/src/p.rs", "pub fn part() {}\npub fn only_unit() {}\n"),
        (
            "tool/examples/e.rs",
            "fn main() {\n    #[path = \"../src/p.rs\"] mod util;\n    util::part();\n}\n",
        ),
    ]);
    assert!(
        !found.iter().any(|row| row.starts_with("Inline:")),
        "{found:?}"
    );
    assert!(
        !found.iter().any(|row| row.starts_with("FileMod:")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|row| row == "Plain: pub(crate)"),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|row| row == "p::part: 'pub(crate)' or cfg(test)"),
        "{found:?}"
    );
    assert!(
        found.iter().any(|row| row == "p::only_unit: cfg(test)"),
        "{found:?}"
    );
}

/// An inline module in a `#[cfg(test)]` mock file does not mark the matching
/// inline module in the production file as test code.
#[test]
fn mock_file_inline_module_keeps_production_impl_out_of_cfg_test() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("app/build.rs", "fn main() { tool::g(); }\n"),
        (
            "tool/src/lib.rs",
            "pub struct Prod;\n\
             pub struct TestOnly;\n\
             struct R;\n\
             trait P<T> { fn m(&self) {} }\n\
             #[cfg(not(test))] mod backend;\n\
             #[cfg(test)] #[path = \"mock.rs\"] mod backend;\n\
             pub fn g() { R.m(); }\n\
             #[test] fn t() { let _ = (Prod, TestOnly); }\n",
        ),
        (
            "tool/src/backend.rs",
            "mod sub { impl crate::P<crate::Prod> for crate::R {} }\n",
        ),
        (
            "tool/src/mock.rs",
            "mod sub { impl crate::P<()> for crate::R {} }\n",
        ),
    ]);
    assert!(
        !found.iter().any(|row| row.starts_with("Prod:")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|row| row == "TestOnly: cfg(test)"),
        "{found:?}"
    );
}

/// A function-local `mod E {}` does not hide an enum `E` imported by a glob
/// in the enclosing module.
#[test]
fn block_local_module_does_not_hide_enclosing_glob_import() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("app/build.rs", "fn main() { tool::g(); }\n"),
        (
            "tool/src/lib.rs",
            "pub mod types { pub enum E { A } pub enum Plain { B } }\n\
             use types::*;\n\
             pub use E::A;\n\
             pub fn g() { mod E {} let _ = (types::E::A, types::Plain::B); }\n",
        ),
    ]);
    assert!(
        !found.iter().any(|row| row.starts_with("types::E:")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|row| row == "types::Plain: pub(crate)"),
        "{found:?}"
    );
}
