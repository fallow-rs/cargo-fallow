//! Black-box tests of the `visibility` command: name credits, which credit
//! each item with one name.
//!
//! Each test writes a small workspace to a temporary directory and checks the
//! set of findings. A finding is `kind item`, for example
//! `unnecessary_public util::helper`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// The manifests of a workspace with three members: the binary `app`, the
/// library `mid` that `app` uses, and the library `base` that `mid` uses.
const MANIFESTS: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\"]\nresolver = \"3\"\n",
    ),
    (
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nmid = { path = \"../mid\" }\n",
    ),
    (
        "mid/Cargo.toml",
        "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nbase = { path = \"../base\" }\n",
    ),
    (
        "base/Cargo.toml",
        "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dev-dependencies]\ntesting = { path = \"../testing\" }\n",
    ),
    (
        "testing/Cargo.toml",
        "[package]\nname = \"testing\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    ),
];

/// Writes the workspace with `files` added to the manifests.
fn workspace(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    for (path, text) in MANIFESTS.iter().chain(files) {
        write(dir.path(), path, text);
    }
    for default in [
        "app/src/main.rs",
        "mid/src/lib.rs",
        "base/src/lib.rs",
        "testing/src/lib.rs",
    ] {
        if !dir.path().join(default).exists() {
            write(dir.path(), default, "");
        }
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create a folder");
    }
    fs::write(path, text).expect("write a file");
}

/// The findings of the run, as `kind item` strings, and the undecided list.
fn findings(dir: &TempDir, extra: &[&str]) -> (BTreeSet<String>, BTreeSet<String>) {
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
        .arg(dir.path().join("Cargo.toml"))
        .args(extra)
        .output()
        .expect("run the binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    let vis = &report["sections"]["visibility"];
    let rows = |key: &str| -> BTreeSet<String> {
        vis[key]
            .as_array()
            .expect("an array of findings")
            .iter()
            .map(|row| {
                format!(
                    "{} {}",
                    row["kind"].as_str().unwrap_or_default(),
                    row["item"].as_str().unwrap_or_default()
                )
            })
            .collect()
    };
    (rows("findings"), rows("undecided"))
}

fn set(rows: &[&str]) -> BTreeSet<String> {
    rows.iter().map(|row| (*row).to_owned()).collect()
}

/// Code inside an item does not use the item from outside. A signature that
/// names its own function by a path that does not resolve does not expose it,
/// and its module is no use either.
#[test]
fn a_name_credit_from_inside_the_item_does_not_hold_it() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod inner {\n    pub(crate) fn foo(_x: Missing::foo) {}\n    pub fn call() { foo(todo!()); }\n}\n\
             pub fn run() { inner::call(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility inner::foo"])
    );
}

/// A field access in another crate keeps the field public. A field that only
/// its own crate accesses can be `pub(crate)`.
#[test]
fn a_name_credit_from_another_crate_keeps_the_field_public() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let s = mid::make(); let _ = s.wide; }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct S { pub wide: u8, pub narrow: u8 }\npub fn make() -> S { S { wide: 0, narrow: 0 } }\n\
             fn local(s: &S) -> u8 { s.narrow + s.wide }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["unnecessary-public S::narrow"]));
}

/// A doc test is another crate, so its name credit keeps the item public,
/// also when a credit from the own crate is in the same group.
#[test]
fn a_doc_test_name_credit_and_a_normal_one_share_a_group() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "/// ```\n/// let v = mid::Thing::default();\n/// v.shown();\n/// ```\npub fn run() { Thing.shown(); }\n\
             #[derive(Default)]\npub struct Thing;\nimpl Thing { pub fn shown(&self) {} }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
}

/// A module and a function can share a name, because they are in different
/// namespaces. The declared module does not hide the function that a glob
/// import supplies. A name in the same namespace does hide it.
#[test]
fn a_glob_import_supplies_a_name_from_another_namespace() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod parse;\nuse parse::*;\nfn shadowed() {}\npub fn run() { parse(); shadowed(); }\n",
        ),
        (
            "mid/src/parse.rs",
            "pub(crate) fn parse() { shadowed() }\npub(crate) fn shadowed() {}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility parse::shadowed"])
    );
}

