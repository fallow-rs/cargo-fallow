use super::extract::{Binding, ItemKind, Origin, RefKind, Vis, extract};
use crate::parse::Edition;

#[test]
fn only_the_local_alias_targets_the_workspace_library() -> std::io::Result<()> {
    use std::fs;

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        "[workspace]\nmembers = [\"app\", \"local\"]\nresolver = \"3\"\n\
         [patch.crates-io]\nshared = { path = \"outside\" }\n",
    )?;
    for (folder, package, version, table) in [
        ("local", "shared", "1.0.0", "[lib]\nname = \"local_lib\"\n"),
        ("outside", "shared", "1.1.0", ""),
        (
            "app",
            "app",
            "0.1.0",
            "[dependencies]\nshared = \"1\"\nmy-lib = { package = \"shared\", path = \"../local\" }\n",
        ),
    ] {
        let path = root.join(folder);
        fs::create_dir_all(path.join("src"))?;
        fs::write(path.join("src/lib.rs"), "")?;
        fs::write(
            path.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{package}\"\nversion = \"{version}\"\nedition = \"2024\"\n{table}"
            ),
        )?;
    }

    let (workspace, _) = crate::workspace::load_resolved(Some(&manifest), &["--offline".into()])
        .map_err(|error| std::io::Error::other(error.message))?;
    let graph = super::build(&workspace, &super::Production::default());
    let edges: Vec<_> = graph.crates[0]
        .externs
        .iter()
        .map(|ext| {
            (
                ext.name.as_str(),
                ext.target.map(|id| graph.crates[id].name.as_str()),
            )
        })
        .collect();
    assert_eq!(edges, [("my_lib", Some("local_lib")), ("shared", None)]);
    Ok(())
}

fn facts(source: &str) -> super::extract::FileFacts {
    let Ok(facts) = extract(source, Edition::Edition2021) else {
        panic!("the source parses");
    };
    facts
}

fn path_refs(facts: &super::extract::FileFacts) -> Vec<String> {
    facts
        .refs
        .iter()
        .filter_map(|reference| match &reference.kind {
            RefKind::Path { segments, .. } => Some(segments.join("::")),
            _ => None,
        })
        .collect()
}

#[test]
fn items_have_kind_visibility_parent_and_position() {
    let found = facts(
        "pub struct S {\n    pub(crate) a: u8,\n    b: u8,\n}\nimpl S {\n    pub fn new() -> Self { todo!() }\n}\n\
         pub(super) enum E { One(u8) }\nmod m { pub fn f() {} }\n",
    );
    let summary: Vec<(String, ItemKind, Vis, Option<usize>, u32)> = found
        .items
        .iter()
        .map(|item| {
            (
                item.name.clone(),
                item.kind,
                item.vis.clone(),
                item.parent,
                item.line,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("S".to_owned(), ItemKind::Struct, Vis::Public, None, 1),
            ("a".to_owned(), ItemKind::Field, Vis::Crate, Some(0), 2),
            ("b".to_owned(), ItemKind::Field, Vis::Private, Some(0), 3),
            (String::new(), ItemKind::Impl, Vis::Private, None, 5),
            ("new".to_owned(), ItemKind::Method, Vis::Public, Some(3), 6),
            ("E".to_owned(), ItemKind::Enum, Vis::Super, None, 8),
            ("One".to_owned(), ItemKind::Variant, Vis::Public, Some(5), 8),
            ("0".to_owned(), ItemKind::Field, Vis::Private, Some(6), 8),
            ("m".to_owned(), ItemKind::Module, Vis::Private, None, 9),
            ("f".to_owned(), ItemKind::Function, Vis::Public, None, 9),
        ]
    );
    assert_eq!(*found.items[9].inline, ["m"]);
}

#[test]
fn use_trees_become_flat_imports() {
    let found =
        facts("use a::{b::{self, c as d}, e::*, f as _};\npub use ::g::h;\nextern crate k as l;\n");
    let imports: Vec<(String, bool, Binding)> = found
        .uses
        .iter()
        .map(|import| {
            (
                import.path.join("::"),
                import.global,
                import.binding.clone(),
            )
        })
        .collect();
    assert_eq!(
        imports,
        [
            ("a::b".to_owned(), false, Binding::Name("b".to_owned())),
            ("a::b::c".to_owned(), false, Binding::Name("d".to_owned())),
            ("a::e".to_owned(), false, Binding::Glob),
            ("a::f".to_owned(), false, Binding::Underscore),
            ("g::h".to_owned(), true, Binding::Name("h".to_owned())),
            ("k".to_owned(), true, Binding::Name("l".to_owned())),
        ]
    );
    let reexport = found.uses[4].item.map(|index| found.items[index].kind);
    assert_eq!(reexport, Some(ItemKind::Use));
}

#[test]
fn self_in_an_impl_becomes_the_self_type() {
    let found = facts("impl a::T { fn f() { Self::g(); } }\n");
    assert!(path_refs(&found).contains(&"a::T::g".to_owned()));
}

#[test]
fn references_carry_their_owner_and_origin() {
    let found = facts(
        "fn f(x: Input) -> Output { helper(); x.call(); x.field; make!(inner::path, name); Output }\n",
    );
    let owner = found
        .refs
        .iter()
        .map(|reference| reference.owner)
        .collect::<Vec<_>>();
    assert!(owner.iter().all(|owner| *owner == Some(0)));
    let kinds: Vec<(&RefKind, Origin)> = found
        .refs
        .iter()
        .map(|reference| (&reference.kind, reference.origin))
        .collect();
    let path = |text: &str| RefKind::Path {
        segments: text.split("::").map(str::to_owned).collect(),
        global: false,
    };
    assert!(kinds.contains(&(&path("Input"), Origin::Signature)));
    assert!(kinds.contains(&(&path("Output"), Origin::Signature)));
    assert!(kinds.contains(&(&path("helper"), Origin::Body)));
    assert!(kinds.contains(&(&RefKind::Method("call".to_owned()), Origin::Body)));
    assert!(kinds.contains(&(&RefKind::Field("field".to_owned()), Origin::Body)));
    assert!(kinds.contains(&(&RefKind::Macro("make".to_owned()), Origin::Macro)));
    assert!(kinds.contains(&(&path("inner::path"), Origin::Macro)));
    assert!(kinds.contains(&(&path("name"), Origin::Macro)));
}

#[test]
fn doc_code_and_test_code_are_marked() {
    let found = facts(
        "/// ```\n/// use krate::Thing;\n/// ```\npub fn f() {}\n#[cfg(test)]\nmod tests { pub fn t() {} }\n\
         #[test]\nfn check() {}\n",
    );
    let doc: Vec<String> = found
        .refs
        .iter()
        .filter(|reference| reference.origin == Origin::Doc)
        .filter_map(|reference| match &reference.kind {
            RefKind::Path { segments, .. } => Some(segments.join("::")),
            _ => None,
        })
        .collect();
    assert_eq!(doc, ["krate::Thing"]);
    let tests: Vec<(&str, bool, bool)> = found
        .items
        .iter()
        .map(|item| (item.name.as_str(), item.test_only, item.flags.test_fn))
        .collect();
    assert_eq!(
        tests,
        [
            ("f", false, false),
            ("tests", true, false),
            ("t", true, false),
            ("check", true, true)
        ]
    );
}

#[test]
fn local_items_in_a_body_are_not_items() {
    let found = facts("fn outer() { struct Local; fn inner() {} use x::y; }\n");
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.uses.len(), 1);
}

