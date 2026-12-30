//! Black-box tests of the finding ids: an edit that does not change the code of
//! a finding does not change its id.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;

/// Runs `args` on a crate with this library and returns the JSON document.
fn run(manifest: &str, source: &str, args: &[&str]) -> Value {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    write(dir.path(), "Cargo.toml", manifest);
    write(dir.path(), "src/lib.rs", source);
    run_in(dir.path(), args)
}

fn run_in(root: &Path, args: &[&str]) -> Value {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .args(args)
        .args(["--report-only", "--quiet", "--offline"])
        .current_dir(root)
        .output()
        .expect("the binary starts");
    serde_json::from_slice(&output.stdout).expect("stdout is a JSON document")
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn manifest(rest: &str) -> String {
    format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n{rest}"
    )
}

/// The id of each finding, by the last word in the source line of the finding
/// that has the form `/*word*/`.
fn ids(rest: &str, source: &str, args: &[&str]) -> BTreeMap<String, String> {
    let report = run(
        &manifest(rest),
        source,
        &[args, &["--format", "codeclimate"]].concat(),
    );
    let findings = report.as_array().expect("findings");
    let ids: BTreeMap<String, String> = findings
        .iter()
        .map(|finding| {
            let line = finding["location"]["lines"]["begin"]
                .as_u64()
                .expect("a line");
            let mut lines = source.lines().zip(1..);
            let text = lines.find(|(_, number)| *number == line).expect("the line");
            let name = text.0.rsplit("/*").next().expect("a name");
            let name = name.split("*/").next().expect("a name");
            let id = finding["fingerprint"].as_str().expect("an id");
            (name.to_owned(), id.to_owned())
        })
        .collect();
    assert_eq!(ids.len(), findings.len(), "{report:#}");
    ids
}

/// Checks that each finding of `old` has the same id in `new`, and that the
/// findings that only `new` has are `added`, with ids of their own.
fn assert_kept(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>, added: &[&str]) {
    for (name, id) in old {
        assert_eq!(new.get(name), Some(id), "{name}: {old:?} {new:?}");
    }
    let more: Vec<&str> = new
        .keys()
        .map(String::as_str)
        .filter(|name| !old.contains_key(*name))
        .collect();
    assert_eq!(more, added);
    let unique: std::collections::BTreeSet<&String> = new.values().collect();
    assert_eq!(unique.len(), new.len(), "{new:?}");
}

const PRINTS: &str = "[[workspace.metadata.fallow.boundaries.sources]]\nrule = \"no-print\"\npaths = [\"src\"]\ndeny = [\"println!\", \".unwrap()\", \"std::thread::spawn\"]\nallow = [{ path = \"src/lib.rs\", max = 0 }]\n";

const MAIN: &str = "pub struct Unix;\nimpl Unix {\n    pub fn show(a: Option<u8>, b: Option<u8>) {\n        println!(\"{}\", 1); /*print*/\n        a.unwrap(); /*a*/\n        b.unwrap(); /*b*/\n        std::thread::spawn(|| { 1 }); /*spawn*/\n    }\n}\n";

#[test]
fn a_new_call_or_a_new_format_keeps_the_id_of_a_boundary_violation() {
    let args = ["architecture"];
    let old = ids(PRINTS, MAIN, &args);
    assert_eq!(old.len(), 4);
    // Another function above, and another call above in the same function.
    let first = "pub fn first() {\n    println!(\"{}\", 1); /*first*/\n}\n";
    let above = format!("{first}{MAIN}");
    assert_kept(&old, &ids(PRINTS, &above, &args), &["first"]);
    let inside = MAIN.replacen(
        "        println!",
        "        println!(\"new\"); /*new*/\n        println!",
        1,
    );
    assert_kept(&old, &ids(PRINTS, &inside, &args), &["new"]);
    // The functions change places.
    let below = format!("{MAIN}{first}");
    assert_kept(
        &ids(PRINTS, &above, &args),
        &ids(PRINTS, &below, &args),
        &[],
    );
    // A new format, and an edit in the body of a closure.
    let format = MAIN
        .replace("impl Unix {", "// Note.\nimpl\n    Unix\n{")
        .replace(
            "println!(\"{}\", 1);",
            "println!( /*print*/\n\"{}\",\n1,\n);",
        )
        .replace("; /*print*/", ";")
        .replace("|| { 1 }", "|| 1 + 1");
    assert_kept(&old, &ids(PRINTS, &format, &args), &[]);
    // Two calls that nothing tells apart have two ids, and a third one changes
    // neither of them.
    let twice = |count| {
        let calls: Vec<String> = (0..count)
            .map(|index| format!("println!(\"x\"); /*{index}*/"))
            .collect();
        let source = format!("pub fn show() {{\n{}\n}}\n", calls.join("\n"));
        ids(PRINTS, &source, &args)
    };
    assert_kept(&twice(2), &twice(3), &["2"]);
}