/// A method call needs the trait in scope, and a glob import can be the only
/// code that brings the trait there. A trait with the same method name that is
/// not in scope gets no credit from the call.
#[test]
fn a_method_call_uses_the_trait_that_a_glob_import_supplies() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod ext;\nmod other;\nmod user;\npub fn run() { user::go(); other::go(); }\n",
        ),
        (
            "mid/src/ext.rs",
            "pub(crate) trait Called { fn twice(&self) -> u8; }\nimpl Called for u8 { fn twice(&self) -> u8 { *self } }\n\
             pub(crate) trait InMacro { fn thrice(&self) -> u8; }\nimpl InMacro for u8 { fn thrice(&self) -> u8 { *self } }\n\
             pub(crate) trait Path { fn make() -> u8; }\nimpl Path for u8 { fn make() -> u8 { 1 } }\n",
        ),
        (
            "mid/src/other.rs",
            "pub(crate) trait Local { fn twice(&self) -> u8; }\nimpl Local for u16 { fn twice(&self) -> u8 { 1 } }\n\
             pub(crate) fn go() { 1u16.twice(); }\n",
        ),
        (
            "mid/src/user.rs",
            "use crate::ext::*;\npub(crate) fn go() { 1u8.twice(); assert_eq!(1u8.thrice(), 1); u8::make(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility other::Local"])
    );
}

/// A build can apply each attribute inside `cfg_attr`, so the attribute holds
/// the item the same as a plain one.
#[test]
fn an_attribute_inside_cfg_attr_holds_the_item() {
    let found = |exported: &str, bound: &str, allowed: &str, derived: &str| {
        let lib = format!(
            "#[{exported}]\npub extern \"C\" fn exported() {{}}\n#[{bound}]\npub fn bound() {{}}\n\
             #[{allowed}]\npub fn allowed() {{}}\n#[{derived}]\nstruct Derived {{ pub(crate) field: u8 }}\n\
             #[cfg_attr(test, inline)]\npub fn dead() {{}}\npub fn run() {{ let _: Derived; }}\n"
        );
        let dir = workspace(&[
            ("app/src/main.rs", "fn main() { mid::run(); }\n"),
            ("mid/src/lib.rs", &lib),
        ]);
        findings(&dir, &[])
    };
    let plain = found(
        "unsafe(no_mangle)",
        "wasm_bindgen",
        "allow(dead_code)",
        "derive(Debug)",
    );
    let conditional = found(
        "cfg_attr(not(test), unsafe(no_mangle))",
        "cfg_attr(feature = \"wasm\", wasm_bindgen)",
        "cfg_attr(unix, cfg_attr(not(test), allow(dead_code)))",
        "cfg_attr(feature = \"debug\", derive(Debug))",
    );
    assert_eq!(conditional, plain);
    assert!(plain.0.contains("dead-public dead"), "{plain:?}");
    assert!(!plain.0.contains("dead-public exported"), "{plain:?}");
}

/// The findings of a binary with this `main.rs` and one more file.
fn findings_of(main: &str, path: &str, text: &str) -> BTreeSet<String> {
    let dir = workspace(&[("app/src/main.rs", main), (path, text)]);
    findings(&dir, &[]).0
}

/// Two glob imports lead to one module. The first way hides the function, the
/// second one supplies it.
#[test]
fn a_name_that_one_glob_import_hides_comes_from_another_one() {
    let main = "mod a { use crate::b::*; fn run() {} }\n\
                mod b { pub(crate) fn run() {} pub(crate) fn local() {} fn k() { local() } }\n\
                mod c { pub(crate) use crate::b::*; }\nmod other { mod run {} }\n\
                use a::*;\nuse c::*;\nfn main() { run(); }\n";
    assert_eq!(
        findings_of(main, "app/src/unused.rs", ""),
        set(&["unnecessary-restricted-visibility b::local"])
    );
}