#[test]
fn attribute_path_with_a_crate_prefix_is_a_reference() {
    let found = facts(
        "#[tokio::main]\nasync fn main() {}\n#[rustfmt::skip]\n#[cfg(test)]\n#[allow(dead_code)]\nfn f() {}\n",
    );
    let attrs: Vec<String> = found
        .refs
        .iter()
        .filter(|reference| reference.origin == Origin::Attr)
        .filter_map(|reference| match &reference.kind {
            RefKind::Path { segments, .. } => Some(segments.join("::")),
            _ => None,
        })
        .collect();
    assert!(attrs.contains(&"tokio::main".to_owned()), "{attrs:?}");
    for builtin in ["rustfmt::skip", "cfg", "allow"] {
        assert!(!attrs.contains(&builtin.to_owned()), "{attrs:?}");
    }
}

#[test]
fn derive_path_inside_cfg_attr_is_a_reference() {
    let found =
        facts("#[cfg_attr(feature = \"x\", derive(arbitrary::Arbitrary))]\npub struct S;\n");
    assert!(
        path_refs(&found).contains(&"arbitrary::Arbitrary".to_owned()),
        "{:?}",
        path_refs(&found)
    );
}

#[test]
fn bare_ident_pattern_is_a_pattern_ref_and_bindings_are_not() {
    let found = facts(
        "fn f(b: u8, s: S) -> u8 {\n\
             let S { a, b: OP_FIELD } = s;\n\
             match b {\n\
                 OP_ADD => 1,\n\
                 mut OP_MUT => 2,\n\
                 ref OP_REF => 3,\n\
                 OP_AT @ 9 => 4,\n\
                 _ => a,\n\
             }\n\
         }\n",
    );
    let patterns: Vec<String> = found
        .refs
        .iter()
        .filter(|reference| reference.origin == Origin::Pattern)
        .filter_map(|reference| match &reference.kind {
            RefKind::Path { segments, .. } => Some(segments.join("::")),
            _ => None,
        })
        .collect();
    assert!(patterns.contains(&"OP_ADD".to_owned()), "{patterns:?}");
    assert!(patterns.contains(&"OP_FIELD".to_owned()), "{patterns:?}");
    for binding in ["OP_MUT", "OP_REF", "OP_AT", "a"] {
        assert!(!patterns.contains(&binding.to_owned()), "{patterns:?}");
    }
}

#[test]
fn edition_2015_block_extern_crate_does_not_resolve_to_local_module() -> std::io::Result<()> {
    use std::fs;

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let manifest = root.join("Cargo.toml");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        &manifest,
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2015\"\npublish = false\n",
    )?;
    fs::write(
        root.join("src/lib.rs"),
        "mod core {}\n\
         pub fn f() {\n\
             extern crate core as real;\n\
             use ::core as local;\n\
         }\n",
    )?;

    let (workspace, _) = crate::workspace::load_resolved(Some(&manifest), &["--offline".into()])
        .map_err(|error| std::io::Error::other(error.message))?;
    let graph = super::build(&workspace, &super::Production::default());
    let resolver = super::resolve::Resolver::new(&graph);

    let extern_idx = graph
        .imports
        .iter()
        .position(|import| import.binding == Binding::Name("real".to_owned()))
        .ok_or_else(|| std::io::Error::other("missing extern crate import"))?;
    let extern_res = resolver.resolve_import(extern_idx);
    assert!(extern_res.outside, "{extern_res:?}");
    assert!(extern_res.items.is_empty(), "{extern_res:?}");

    let local_idx = graph
        .imports
        .iter()
        .position(|import| import.binding == Binding::Name("local".to_owned()))
        .ok_or_else(|| std::io::Error::other("missing local use import"))?;
    let local_res = resolver.resolve_import(local_idx);
    assert!(!local_res.outside, "{local_res:?}");
    assert_eq!(local_res.items.len(), 1, "{local_res:?}");
    Ok(())
}