/// A script posts only the comments with a new fingerprint, so the comment on an
/// old call must keep its fingerprint.
#[test]
fn a_review_comment_on_an_old_call_keeps_its_fingerprint() {
    let fingerprints = |source: &str| -> Vec<String> {
        let args = ["architecture", "--format", "review-github"];
        let review = run(&manifest(PRINTS), source, &args);
        let comments = review["comments"].as_array().expect("comments");
        comments
            .iter()
            .filter_map(|comment| comment["fingerprint"].as_str().map(str::to_owned))
            .collect()
    };
    let main = "pub fn main() {\n    println!(\"x\");\n}\n";
    let old = fingerprints(main);
    let new = fingerprints(&format!(
        "pub fn first() {{\n    println!(\"x\");\n}}\n{main}"
    ));
    assert_eq!((old.len(), new.len()), (1, 2));
    assert_ne!(new[0], old[0]);
    assert_eq!(new[1], old[0]);
}

/// Two functions can have one name in two builds or in two `impl` blocks.
#[test]
fn a_new_function_with_the_same_name_keeps_the_id_of_a_complex_function() {
    let rest = "[workspace.metadata.fallow.health]\nmax-cyclomatic = 1\nmax-cognitive = 1\n";
    let function = |attribute: &str, name: &str| {
        format!(
            "{attribute}\npub fn pick(a: u8) -> u8 {{ /*{name}*/\n    if a > 1 {{ 1 }} else if a > 0 {{ 2 }} else {{ 3 }}\n}}\n"
        )
    };
    let args = ["health", "--only-rules", "complexity"];
    let unix = function("#[cfg(unix)]", "unix");
    let windows = function("#[cfg(windows)]", "windows");
    let old = ids(rest, &unix, &args);
    assert_eq!(old.len(), 1);
    assert_kept(
        &old,
        &ids(rest, &format!("{windows}{unix}"), &args),
        &["windows"],
    );
}

#[test]
fn a_line_above_keeps_the_ids_of_clones_and_stale_suppressions() {
    let rest = "[workspace.metadata.fallow.duplication]\nmin-tokens = 20\nmin-lines = 3\n";
    let body = "    let mut total = 0;\n    for item in list {\n        total += item * 2;\n    }\n    total.min(100).max(3) + 7\n}\n";
    let copy = |name: &str| format!("pub fn {name}(list: &[u32]) -> u32 {{ /*{name}*/\n{body}");
    let marker = "// fallow-ignore-next-line code-duplication /*marker*/\npub struct Unit;\n";
    let source = format!("{}{}{marker}", copy("one"), copy("two"));
    let args = ["duplication"];
    let old = ids(rest, &source, &args);
    assert_eq!(old.len(), 3, "{old:?}");
    let above = "// fallow-ignore-next-line code-duplication /*new*/\npub struct Other;\n";
    assert_kept(
        &old,
        &ids(rest, &format!("{above}{source}"), &args),
        &["new"],
    );
}

/// An entry with an id that no run gives is stale, also for a boundary rule.
#[test]
fn a_baseline_entry_of_a_boundary_violation_that_is_gone_is_stale() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    write(dir.path(), "Cargo.toml", &manifest(PRINTS));
    write(dir.path(), "src/lib.rs", MAIN);
    let args = |flag| ["architecture", flag, "base.json", "--format", "json"];
    run_in(dir.path(), &args("--save-baseline"));
    let stale = || {
        let report = run_in(dir.path(), &args("--baseline"));
        let entries = report["baseline"]["stale"].as_array().map(Vec::len);
        (report["total_issues"].as_u64(), entries)
    };
    assert_eq!(stale(), (Some(0), Some(0)));
    let without = MAIN.replace("a.unwrap()", "let _ = a");
    write(dir.path(), "src/lib.rs", &without);
    assert_eq!(stale(), (Some(0), Some(1)));
}