/// A struct with named fields has no constructor function, so it does not hide
/// a function with its name. A unit struct has one.
#[test]
fn a_record_struct_does_not_hide_a_function() {
    let main = "mod funcs { pub(crate) fn Parse() {} pub(crate) fn Unit() {} }\nuse funcs::*;\n\
                struct Parse {}\nstruct Unit;\nfn main() { Parse(); let _ = Unit; }\n";
    assert_eq!(
        findings_of(main, "app/src/unused.rs", ""),
        set(&["unnecessary-restricted-visibility funcs::Unit"])
    );
}

/// The graph has no imports of an `include!` file, so a method call there can
/// use each trait with the method. A path through a
/// module of the workspace names no trait member.
#[test]
fn a_trait_gets_credit_only_from_code_that_can_use_it() {
    let ext = "pub(crate) trait Ext { fn read(&self) {} }\nimpl Ext for u8 {}\n\
               pub(crate) fn go() { 1u8.read(); }\n";
    let modules =
        "mod user { include!(\"user.rs\"); }\nuse ext::go;\nfn main() { go(); user::go(); }\n";
    let in_file = format!("mod ext {{ {ext} }}\n{modules}");
    assert_eq!(
        findings_of(
            &in_file,
            "app/src/user.rs",
            "use crate::ext::*;\npub fn go() { 1u8.read(); }\n"
        ),
        set(&[])
    );
    let in_path = format!(
        "mod ext {{ {ext} }}\nmod io {{ pub(crate) fn read() {{}} }}\nuse ext::*;\nfn main() {{ io::read(); go(); }}\n"
    );
    assert_eq!(
        findings_of(&in_path, "app/src/unused.rs", ""),
        set(&["unnecessary-restricted-visibility ext::Ext"])
    );
}

/// A glob re-export gives only the traits and the functions that its module can
/// see. A module with the name of the function does not end the chain, so the
/// function must be visible in `middle`.
#[test]
fn a_chain_of_glob_imports_needs_the_trait_and_the_function_visible() {
    let main = "mod ext {\n    pub(crate) trait Ext { fn read(&self) {} }\n    impl Ext for u8 {}\n    \
                pub(crate) trait Own { fn own(&self) {} }\n    impl Own for u8 {}\n    \
                pub(crate) fn parse() { 1u8.own(); }\n    \
                mod prelude { pub(super) use crate::middle::*; mod parse {} }\n    \
                pub(crate) mod below {\n        use super::prelude::*;\n        \
                pub(crate) fn go() { 1u8.read(); parse(); }\n    }\n}\n\
                mod middle { pub(crate) use crate::ext::*; }\n\
                fn main() { ext::below::go(); }\n";
    assert_eq!(
        findings_of(main, "app/src/unused.rs", ""),
        set(&["unnecessary-restricted-visibility ext::Own"])
    );
}

/// A build without the feature has the attribute but not the derive, so the
/// attribute is a macro and no derive helper.
#[test]
fn a_conditional_derive_does_not_explain_a_plain_attribute() {
    let lib = "#[expose]\n#[cfg_attr(feature = \"serde\", derive(Thing))]\npub struct Kept;\n\
               #[cfg_attr(feature = \"serde\", derive(Thing), helper)]\npub struct Dead;\n\
               #[derive(Thing)]\n#[tool::expose]\npub struct WithPath;\n";
    let dir = workspace(&[("mid/src/lib.rs", lib)]);
    assert_eq!(findings(&dir, &[]).0, set(&["dead-public Dead"]));
}

/// A file behind `cfg_x! { mod name; }` holds uses and items as each other
/// file does. The `mod` item in the macro tokens gets no finding, because the
/// macro can need its keyword.
#[test]
fn a_module_that_a_macro_call_declares_gives_uses_and_findings() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::runtime::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod util;\ncfg_rt! {\n    pub mod runtime;\n    pub mod idle;\n    pub(crate) mod local;\n}\n",
        ),
        (
            "mid/src/util.rs",
            "pub(crate) fn shared() {}\npub(crate) fn own() {}\npub(crate) fn call() { own(); }\n",
        ),
        (
            "mid/src/runtime.rs",
            "use crate::util;\npub fn run() { util::shared(); crate::util::call(); }\npub fn dead() {}\n",
        ),
        ("mid/src/idle.rs", ""),
        ("mid/src/local.rs", ""),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public runtime::dead",
            "unnecessary-restricted-visibility util::own",
        ])
    );
    assert_eq!(undecided, set(&[]));
}

/// A `use` in the tokens of a macro call is an import of the module around the
/// call. The macro can leave it out, so its name hides no glob import and no
/// crate.
#[test]
fn a_use_in_the_tokens_of_a_macro_call_is_an_import() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "feature! { pub(crate) use real::*; }\n#[cfg(not(unix))]\npub(crate) use stub::*;\n\
             cfg_if! { if #[cfg(unix)] { pub(crate) use unix::net as sys; use shim::base; } }\n\
             #[cfg(not(unix))]\npub(crate) use other::net as sys;\n\
             cfg_if! {\n    if #[cfg(windows)] { pub(crate) use old::linux; }\n    \
             else { pub(crate) use {uapi::*, linux::can::*}; }\n}\n\
             mod real { pub(crate) fn has() {} pub(crate) fn unused() {} }\n\
             mod stub { pub(crate) fn has() {} }\n\
             mod unix { pub(crate) mod net { pub(crate) fn dial() {} } }\n\
             mod other { pub(crate) mod net { pub(crate) fn dial() {} } }\n\
             mod old { pub(crate) mod linux { pub(crate) fn id() {} } }\n\
             mod uapi { pub(crate) mod linux { pub(crate) mod can { pub(crate) fn send() {} } } }\n\
             mod shim { pub(crate) mod base { pub(crate) fn go() {} } }\n\
             mod user { pub(crate) fn call() { crate::has(); crate::sys::dial(); crate::linux::id(); crate::send(); } }\n\
             pub fn run() { user::call(); base::go(); }\n",
        ),
        ("base/src/lib.rs", "pub fn go() {}\npub fn idle() {}\n"),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public idle",
            "unnecessary-restricted-visibility real::unused",
        ])
    );
}

/// A macro-token import does not hide a type that another branch of the macro
/// defines, so the inherent `impl` members of that type still get credit.
#[test]
fn a_macro_import_does_not_hide_a_type_in_another_branch() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod sync {\n    cfg_if! {\n        if #[cfg(feature = \"std\")] { pub(crate) use std::sync::Mutex; }\n        \
             else { pub(crate) struct Mutex; }\n    }\n    #[cfg(not(feature = \"std\"))]\n    \
             impl Mutex { pub(crate) fn create() {} pub(crate) fn unused() {} }\n}\n\
             mod user { pub(crate) fn go() { crate::sync::Mutex::create(); } }\n\
             pub fn run() { user::go(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility sync::Mutex::unused"])
    );
}

/// The tokens of a macro call can hold a type, so the graph has no item for it.
/// A path through the name of that type still names the members of its `impl`
/// block.
#[test]
fn a_path_through_a_type_in_macro_tokens_credits_its_members() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod flags;\nmod other;\nuse flags::{Flags, Flags as Renamed};\n\
             pub fn run() { Flags::make(); Renamed::renamed(); String::new(); other::run(); }\n",
        ),
        (
            "mid/src/flags.rs",
            "bitflags::bitflags! { pub(crate) struct Flags: u8 { const A = 1; } }\n\
             impl Flags {\n    pub(crate) fn make() { Self::own(); }\n    pub(crate) fn own() {}\n    \
             pub(crate) fn renamed() {}\n    pub(crate) fn new() {}\n}\n",
        ),
        (
            "mid/src/other.rs",
            "struct Other;\nimpl Other { pub(crate) fn make() {} }\npub(crate) fn run() { Other::make(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "unnecessary-restricted-visibility flags::Flags::new",
            "unnecessary-restricted-visibility flags::Flags::own",
            "unnecessary-restricted-visibility other::Other::make",
        ])
    );
}