/// The rule and the id of each finding, without a stale suppression comment of
/// another check.
fn rule_ids(rest: &str, source: &str, args: &[&str]) -> Vec<(String, String)> {
    let args = [args, &["--format", "codeclimate"]].concat();
    let report = run(&manifest(rest), source, &args);
    let text = |finding: &Value, key: &str| finding[key].as_str().expect("a text").to_owned();
    let findings = report.as_array().expect("findings").iter();
    findings
        .map(|finding| (text(finding, "check_name"), text(finding, "fingerprint")))
        .collect()
}

const ARCHITECTURE: &[&str] = &["architecture"];
const COMPLEXITY: &[&str] = &["health", "--only-rules", "complexity"];
const COVERAGE: &[&str] = &["health", "--only-rules", "coverage-gaps", "--coverage-gaps"];
const DUPLICATION: &[&str] = &["duplication"];
const FLAGS: &[&str] = &["flags"];
const SECURITY: &[&str] = &["security", "--candidates"];
const INTEGRITY: &[&str] = &["--only-analyses", "test-integrity", "--preview"];
const LIMITS: &str = "[workspace.metadata.fallow.health]\nmax-cyclomatic = 1\nmax-cognitive = 1\n";
const CLONES: &str = "[workspace.metadata.fallow.duplication]\nmin-tokens = 20\nmin-lines = 3\n";
const DISCARD: &str = "struct S { n: u8 }\nfn f(x: S, _: &str) -> u8 { x.n }\n#[test]\nfn check() {\n    let _ = f(S { n: 1 }, \"ABC\");\n    assert!(true);\n}\n";