/// A glob re-export gives only the items that its module can see. A path
/// through it needs that visibility, also from code in the module of the item.
#[test]
fn a_path_through_a_glob_reexport_needs_the_item_visible_there() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod imp;\nmod unix { pub(super) use super::imp::*; }\npub fn run() { imp::go(); }\n",
        ),
        (
            "mid/src/imp.rs",
            "pub(crate) fn seen() {}\npub(crate) fn own() {}\n\
             pub(crate) fn go() { crate::unix::seen(); own(); again(1); below::run(); }\n\
             pub(crate) fn again(n: u8) { if n > 0 { crate::unix::again(n - 1); } }\n\
             pub(crate) fn glob() {}\n\
             mod below { use crate::unix::*; pub(super) fn run() { glob(); } }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["unnecessary-restricted-visibility imp::own"]));
}

/// An `extern crate` item in the root module gives its alias to each module of
/// the crate.
#[test]
fn an_alias_of_a_crate_is_in_scope_in_each_module() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        ("base/src/lib.rs", "pub fn go() {}\npub fn idle() {}\n"),
        (
            "mid/src/lib.rs",
            "extern crate base as bb;\nextern crate self as me;\n\
             mod inner { pub(crate) fn helper() {} pub(crate) fn again() {} pub(crate) fn unused() {} }\n\
             mod user { pub(crate) fn call() { bb::go(); me::inner::helper(); ::me::inner::again(); } }\n\
             pub fn run() { user::call(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public idle",
            "unnecessary-restricted-visibility inner::unused",
        ])
    );
}

/// A name from a `use` in a block is in scope only in that block. It hides no
/// name of the module, and a glob import in a block comes before the names of
/// the module.
#[test]
fn a_use_in_a_block_hides_no_name_of_the_module() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "mod a { pub(crate) fn go() {} pub(crate) fn over() {} pub(crate) fn unused() {} }\n\
             mod b { pub(crate) fn go() {} }\nuse a::*;\nfn over() {}\n\
             fn named() { use b::go; go(); }\nfn glob() { use a::*; over(); }\n\
             fn main() { go(); over(); named(); glob(); mid::run(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "mod shim { pub(crate) mod base { pub(crate) fn go() {} pub(crate) fn idle() {} } }\n\
             fn local() { use shim::base; base::go(); }\npub fn run() { local(); base::go(); }\n",
        ),
        ("base/src/lib.rs", "pub fn go() {}\npub fn idle() {}\n"),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public idle",
            "unnecessary-restricted-visibility a::unused",
            "unnecessary-restricted-visibility shim::base::idle",
        ])
    );
}

/// `Api` is `open::S`. The glob import of a block gives its names to that block
/// only, so the re-export does not make `secret::S` a public item. The wide
/// resolver mixes the two, thus the exported surface must not use it.
#[test]
fn a_glob_import_in_a_block_adds_no_item_to_a_reexport() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let _ = (mid::S, mid::Api); mid::run(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "mod secret { pub struct S { pub x: u8 } }\nmod open { pub struct S; }\n\
             pub use open::S;\npub use S as Api;\n\
             fn block() { use secret::*; let s = S { x: 1 }; let _ = s.x; }\n\
             pub fn run() { block(); }\n",
        ),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
    assert_eq!(undecided, set(&[]));
}

/// A call such as `Id(1)` needs each tuple field to be visible. In macro tokens
/// the graph knows only the name.
#[test]
fn a_tuple_constructor_in_macro_tokens_uses_the_fields() {
    let main = "mod a {\n    pub(crate) struct Id(pub(crate) u8);\n    \
                pub(crate) struct Idle(pub(crate) u8);\n    \
                pub(crate) fn idle() -> Idle { Idle(2) }\n}\nuse a::Id;\n\
                fn main() { let ids = vec![Id(1)]; let _ = (ids.len(), a::idle()); }\n";
    let dir = workspace(&[("app/src/main.rs", main)]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility a::Idle::0"])
    );
    assert_eq!(
        undecided,
        set(&["unnecessary-restricted-visibility a::Id::0"])
    );
}

/// The re-export of `sys` is in macro tokens, so no import of `lib.rs`
/// resolves. The last name of an import still names an item, and an alias
/// stands for that name.
#[test]
fn an_import_that_does_not_resolve_uses_the_real_name() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod sys;\nuse sys::Ext as _;\nuse sys::dir::*;\nuse sys::net as sys_net;\n\
             use sys::{Fd as SysFd, Socket as SysSocket, connect as sys_connect, start as sys_start};\n\
             pub fn run() {\n    SysSocket::open();\n    SysFd(1);\n    sys_connect();\n    \
             sys_net::dial();\n    list();\n    1u8.read();\n    vec![sys_start()];\n}\n",
        ),
        (
            "mid/src/sys.rs",
            "mod unix;\nmacro_rules! platform { () => { pub(crate) use unix::*; }; }\nplatform!();\n",
        ),
        (
            "mid/src/sys/unix.rs",
            "pub(crate) struct Socket;\nimpl Socket { pub(crate) fn open() {} }\n\
             pub(crate) struct Fd(pub(crate) u8);\npub(crate) struct Idle(pub(crate) u8);\n\
             pub(crate) fn connect() {}\npub(crate) fn start() {}\npub(crate) fn unused() {}\n\
             pub(crate) mod net { pub(crate) fn dial() {} }\n\
             pub(crate) mod dir { pub(crate) fn list() {} }\n\
             pub(crate) trait Ext { fn read(&self) {} }\nimpl Ext for u8 {}\n",
        ),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "unnecessary-restricted-visibility sys::unix::Idle",
            "unnecessary-restricted-visibility sys::unix::Idle::0",
            "unnecessary-restricted-visibility sys::unix::unused",
        ])
    );
    assert_eq!(undecided, set(&[]));
}

/// When a local module and a workspace crate share a name, a wide lookup steps
/// through both. If the local module cannot resolve the next segment (for
/// example behind a macro re-export) while the crate can, the path still needs
/// a fallback name credit for the local item.
#[test]
fn a_wide_union_keeps_fallback_credit_when_one_branch_fails() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        ("base/src/lib.rs", "pub fn go() {}\n"),
        (
            "mid/src/lib.rs",
            "macro_rules! platform { ($($t:tt)*) => { $($t)* } }\n\
             mod base {\n\
                 mod imp { pub(crate) fn go() {} pub(crate) fn unused() {} }\n\
                 platform! { pub(crate) use imp::*; }\n\
             }\n\
             pub fn run() { base::go(); ::base::go(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility base::imp::unused"])
    );
}

/// A struct base, `..base`, needs each field of the struct. The struct is in a macro
/// call, in the body of a macro, or behind an import that a macro makes. `Point` is
/// the control: the `..` of a pattern needs no field.
#[test]
fn a_struct_base_in_tokens_uses_each_field() {
    let main = "mod a {\n    #[derive(Default)]\n    \
                pub(crate) struct Call { pub(crate) size: u8, pub(crate) idle: u8 }\n    \
                #[derive(Default)]\n    \
                pub(crate) struct Body { pub(crate) low: u8, pub(crate) high: u8 }\n    \
                #[derive(Default)]\n    \
                pub(crate) struct Made { pub(crate) name: u8, pub(crate) spare: u8 }\n    \
                pub(crate) struct Point { pub(crate) x: u8, pub(crate) y: u8 }\n    \
                pub(crate) fn sum(call: &Call, body: &Body, made: &Made) -> u8 {\n        \
                call.size + call.idle + body.low + body.high + made.name + made.spare\n    }\n    \
                pub(crate) fn point() -> Point { Point { x: 1, y: 2 } }\n}\n\
                macro_rules! body {\n    ($($name:ident: $value:expr,)*) => {\n        \
                a::Body { $($name: $value,)* ..Default::default() }\n    };\n}\n\
                macro_rules! bring {\n    () => { use a::Made; };\n}\nbring!();\n\
                fn main() {\n    let call = vec![a::Call { size: 1, ..Default::default() }];\n    \
                let made = Made { name: 1, ..Default::default() };\n    \
                assert_eq!(a::sum(&call[0], &body!(low: 1,), &made), 3);\n    \
                assert!(matches!(a::point(), a::Point { x: 1, .. }));\n}\n";
    let dir = workspace(&[("app/src/main.rs", main)]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility a::Point::y"])
    );
}