/// An edit that changes what a finding is about gives another id, so a baseline
/// does not hide the new finding.
#[test]
fn another_finding_has_another_id() {
    let mut wrong = Vec::new();
    for (name, args, rest, source, from, to) in [
        (
            "the arguments of a macro in braces",
            ARCHITECTURE,
            PRINTS,
            "pub fn a() { println! { \"old\" }; }\n",
            "old",
            "new",
        ),
        (
            "a field of an argument",
            INTEGRITY,
            "",
            DISCARD,
            "n: 1",
            "n: 2",
        ),
        (
            "the type arguments of an `impl`",
            COVERAGE,
            "",
            "pub fn used() {}\n#[test]\nfn works() { used() }\npub struct S<T>(T);\nimpl S<u8> { pub fn f() {} }\n",
            "S<u8>",
            "S<u16>",
        ),
        (
            "a `cfg` in a `cfg_attr`",
            ARCHITECTURE,
            PRINTS,
            "#[cfg_attr(all(), cfg(unix))]\npub fn a() { println!(\"x\"); }\n",
            "unix",
            "windows",
        ),
        (
            "the name of a closure",
            ARCHITECTURE,
            PRINTS,
            "pub fn a() { let left = || println!(\"x\"); left(); }\n",
            "left",
            "right",
        ),
        (
            "the read of a variable",
            FLAGS,
            "",
            "pub fn a() -> bool { std::env::var(\"DEMO_ENABLE_X\").is_ok() }\n",
            "std::env::var(\"DEMO_ENABLE_X\").is_ok()",
            "option_env!(\"DEMO_ENABLE_X\").is_some()",
        ),
    ] {
        let old = rule_ids(rest, source, args);
        let new = rule_ids(rest, &source.replace(from, to), args);
        assert_eq!((old.len(), new.len()), (1, 1), "{name}: {old:?} {new:?}");
        if old == new {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// An edit of a comment, of the format, of a neighbor or of a text that can be
/// secret does not change an id.
#[test]
fn an_edit_that_is_not_about_the_finding_keeps_its_id() {
    let body = "    let mut total = 0;\n    for item in list {\n        total += item * 2;\n    }\n    total.min(100).max(3) + 7\n}\n";
    let clones = format!(
        "pub fn extra() {{}} pub fn one(list: &[u32]) -> u32 {{\n{body}pub fn two(list: &[u32]) -> u32 {{\n{body}"
    );
    let method = "pub struct S<T>(T);\nimpl S< u8 > { pub fn f(a: u8) -> u8 { if a > 1 { 1 } else if a > 0 { 2 } else { 3 } } }\n";
    // Two parts, so that no scanner takes the text for a real secret.
    let random = ["q8Zr2", "Lw7Xk", "9Vb4N", "t6Pd1"].concat();
    let secret = format!(
        "pub fn login() {{\n    let api_secret = \"{random}\";\n    let _ = api_secret;\n}}\n"
    );
    let mut wrong = Vec::new();
    for (name, args, rest, source, from, to) in [
        (
            "a comment in a condition",
            ARCHITECTURE,
            PRINTS,
            "#[cfg(unix)]\npub fn a() { println!(\"x\"); }\n",
            "unix",
            "/* linux */ unix,",
        ),
        (
            "a comment in the condition of an export",
            COVERAGE,
            "",
            "pub fn used() {}\n#[test]\nfn works() { used() }\n#[cfg(unix)]\npub fn f() {}\n",
            "unix",
            "/* linux */ unix",
        ),
        (
            "a comment before the code under a suppression",
            DUPLICATION,
            "",
            "// fallow-ignore-next-line code-duplication\npub fn a() {}\n",
            "pub fn",
            "/* simple */ pub fn",
        ),
        (
            "spaces in the type of an `impl`",
            COMPLEXITY,
            LIMITS,
            method,
            "S< u8 >",
            "S<u8>",
        ),
        (
            "the name of the function before a clone",
            DUPLICATION,
            CLONES,
            &clones,
            "extra",
            "different",
        ),
        (
            "an attribute that the feature applies",
            FLAGS,
            "",
            "#[cfg_attr(feature = \"missing\", my_attr(password = \"ABC\"))]\npub fn f() {}\n",
            "ABC",
            "XYZ",
        ),
        (
            "a text in a discarded expression",
            INTEGRITY,
            "",
            DISCARD,
            "ABC",
            "XYZ",
        ),
        (
            "a text in the code under a suppression",
            DUPLICATION,
            "",
            "pub fn a() {\n    // fallow-ignore-next-line code-duplication\n    login(\"ABC\");\n}\nfn login(_: &str) {}\n",
            "ABC",
            "XYZ",
        ),
        ("a secret", SECURITY, "", &secret, "q8Zr2", "q9Zr2"),
    ] {
        let old = rule_ids(rest, source, args);
        let new = rule_ids(rest, &source.replace(from, to), args);
        assert!(!old.is_empty(), "{name}");
        if old != new {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Two rules can deny one call. A rule does not change the ids of another rule,
/// and each rule tells its calls apart.
#[test]
fn each_rule_on_one_call_has_the_id_of_the_call() {
    let both = format!("{PRINTS}\n{}", PRINTS.replace("no-print", "second"));
    let only = PRINTS.replace("no-print", "second");
    let second = |rest: &str, source: &str| -> Vec<String> {
        let ids = rule_ids(rest, source, ARCHITECTURE).into_iter();
        ids.filter(|(rule, _)| rule == "fallow/second")
            .map(|(_, id)| id)
            .collect()
    };
    let old = "pub fn a() { println!(\"old\"); }\n";
    let new = "pub fn b() { println!(\"new\"); }\n";
    let id = second(&both, old);
    assert_eq!(id.len(), 1);
    assert_eq!(id, second(&only, old));
    assert_ne!(id, second(&both, new));
}

/// A run that does not look for the findings of a rule cannot tell that they
/// are gone.
#[test]
fn a_boundary_rule_that_is_off_has_no_stale_baseline_entry() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    write(dir.path(), "Cargo.toml", &manifest(PRINTS));
    write(dir.path(), "src/lib.rs", MAIN);
    let args = |flag| ["architecture", flag, "base.json", "--format", "json"];
    run_in(dir.path(), &args("--save-baseline"));
    for name in ["no-print", "source-pattern", "boundaries"] {
        let rest = format!("{PRINTS}\n[workspace.metadata.fallow.rules]\n{name} = \"off\"\n");
        write(dir.path(), "Cargo.toml", &manifest(&rest));
        let report = run_in(dir.path(), &args("--baseline"));
        assert_eq!(report["baseline"]["stale"], serde_json::json!([]), "{name}");
    }
}

const DEAD: &[&str] = &["dead-code", "--only-rules", "visibility"];

/// Runs the visibility rules with the saved baseline and returns the lines of the
/// findings and the number of stale entries.
fn after_baseline(root: &Path) -> (Vec<u64>, Option<usize>) {
    let args = ["--baseline", "base.json", "--format", "json"];
    let report = run_in(root, &[DEAD, &args].concat());
    let findings = report["findings"].as_array().expect("findings").iter();
    let lines = findings.map(|finding| finding["location"]["line"].as_u64().expect("a line"));
    let stale = report["baseline"]["stale"].as_array().map(Vec::len);
    (lines.collect(), stale)
}

/// Two items with opposite conditions have one path. In a shared file, each crate
/// has a copy of both.
#[test]
fn a_baseline_does_not_hide_a_new_item_with_the_path_of_an_old_one() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    let shared = "#[cfg(unix)]\npub(crate) fn inner() {}\npub(crate) fn outer() { inner() }\n";
    let test = "mod common;\n#[test]\nfn t() { common::outer(); }\n";
    write(root, "Cargo.toml", &manifest(""));
    write(root, "src/lib.rs", "");
    write(root, "tests/a.rs", test);
    write(root, "tests/b.rs", test);
    write(root, "tests/common/mod.rs", shared);
    let save = ["--save-baseline", "base.json", "--format", "json"];
    let report = run_in(root, &[DEAD, &save].concat());
    assert_eq!(report["total_issues"], 1, "{report:#}");
    assert_eq!(after_baseline(root), (vec![], Some(0)));

    let both = format!("{shared}#[cfg(not(unix))]\npub(crate) fn inner() {{}}\n");
    write(root, "tests/common/mod.rs", &both);
    assert_eq!(after_baseline(root), (vec![5], Some(0)));

    // A comment that hides the first item does not give its id to the second one.
    let hidden = both.replace(
        "#[cfg(unix)]\n",
        "#[cfg(unix)]\n// fallow-ignore-next-line visibility\n",
    );
    write(root, "tests/common/mod.rs", &hidden);
    assert_eq!(after_baseline(root).0, [6]);

    write(root, "tests/common/mod.rs", &both);
    run_in(root, &[DEAD, &save].concat());
    assert_eq!(after_baseline(root), (vec![], Some(0)));
}

/// A new file can come before the old one in the order of the names.
#[test]
fn a_baseline_does_not_hide_a_new_item_in_another_file_of_the_module() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    let shared = "pub(crate) fn inner() {}\npub(crate) fn outer() { inner() }\n";
    let test = "#[cfg(unix)]\nmod common;\n#[test]\nfn t() { common::outer(); }\n";
    write(root, "Cargo.toml", &manifest(""));
    write(root, "src/lib.rs", "");
    write(root, "tests/a.rs", test);
    write(root, "tests/b.rs", test);
    write(root, "tests/common/mod.rs", shared);
    let save = ["--save-baseline", "base.json", "--format", "json"];
    run_in(root, &[DEAD, &save].concat());
    let other = "#[cfg(not(unix))]\n#[path = \"common/alt.rs\"]\nmod common;\n";
    write(root, "tests/a.rs", &format!("{test}{other}"));
    write(root, "tests/common/alt.rs", shared);
    let load = ["--baseline", "base.json", "--format", "json"];
    let report = run_in(root, &[DEAD, &load].concat());
    let path = &report["findings"][0]["location"]["path"];
    assert_eq!(path, "tests/common/alt.rs", "{report:#}");
    assert_eq!(after_baseline(root), (vec![1], Some(0)));
}

/// An item of a trait `impl` has no finding, so it has no part in the id.
#[test]
fn a_trait_impl_above_an_item_with_its_name_keeps_the_id() {
    let own = "struct Foo;\nimpl Foo { pub(crate) /*own*/ fn default() -> Self { Self } }\npub /*go*/ fn go() { let _ = Foo::default(); }\n";
    let of_trait = "impl Default for Foo { fn default() -> Self { Self } }\n";
    let old = ids("", &format!("{own}{of_trait}"), DEAD);
    assert_eq!(old.len(), 2, "{old:?}");
    assert_eq!(old, ids("", &format!("{of_trait}{own}"), DEAD));
}

/// The crates of two packages can have one name.
#[test]
fn a_baseline_does_not_hide_an_item_of_another_package() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    let test = "mod m {\n    pub(crate) fn inner() {}\n    pub(crate) fn outer() { inner() }\n}\n#[test]\nfn t() { m::outer(); }\n";
    write(
        root,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"one\", \"two\"]\n",
    );
    for name in ["one", "two"] {
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n"
        );
        write(root, &format!("{name}/Cargo.toml"), &manifest);
        write(root, &format!("{name}/src/lib.rs"), "");
    }
    write(root, "two/tests/it.rs", test);
    let save = ["--save-baseline", "base.json", "--format", "json"];
    let report = run_in(root, &[DEAD, &save].concat());
    assert_eq!(report["total_issues"], 1, "{report:#}");
    // The new package is first in the graph.
    write(root, "one/tests/it.rs", test);
    let report = run_in(
        root,
        &[DEAD, &["--baseline", "base.json", "--format", "json"]].concat(),
    );
    assert_eq!(
        report["findings"][0]["location"]["path"], "one/tests/it.rs",
        "{report:#}"
    );
    assert_eq!(after_baseline(root), (vec![2], Some(0)));
}