/// A struct update through a type alias needs each field. A pattern with `..`
/// and a link in the alias documentation do not need the other fields.
#[test]
fn a_struct_base_through_a_type_alias_uses_each_field() {
    let main = "mod a {\n    #[derive(Default)]\n    \
                pub(crate) struct Config { pub(crate) size: u8, pub(crate) idle: u8 }\n    \
                /// See also [`Point`].\n    pub(crate) type Made = Config;\n    \
                pub(crate) fn sum(c: &Config) -> u8 { c.size + c.idle }\n    \
                pub(crate) struct Point { pub(crate) x: u8, pub(crate) y: u8 }\n    \
                pub(crate) fn point() -> Point { Point { x: 1, y: 2 } }\n}\n\
                fn main() {\n    let c: a::Config = a::Made { size: 1, ..Default::default() };\n    \
                assert_eq!(a::sum(&c), 1);\n    \
                if let a::Point { x: 1, .. } = a::point() {}\n}\n";
    let dir = workspace(&[("app/src/main.rs", main)]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility a::Point::y"])
    );
    assert!(undecided.contains("unnecessary-restricted-visibility a::Config::idle"));
}

/// Each alias refers to the `Config` in its own module. A struct in another
/// build can have the same name as the alias.
#[test]
fn struct_bases_follow_alias_chains_and_generic_types() {
    let main = "mod a {\n    #[derive(Default)]\n    \
                pub(crate) struct Config { pub(crate) idle: u8 }\n    \
                #[cfg(unix)]\n    pub(crate) type Outer = Inner;\n    type Inner = Config;\n    \
                #[cfg(not(unix))]\n    #[derive(Default)]\n    \
                pub(crate) struct Outer { pub(crate) other: u8 }\n}\n\
                mod b {\n    #[derive(Default)]\n    pub(crate) struct Extra;\n    \
                #[derive(Default)]\n    pub(crate) struct Config<T> { pub(crate) value: T }\n    \
                pub(crate) type Made = Config<Extra>;\n}\n\
                fn main() {\n    let _ = a::Outer { ..Default::default() };\n    \
                let _: a::Config = Default::default();\n    \
                let _: b::Config<b::Extra> = b::Made { ..Default::default() };\n}\n";
    let dir = workspace(&[("app/src/main.rs", main)]);
    let (_, undecided) = findings(&dir, &[]);
    assert_eq!(
        undecided,
        set(&[
            "unnecessary-restricted-visibility a::Config::idle",
            "unnecessary-restricted-visibility b::Config::value",
        ])
    );
}

#[test]
fn an_alias_cycle_ends() {
    let main = "type A = B;\ntype B = A;\nfn update(x: A) -> A { A { ..x } }\nfn main() {}\n";
    let dir = workspace(&[("app/src/main.rs", main)]);
    assert_eq!(findings(&dir, &[]), (set(&[]), set(&[])));
}

/// The macro supplies the import of `Config`. Only the alias in the root
/// module has a struct update.
#[test]
fn an_alias_can_use_a_type_that_a_macro_imports() {
    let main = "mod a {\n    #[derive(Default)]\n    \
                pub(crate) struct Config { pub(crate) idle: u8 }\n}\n\
                mod b {\n    pub(crate) struct Other { pub(crate) lazy: u8 }\n    \
                pub(crate) type Made = Other;\n    \
                pub(crate) fn make() -> Made { Other { lazy: 1 } }\n}\n\
                macro_rules! bring { () => { use a::Config; }; }\nbring!();\n\
                type Made = Config;\n\
                fn main() {\n    let _: a::Config = Made { ..Default::default() };\n    \
                let _: b::Other = b::make();\n}\n";
    let dir = workspace(&[("app/src/main.rs", main)]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-restricted-visibility b::Other::lazy"])
    );
    assert_eq!(
        undecided,
        set(&["unnecessary-restricted-visibility a::Config::idle"])
    );
}

/// A doc example is code outside the crate, so a struct base in it needs each field to
/// be `pub`. `Point` is the control.
#[test]
fn a_struct_base_in_a_doc_example_uses_each_field() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "/// ```\n/// drop(mid::Direct { size: 1, ..Default::default() });\n/// ```\n\
             #[derive(Default)]\npub struct Direct { pub size: u8, pub idle: u8 }\n\
             /// ```\n/// use mid::Imported;\n\
             /// drop(Imported { name: 1, ..Default::default() });\n/// ```\n\
             #[derive(Default)]\npub struct Imported { pub name: u8, pub spare: u8 }\n\
             /// ```\n/// use mid::Point;\n/// let Point { x, .. } = Point::default();\n\
             /// assert_eq!(x, 0);\n/// ```\n\
             #[derive(Default)]\npub struct Point { pub x: u8, pub y: u8 }\n\
             pub fn run() -> u8 {\n    \
             let (a, b, c) = (Direct::default(), Imported::default(), Point::default());\n    \
             a.size + a.idle + b.name + b.spare + c.x + c.y\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["unnecessary-public Point::y"]));
}

/// A name under a `cfg` is not in each build, so it hides a glob import only under
/// the same `cfg`. The two files of `imp` are never in one build. `sys::plain` and
/// `sys::same` are hidden in each build.
#[test]
fn a_name_under_a_cfg_hides_no_glob_import_and_no_crate() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod sys {\n    pub(crate) mod net { pub(crate) fn dial() {} }\n    \
             pub(crate) mod port { pub(crate) fn open() {} }\n    pub(crate) fn has() {}\n    \
             pub(crate) fn ready() {}\n    pub(crate) fn same() {}\n    pub(crate) fn plain() {}\n}\n\
             mod other { pub(crate) mod port { pub(crate) fn open() {} } }\n\
             mod shim { pub(crate) mod base { pub(crate) fn go() {} } }\n\
             #[cfg(windows)]\nuse sys::*;\n#[cfg(not(windows))]\nmod net { pub(crate) fn dial() {} }\n\
             #[cfg(not(windows))]\nuse other::port;\n#[cfg(not(windows))]\nfn has() {}\n\
             #[cfg(windows)]\nfn same() {}\nfn plain() {}\n#[cfg(windows)]\nuse shim::base;\n\
             #[cfg(windows)]\n#[path = \"windows.rs\"]\nmod imp;\n\
             #[cfg(not(windows))]\n#[path = \"unix.rs\"]\nmod imp;\n\
             pub fn run() { net::dial(); port::open(); has(); same(); plain(); base::go(); imp::start(); }\n",
        ),
        (
            "mid/src/windows.rs",
            "use crate::sys::*;\npub(crate) fn start() { ready(); }\n",
        ),
        (
            "mid/src/unix.rs",
            "fn ready() {}\npub(crate) fn start() { ready(); }\n",
        ),
        ("base/src/lib.rs", "pub fn go() {}\npub fn idle() {}\n"),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public idle",
            "unnecessary-restricted-visibility sys::plain",
            "unnecessary-restricted-visibility sys::same",
        ])
    );
}

/// With no `$crate`, a name in the body of an exported macro is a name of the code
/// with the call. Here, `base` cannot see `mid` and `app`.
#[test]
fn a_name_in_an_exported_macro_counts_in_the_crates_with_the_call() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "mod util { pub(crate) fn local() {} pub(crate) fn other() {} }\n\
             fn main() { mid::call!(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub use base::call;\npub struct Wrap(pub u8);\n\
             impl Wrap { pub fn get(&self) {} }\npub struct Config { pub size: u8 }\n\
             pub fn answer() {}\npub fn idle() {}\n",
        ),
        (
            "base/src/lib.rs",
            "#[macro_export]\nmacro_rules! call {\n    () => {{\n        \
             mid::answer(); crate::util::local();\n        \
             let _ = mid::Config { size: 1 }; mid::Wrap(1).get()\n    }};\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public idle",
            "unnecessary-restricted-visibility util::other",
        ])
    );
}
