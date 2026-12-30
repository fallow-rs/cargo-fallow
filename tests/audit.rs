//! Black-box tests of `cargo fallow audit`: the introduced and the inherited
//! findings, the gate, the review brief, the formats and the base ref.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

/// Runs git with no variable of a hook that calls the test.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "change"]);
}

fn manifest(name: &str, rest: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n{rest}"
    )
}

const ENGINE: &str = "pub fn used() -> u32 {\n    1\n}\n\npub fn old_dead() -> u32 {\n    2\n}\n";
const APP: &str = "fn main() {\n    let _ = engine::used();\n}\n";

/// A workspace on the branch `feature`, one commit after `main`. `engine` has
/// one inherited error finding: `old_dead` has no use.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"engine\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        &manifest(
            "app",
            "\n[dependencies]\nengine = { path = \"../engine\" }\n",
        ),
    );
    write(root, "app/src/main.rs", APP);
    write(root, "engine/Cargo.toml", &manifest("engine", ""));
    write(root, "engine/src/lib.rs", ENGINE);
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    dir
}

fn audit(root: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["fallow", "audit", "--offline", "--quiet"])
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("FALLOW_AUDIT_BASE")
        .output()
        .expect("run the binary")
}

/// The JSON document and the exit code of a run.
fn json(root: &Path, args: &[&str]) -> (Value, Option<i32>) {
    let output = audit(root, &[args, &["--format", "json"]].concat());
    let document = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{args:?}: not JSON: {err}: {output:?}"));
    (document, output.status.code())
}

/// The `(path, introduced)` pair of each finding with this rule.
fn marks(document: &Value, rule: &str) -> Vec<(String, Value)> {
    document["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["rule"] == rule)
        .map(|finding| {
            (
                finding["message"].as_str().unwrap_or_default().to_owned(),
                finding["introduced"].clone(),
            )
        })
        .collect()
}

/// Adds an unused item above the inherited one, so its line changes.
fn add_dead_item(root: &Path) {
    let text = format!("pub fn new_dead() -> u32 {{\n    3\n}}\n\n{ENGINE}");
    write(root, "engine/src/lib.rs", &text);
}

#[test]
fn an_introduced_error_fails_and_an_inherited_error_passes() {
    let dir = repo();
    let root = dir.path();
    // The change moves the inherited finding to another line.
    write(
        root,
        "engine/src/lib.rs",
        &format!("// A note.\n\n{ENGINE}"),
    );
    commit(root);
    let (report, code) = json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["verdict"], "pass");
    let found = marks(&report, "dead-public");
    assert_eq!(found.len(), 1, "{report:#}");
    assert_eq!(found[0].1, false);
    assert_eq!(report["attribution"]["dead_code_inherited"], 1);

    // `--gate all` counts the same finding, and compares with no base.
    let (report, code) = json(root, &["--base", "main", "--gate", "all"]);
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["verdict"], "fail");
    assert_eq!(marks(&report, "dead-public")[0].1, Value::Null);

    // An uncommitted edit counts too.
    add_dead_item(root);
    let (report, code) = json(root, &["--base", "main"]);
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["verdict"], "fail");
    assert_eq!(report["gate_outcomes"]["audit-verdict"]["status"], "fail");
    for (message, introduced) in marks(&report, "dead-public") {
        assert_eq!(introduced, message.contains("new_dead"), "{report:#}");
    }
    let (report, code) = json(root, &["--base", "main", "--report-only"]);
    assert_eq!(code, Some(0));
    assert_eq!(report["verdict"], "fail", "{report:#}");
}

#[test]
fn an_item_that_the_change_makes_unused_counts_in_an_unchanged_file() {
    let dir = repo();
    let root = dir.path();
    write(root, "app/src/main.rs", "fn main() {}\n");
    commit(root);
    let (report, code) = json(root, &["--base", "main"]);
    assert_eq!(code, Some(1), "{report:#}");
    let items = marks(&report, "dead-public");
    assert_eq!(
        items.len(),
        1,
        "the inherited item is out of scope: {report:#}"
    );
    assert!(items[0].0.contains("used"), "{report:#}");
    assert_eq!(items[0].1, true);
    // The change also makes the dependency unused.
    assert_eq!(marks(&report, "unused-dependency")[0].1, true, "{report:#}");
}

#[test]
fn a_renamed_file_keeps_its_inherited_findings() {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        "engine/src/orphan.rs",
        "pub fn lost() -> u32 {\n    7\n}\n",
    );
    git(root, &["checkout", "-q", "main"]);
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    fs::rename(
        root.join("engine/src/orphan.rs"),
        root.join("engine/src/moved.rs"),
    )
    .expect("rename a file");
    // The verdict is the same before and after `git add`.
    for _ in 0..2 {
        let (report, code) = json(root, &["--base", "main"]);
        assert_eq!(marks(&report, "unused-file")[0].1, false, "{report:#}");
        assert_eq!(code, Some(0));
        git(root, &["add", "-A"]);
    }
    let (brief, _) = json(root, &["--base", "main", "--brief"]);
    assert_eq!(brief["triage"]["files"], 1, "{brief:#}");
}

/// The line and the mark of each violation of the rule `no-print`, after a
/// change of a file from `old` to `new`. `message` is a line of the rule.
fn prints(message: &str, old: (&str, &str), new: (&str, &str)) -> Vec<(u64, bool)> {
    let dir = repo();
    let root = dir.path();
    git(root, &["checkout", "-q", "main"]);
    // With `allow`, the check reports each violation of the file.
    let deny = if message.contains("deny") {
        ""
    } else {
        "deny = [\"println!\", \"eprintln!\"]\n"
    };
    let config = |path: &str| {
        let text = format!(
            "[workspace]\nmembers = [\"app\", \"engine\"]\nresolver = \"3\"\n\n\
             [[workspace.metadata.fallow.boundaries.sources]]\nrule = \"no-print\"\n\
             paths = [\"engine\"]\n{deny}{message}\n\
             allow = [{{ path = \"{path}\", max = 0 }}]\n"
        );
        write(root, "Cargo.toml", &text);
    };
    config(old.0);
    write(root, old.0, old.1);
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    fs::remove_file(root.join(old.0)).expect("remove the old file");
    write(root, new.0, new.1);
    config(new.0);
    let (report, code) = json(root, &["--base", "main", "--only-analyses", "architecture"]);
    let found: Vec<(u64, bool)> = report["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|finding| {
            (
                finding["location"]["line"].as_u64().expect("a line"),
                finding["introduced"].as_bool().expect("a mark"),
            )
        })
        .collect();
    let fails = found.iter().any(|(_, introduced)| *introduced);
    assert_eq!(code, Some(i32::from(fails)), "{report:#}");
    found
}

#[test]
fn one_base_violation_makes_one_violation_inherited() {
    const FILE: &str = "engine/src/print.rs";
    const MESSAGE: &str = "message = \"Use the log.\"";
    let old = "pub fn show() {\n    println!(\"old\");\n}\n";
    let twice = "pub fn show() {\n    println!(\"new\");\n    println!(\"old\");\n}\n";
    assert_eq!(
        prints(MESSAGE, (FILE, old), (FILE, twice)),
        [(2, true), (3, false)]
    );
    // The default message has the place of the call among the calls.
    assert_eq!(
        prints("", (FILE, old), (FILE, twice)),
        [(2, true), (3, false)]
    );
    // A new call with the text of the old one is still the new call.
    let old_line = "    println!(\"old\");\n";
    let show = format!("pub fn first() {{\n}}\npub fn show() {{\n{old_line}}}\n");
    let equal = show.replacen("{\n", &format!("{{\n{old_line}"), 1);
    assert_eq!(
        prints(MESSAGE, (FILE, &show), (FILE, &equal)),
        [(2, true), (5, false)]
    );
    let moved = "engine/src/moved.rs";
    assert_eq!(
        prints(MESSAGE, (FILE, old), (moved, twice)),
        [(2, true), (3, false)]
    );
    // Two violations on one line have one id.
    let line = "pub fn show() {\n    println!(\"old\"); println!(\"new\");\n}\n";
    assert_eq!(
        prints(MESSAGE, (FILE, old), (FILE, line)),
        [(2, false), (2, true)]
    );
    let line = "pub fn show() {\n    println!(\"new\"); println!(\"old\");\n}\n";
    assert_eq!(
        prints(MESSAGE, (FILE, old), (FILE, line)),
        [(2, true), (2, false)]
    );
    // The receiver tells which call is the old one.
    let deny = "message = \"Use the log.\"\ndeny = [\".unwrap()\"]";
    let one = "pub fn sum(a: Option<u8>, b: Option<u8>) -> u8 {\n    a.unwrap()\n}\n";
    let two = one.replace("a.unwrap()", "a.unwrap() + b.unwrap()");
    assert_eq!(
        prints(deny, (FILE, one), (FILE, &two)),
        [(2, false), (2, true)]
    );
    // Two calls can start with the same line.
    let long = |name: &str, text: &str| {
        format!("    let {name} = println!(\n        \"{text}\"\n    );\n")
    };
    let show = |body: &str| format!("pub fn first() {{\n}}\npub fn show() {{\n{body}}}\n");
    let one = show(&long("a", "old"));
    let two = show(&long("b", "old")).replacen("{\n", &format!("{{\n{}", long("a", "new")), 1);
    assert_eq!(
        prints(MESSAGE, (FILE, &one), (FILE, &two)),
        [(2, true), (7, false)]
    );
    // An equal call in another function is not the old one.
    let edited =
        |text: &str| text.replace("    println!(\"old\");", "    drop(println!(\"old\"));");
    let one = "pub fn first() {\n}\npub fn show() {\n    println!(\"old\");\n}\n";
    let two = edited(&one.replacen("{\n", &format!("{{\n{old_line}"), 1));
    assert_eq!(
        prints(MESSAGE, (FILE, one), (FILE, &two)),
        [(2, true), (5, false)]
    );
    // An untouched line stays the old one when its function gets a new name and
    // a new function takes the old name.
    let one = format!("pub fn show() {{\n{old_line}    let _ = 1;\n    let _ = 2;\n}}\n");
    let renamed = one.replace("show", "show_all");
    let two = format!("{renamed}\npub fn show() {{\n{old_line}}}\n");
    assert_eq!(
        prints(MESSAGE, (FILE, &one), (FILE, &two)),
        [(2, false), (8, true)]
    );
    // One message for both macros does not make them one violation.
    let other = old.replace("println!", "eprintln!");
    assert_eq!(prints(MESSAGE, (FILE, old), (FILE, &other)), [(2, true)]);
    assert_eq!(prints(MESSAGE, (FILE, old), (moved, &other)), [(2, true)]);
}

#[test]
fn an_unmoved_or_moved_stale_suppression_stays_inherited() {
    let dir = repo();
    let root = dir.path();
    let text = format!("// fallow-ignore-next-line code-duplication\n{ENGINE}");
    git(root, &["checkout", "-q", "main"]);
    write(root, "engine/src/lib.rs", &text);
    commit(root);
    for edited in [format!("{text}// End.\n"), format!("// Start.\n{text}")] {
        write(root, "engine/src/lib.rs", &edited);
        let args = ["--base", "main", "--only-analyses", "duplication"];
        let (report, code) = json(root, &[&args[..], &["--fail-on-findings"]].concat());
        assert_eq!(
            marks(&report, "stale-suppression")[0].1,
            false,
            "{report:#}"
        );
        assert_eq!(code, Some(0));
    }
}

#[test]
fn an_item_that_moves_to_a_file_of_its_module_stays_inherited() {
    let dir = repo();
    let root = dir.path();
    let items = "pub fn used() {}\npub fn dead() {}\n";
    git(root, &["checkout", "-q", "main"]);
    // No finding stays in the old file.
    write(
        root,
        "engine/src/lib.rs",
        &format!("pub mod nested {{\n{items}}}\n"),
    );
    write(
        root,
        "app/src/main.rs",
        "fn main() {\n    engine::nested::used();\n}\n",
    );
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    write(root, "engine/src/lib.rs", "pub mod nested;\n");
    write(root, "engine/src/nested.rs", items);
    let (report, code) = json(root, &["--base", "main"]);
    let found = marks(&report, "dead-public");
    assert_eq!(found.len(), 1, "{report:#}");
    assert_eq!(found[0].1, false);
    assert_eq!(code, Some(0));
}

#[test]
fn a_new_module_inside_a_renamed_file_does_not_inherit() {
    let dir = repo();
    let root = dir.path();
    let live = "pub fn used() {}\n// The rename needs some equal text to be found.\n";
    git(root, &["checkout", "-q", "main"]);
    write(root, "engine/src/lib.rs", "pub mod old;\n");
    let text = format!("{live}pub fn dead() {{}}\n");
    write(root, "engine/src/old.rs", &text);
    write(
        root,
        "app/src/main.rs",
        "fn main() {\n    engine::old::used();\n}\n",
    );
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    fs::remove_file(root.join("engine/src/old.rs")).expect("remove the old file");
    write(root, "engine/src/lib.rs", "pub mod run;\n");
    write(
        root,
        "app/src/main.rs",
        "fn main() {\n    engine::run::used();\n}\n",
    );
    write(root, "engine/src/run.rs", &text);
    let (report, code) = json(root, &["--base", "main"]);
    assert_eq!(marks(&report, "dead-public")[0].1, false, "{report:#}");
    assert_eq!(code, Some(0));

    // The inner module has the name of the file.
    let text = format!("{live}pub mod run {{\npub fn dead() {{}}\n}}\n");
    write(root, "engine/src/run.rs", &text);
    let (report, code) = json(root, &["--base", "main"]);
    let found = marks(&report, "dead-public");
    assert!(found.iter().all(|found| found.1 == true), "{report:#}");
    assert_eq!(code, Some(1));
}

#[test]
fn a_renamed_package_keeps_only_the_items_with_the_same_module() {
    let dir = repo();
    let root = dir.path();
    let live = "pub fn used() -> u32 {\n    1\n}\n";
    let items = "pub fn dead() {}\npub fn gone() {}\n";
    git(root, &["checkout", "-q", "main"]);
    let text = format!("{live}pub mod old {{\n{items}}}\n");
    write(root, "engine/src/lib.rs", &text);
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    write(root, "engine/Cargo.toml", &manifest("motor", ""));
    let dependency = "\n[dependencies]\nmotor = { path = \"../engine\" }\n";
    write(root, "app/Cargo.toml", &manifest("app", dependency));
    let main = "fn main() {\n    let _ = motor::used();\n    motor::old::gone();\n}\n";
    write(root, "app/src/main.rs", main);
    // `old::dead` moves to a file, and only `new::gone` is new.
    write(root, "engine/src/old.rs", items);
    let text = format!("{live}pub mod old;\npub mod new {{\npub fn gone() {{}}\n}}\n");
    write(root, "engine/src/lib.rs", &text);
    let (report, code) = json(root, &["--base", "main"]);
    let found = marks(&report, "dead-public");
    for (message, introduced) in &found {
        assert_eq!(introduced, !message.contains("old::dead"), "{report:#}");
    }
    assert!(found.iter().any(|found| found.1 == true), "{report:#}");
    assert!(found.iter().any(|found| found.1 == false), "{report:#}");
    assert_eq!(code, Some(1));
}

const SHARED_TEST: &str = "mod common;\n#[test]\nfn t() { common::outer(); }\n";
const SHARED_LIB: &str = "mod util;\npub fn used() -> u32 { util::outer(); 1 }\n";
const SHARED_MAIN: &str = "mod util;\nfn main() { util::outer(); }\n";
const INNER: &str = "#[cfg(unix)]\npub(crate) fn inner() {}\n";
const NOT_UNIX: &str = "#[cfg(not(unix))]\npub(crate) fn inner";
const OUTER: &str = "pub(crate) fn outer() { inner() }\n";

/// The path and the text of each file.
type Files<'a> = &'a [(&'a str, &'a str)];

/// Writes files of the package `engine`. An empty text removes the file.
fn write_engine(root: &Path, files: Files<'_>) {
    for (path, text) in files {
        let path = format!("engine/{path}");
        if text.is_empty() {
            fs::remove_file(root.join(path)).expect("remove a file");
        } else {
            write(root, &path, text);
        }
    }
}

/// Commits the shared files with the files `before`, applies `changes` and compares
/// the `introduced` marks of the findings.
fn assert_shared_marks(case: &str, before: Files<'_>, changes: Files<'_>, expected: &[bool]) {
    let old = format!("{INNER}{OUTER}");
    let dir = repo();
    let root = dir.path();
    git(root, &["checkout", "-q", "main"]);
    write_engine(
        root,
        &[
            ("tests/b.rs", SHARED_TEST),
            ("tests/c.rs", SHARED_TEST),
            ("tests/common/mod.rs", &old),
            ("src/lib.rs", SHARED_LIB),
            ("src/main.rs", SHARED_MAIN),
            ("src/util.rs", &old),
        ],
    );
    write_engine(root, before);
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    write_engine(root, changes);
    let (report, code) = json(root, &["--base", "main"]);
    let found = marks(&report, "unnecessary-restricted-visibility");
    let introduced: Vec<bool> = found.iter().map(|found| found.1 == true).collect();
    assert_eq!(introduced, expected, "{case}: {report:#}");
    assert_eq!(code, Some(i32::from(expected.contains(&true))), "{case}");
}

/// A finding in a file that targets share has the id of one of the targets. The
/// mark must not depend on that target (fallow-rs/cargo-fallow#476).
#[test]
fn a_finding_in_a_shared_file_keeps_its_mark_when_its_targets_change() {
    let old = format!("{INNER}{OUTER}");
    let edited = old.replace("inner() {}", "inner() { }");
    let twin = format!("{INNER}{NOT_UNIX}() {{}}\n{OUTER}");
    let own = |text: &str| format!("#[path = \"own/mod.rs\"]\n{text}");
    let (own_test, own_main) = (own(SHARED_TEST), own(SHARED_MAIN));
    let moved = SHARED_TEST.replace("common", "support");
    let edited_twin = twin.replacen(
        &format!("{NOT_UNIX}() {{}}"),
        &format!("{NOT_UNIX}() {{ }}"),
        1,
    );
    // The files of the base commit, the files of the change, and the marks.
    let cases: [(&str, Files<'_>, Files<'_>, &[bool]); 7] = [
        (
            "the target of the id is removed",
            &[],
            &[("tests/b.rs", ""), ("tests/common/mod.rs", &edited)],
            &[false],
        ),
        (
            "a new target gives the id",
            &[],
            &[
                ("tests/a.rs", SHARED_TEST),
                ("tests/common/mod.rs", &edited),
            ],
            &[false],
        ),
        (
            "each test gets its own file",
            &[],
            &[
                ("tests/c.rs", &own_test),
                ("tests/own/mod.rs", &edited),
                ("tests/common/mod.rs", &edited),
            ],
            &[false, false],
        ),
        (
            "a library and a binary with one name get their own files",
            &[],
            &[
                ("src/main.rs", &own_main),
                ("src/own/mod.rs", &edited),
                ("src/util.rs", &edited),
            ],
            &[false, false],
        ),
        (
            "a binary with the name of the library gets a file with two items of one name",
            &[("src/main.rs", "fn main() {}\n"), ("src/util.rs", &twin)],
            &[("src/main.rs", SHARED_MAIN), ("src/util.rs", &edited_twin)],
            &[false, false],
        ),
        (
            "a new item has the name of the old one",
            &[],
            &[("tests/common/mod.rs", &twin)],
            &[false, true],
        ),
        (
            "a new item has the name of the old one, a test leaves, and the file moves",
            &[],
            &[
                ("tests/b.rs", ""),
                ("tests/c.rs", &moved),
                ("tests/common/mod.rs", ""),
                ("tests/support/mod.rs", &twin),
            ],
            &[false, true],
        ),
    ];
    for (case, before, changes, expected) in cases {
        assert_shared_marks(case, before, changes, expected);
    }
}

/// Two modules of one target can include one file, so one base finding stands for an
/// item in each module.
#[test]
fn a_finding_in_an_included_file_keeps_its_mark_when_its_modules_change() {
    let old = format!("{INNER}{OUTER}");
    let edited = old.replace("inner() {}", "inner() { }");
    let twin = format!("{INNER}{NOT_UNIX}() {{}}\n{OUTER}");
    let include = "include!(\"both.rs\");\n";
    let included: Files<'_> = &[
        (
            "src/main.rs",
            "mod a;\nmod b;\nfn main() { a::outer(); b::outer(); }\n",
        ),
        ("src/a.rs", include),
        ("src/b.rs", include),
        ("src/both.rs", &old),
    ];
    assert_shared_marks(
        "one of the modules gets its own file",
        included,
        &[
            ("src/b.rs", "include!(\"own.rs\");\n"),
            ("src/own.rs", &edited),
            ("src/both.rs", &edited),
        ],
        &[false, false],
    );
    assert_shared_marks(
        "a new item has the name of the old one",
        included,
        &[("src/both.rs", &twin)],
        &[false, true],
    );
    let inline = |body: &str| {
        format!("mod a {{\n{body}}}\nmod b {{\n{body}}}\nfn main() {{ a::outer(); b::outer(); }}\n")
    };
    assert_shared_marks(
        "two inline modules get one file, with a new item",
        &[("src/main.rs", &inline(&old))],
        &[("src/main.rs", &inline(include)), ("src/both.rs", &twin)],
        &[false, true],
    );
    // The library and the binary have one name.
    assert_shared_marks(
        "two inline modules of a library go to one file of a library and a binary",
        &[
            ("src/lib.rs", &inline(&old).replace("fn main", "pub fn go")),
            ("src/main.rs", "fn main() {}\n"),
        ],
        &[
            (
                "src/lib.rs",
                "mod a { include!(\"both.rs\"); }\npub fn go() { a::outer(); }\n",
            ),
            (
                "src/main.rs",
                "mod b { include!(\"both.rs\"); }\nfn main() { b::outer(); }\n",
            ),
            ("src/both.rs", &twin),
        ],
        &[false, true],
    );
}

/// The saved baseline has the id of the first target. The report has the id of the
/// new one.
#[test]
fn a_saved_baseline_hides_a_finding_in_a_shared_file_with_a_new_target() {
    let dir = repo();
    let root = dir.path();
    git(root, &["checkout", "-q", "main"]);
    let common = format!("{INNER}{OUTER}");
    write_engine(
        root,
        &[
            ("tests/b.rs", SHARED_TEST),
            ("tests/common/mod.rs", &common),
        ],
    );
    let saved = Command::new(BIN)
        .args(["dead-code", "--quiet", "--report-only"])
        .args(["--save-baseline", "saved.json"])
        .current_dir(root)
        .status()
        .expect("run the binary");
    assert!(saved.success());
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read the manifest");
    let config = "[workspace.metadata.fallow]\nbaseline = \"saved.json\"\n";
    write(root, "Cargo.toml", &format!("{manifest}\n{config}"));
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    let edited = common.replace("{}", "{ }");
    let more = format!("{edited}pub(crate) fn new() {{}}\npub(crate) fn user() {{ new() }}\n");
    let user = SHARED_TEST.replace("common::outer()", "common::outer(); common::user()");
    for (tests, common, expected) in [(SHARED_TEST, &edited, 0), (&*user, &more, 1)] {
        let files = [
            ("tests/a.rs", tests),
            ("tests/b.rs", tests),
            ("tests/common/mod.rs", common),
        ];
        write_engine(root, &files);
        let (report, code) = json(root, &["--base", "main"]);
        let found = marks(&report, "unnecessary-restricted-visibility");
        assert_eq!(found.len(), expected, "{report:#}");
        assert_eq!(code, Some(i32::from(expected > 0)));
    }
}

#[test]
fn an_unused_dependency_is_inherited_with_the_same_key() {
    let unused = |line: &str| {
        manifest(
            "app",
            &format!("\n[dependencies]\nengine = {{ path = \"../engine\" }}\n{line}\n"),
        )
    };
    let (alias, plain) = (
        "tool = { path = \"../other\", package = \"other\" }",
        "tool = { path = \"../old\" }",
    );
    // The package `old` gets the name `tool`.
    for (before, after, introduced) in [
        ("old = { path = \"../old\" }", plain, true),
        (alias, alias, false),
        (alias, plain, false),
    ] {
        let dir = repo();
        let root = dir.path();
        git(root, &["checkout", "-q", "main"]);
        let members = "[workspace]\nmembers = [\"app\", \"engine\", \"old\", \"other\"]\n";
        write(root, "Cargo.toml", members);
        for name in ["old", "other"] {
            write(root, &format!("{name}/Cargo.toml"), &manifest(name, ""));
            write(root, &format!("{name}/src/lib.rs"), "");
        }
        write(root, "app/Cargo.toml", &unused(before));
        commit(root);
        git(root, &["checkout", "-q", "-B", "feature"]);
        write(root, "old/Cargo.toml", &manifest("tool", ""));
        // A comment keeps the manifest in the change.
        write(root, "app/Cargo.toml", &unused(&format!("{after} # note")));
        let (report, _) = json(root, &["--base", "main"]);
        let found = marks(&report, "unused-dependency");
        assert_eq!(found.len(), 1, "{report:#}");
        assert_eq!(found[0].1, introduced, "{before} -> {after}: {report:#}");
    }
}

#[test]
fn a_package_filter_leaves_out_the_change_of_another_package() {
    let dir = repo();
    let root = dir.path();
    write(root, "engine/src/lib.rs", "pub fn (\n");
    for (package, expected) in [("app", 0), ("engine", 1)] {
        let args = ["--base", "main", "--only-analyses", "health", "-p", package];
        let (report, code) = json(root, &[&args[..], &["--fail-on-parse-error"]].concat());
        assert_eq!(code, Some(expected), "{package}: {report:#}");
    }
}

#[test]
fn an_item_of_another_package_does_not_make_a_new_one_inherited() {
    let dir = repo();
    let root = dir.path();
    let library = "\n[lib]\nname = \"common\"\n";
    git(root, &["checkout", "-q", "main"]);
    write(root, "engine/Cargo.toml", &manifest("engine", library));
    write(root, "app/Cargo.toml", &manifest("app", library));
    write(root, "app/src/main.rs", "fn main() {}\n");
    write(root, "app/src/lib.rs", "");
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    write(root, "app/src/lib.rs", "pub fn old_dead() {}\n");
    let (report, code) = json(root, &["--base", "main", "-p", "app"]);
    assert_eq!(marks(&report, "dead-public")[0].1, true, "{report:#}");
    assert_eq!(code, Some(1));
}

#[test]
fn file_growth_reads_the_working_tree() {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"engine\"]\nresolver = \"3\"\n\n\
         [workspace.metadata.fallow.health]\nmax-file-lines = 7\n",
    );
    git(root, &["checkout", "-q", "main"]);
    commit(root);
    let only = ["--base", "main~1", "--only-analyses", "health"];
    write(root, "engine/src/lib.rs", &format!("{ENGINE}// More.\n"));
    let (report, code) = json(root, &only);
    assert_eq!(code, Some(1), "{report:#}");
    commit(root);
    write(root, "engine/src/lib.rs", ENGINE);
    let (report, code) = json(root, &["--base", "HEAD~1", "--only-analyses", "health"]);
    assert_eq!(code, Some(0), "{report:#}");
}

/// A function body that is long enough for a clone.
fn body(name: &str) -> String {
    let lines = (0..30)
        .map(|index| {
            format!("    total = total.wrapping_mul({index}).wrapping_add(seed ^ {index});")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "pub fn {name}(seed: u32) -> u32 {{\n    let mut total = seed;\n{lines}\n    total\n}}\n"
    )
}

#[test]
fn a_clone_is_introduced_only_when_the_change_adds_one_of_its_lines() {
    let dir = repo();
    let root = dir.path();
    git(root, &["checkout", "-q", "main"]);
    write(
        root,
        "engine/src/lib.rs",
        &format!("{ENGINE}{}", body("one")),
    );
    write(
        root,
        "app/src/main.rs",
        &format!(
            "fn main() {{\n    let _ = engine::used() + engine::one(1) + two(1);\n}}\n{}",
            body("two").replace("pub ", "")
        ),
    );
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    let only = ["--base", "main", "--only-analyses", "duplication"];
    write(root, "app/src/note.txt", "x\n");
    let text = fs::read_to_string(root.join("app/src/main.rs")).expect("read");
    write(root, "app/src/main.rs", &format!("// Note.\n{text}"));
    let (report, code) = json(root, &only);
    assert_eq!(code, Some(0));
    assert_eq!(report["verdict"], "pass", "{report:#}");
    assert_eq!(marks(&report, "code-duplication")[0].1, false, "{report:#}");

    // A third copy is new duplication. Its default severity is `warn`.
    write(root, "app/src/extra.rs", &body("three"));
    write(root, "app/src/main.rs", &format!("mod extra;\n{text}"));
    let (report, code) = json(root, &only);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["verdict"], "warn", "{report:#}");
    assert_eq!(report["attribution"]["duplication_introduced"], 1);
    let (report, code) = json(root, &[&only[..], &["--fail-on-findings"]].concat());
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["verdict"], "fail");
}

#[test]
fn a_changed_file_that_does_not_parse_warns() {
    let dir = repo();
    let root = dir.path();
    write(root, "engine/src/lib.rs", "pub fn (\n");
    let only = ["--base", "main", "--only-analyses", "health"];
    let (report, code) = json(root, &only);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["verdict"], "warn");
    let (report, code) = json(root, &[&only[..], &["--fail-on-parse-error"]].concat());
    assert_eq!(code, Some(1), "{report:#}");
    // An advisory run keeps the verdict of the strict flag.
    let advisory = ["--fail-on-parse-error", "--report-only"];
    let (report, code) = json(root, &[&only[..], &advisory].concat());
    assert_eq!(report["verdict"], "fail", "{report:#}");
    assert_eq!(code, Some(0));
    // The base commit already has the broken file.
    commit(root);
    let (report, code) = json(root, &["--base", "HEAD", "--fail-on-parse-error"]);
    assert_eq!(code, Some(0), "{report:#}");
    write(root, "engine/src/lib.rs", "// Note.\npub fn (\n");
    let (report, code) = json(root, &["--base", "HEAD", "--fail-on-parse-error"]);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["verdict"], "pass");
}

#[test]
fn an_unresolved_base_exits_2_with_each_policy() {
    let dir = repo();
    let root = dir.path();
    for policy in [
        "--report-only",
        "--no-findings-gate",
        "--brief",
        "--decisions",
    ] {
        let (report, code) = json(root, &["--base", "no-such-ref", policy]);
        assert_eq!(code, Some(2), "{policy}: {report:#}");
        assert_eq!(report["error"], true);
    }
    // No remote and no `main` or `master`: the run has no base to compare with.
    git(root, &["branch", "-D", "main"]);
    let (report, code) = json(root, &["--report-only"]);
    assert_eq!(code, Some(2), "{report:#}");
}

#[test]
fn the_base_comes_from_the_variable_then_the_remote_then_the_local_branch() {
    let dir = repo();
    let root = dir.path();
    add_dead_item(root);
    commit(root);
    let (report, code) = json(root, &[]);
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["base_description"], "local main");
    // The remote branch wins over the local branch.
    git(root, &["remote", "add", "origin", "."]);
    git(root, &["update-ref", "refs/remotes/origin/main", "main"]);
    let (report, _) = json(root, &[]);
    assert_eq!(report["base_description"], "merge-base with origin/main");
    // A local branch with the name of the remote branch does not hide it.
    git(root, &["branch", "origin/main"]);
    let (report, code) = json(root, &[]);
    assert_eq!(report["base_ref"], "refs/remotes/origin/main");
    assert_eq!(code, Some(1), "{report:#}");
    git(root, &["branch", "-q", "-D", "origin/main"]);
    // A local upstream is not a pushed copy.
    git(root, &["branch", "release/feature", "main"]);
    git(
        root,
        &["branch", "-q", "--set-upstream-to", "release/feature"],
    );
    let (report, _) = json(root, &[]);
    assert_eq!(report["base_ref"], "release/feature");
    git(root, &["branch", "-q", "--unset-upstream"]);
    // The pushed copy of a branch is not its base, also when the name of the
    // remote has a slash.
    git(root, &["remote", "add", "team/fork", "."]);
    git(
        root,
        &["update-ref", "refs/remotes/team/fork/feature", "HEAD"],
    );
    git(
        root,
        &["branch", "-q", "--set-upstream-to", "team/fork/feature"],
    );
    let (report, _) = json(root, &[]);
    assert_eq!(report["base_ref"], "origin/main");
    // The same is true for the name `main`.
    git(root, &["update-ref", "refs/remotes/origin/trunk", "main"]);
    git(root, &["update-ref", "refs/remotes/origin/main", "feature"]);
    let head = "refs/remotes/origin/HEAD";
    git(root, &["symbolic-ref", head, "refs/remotes/origin/trunk"]);
    git(root, &["checkout", "-q", "-B", "main"]);
    git(root, &["branch", "-q", "--set-upstream-to", "origin/main"]);
    let (report, code) = json(root, &[]);
    assert_eq!(report["base_description"], "merge-base with origin/trunk");
    assert_eq!(code, Some(1), "{report:#}");
    let output = Command::new(BIN)
        .args(["audit", "--offline", "--quiet", "--format", "json"])
        .env("FALLOW_AUDIT_BASE", "HEAD")
        .current_dir(root)
        .output()
        .expect("run the binary");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(report["base_ref"], "HEAD", "{report:#}");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn the_analysis_flags_select_the_checks() {
    let dir = repo();
    let root = dir.path();
    add_dead_item(root);
    commit(root);
    let (report, code) = json(root, &["--base", "main", "--only-analyses", "dead-code"]);
    assert_eq!(code, Some(1));
    assert_eq!(
        report["analyses"],
        serde_json::json!(["dead-code", "architecture"]),
        "{report:#}"
    );
    let (report, code) = json(root, &["--base", "main", "--skip-analyses", "dead-code"]);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(
        report["analyses"],
        serde_json::json!(["duplication", "health"])
    );
    assert!(marks(&report, "dead-public").is_empty());
    for args in [
        &["--brief", "--only-analyses", "health"][..],
        &["--brief", "--decisions"],
        &["--brief", "--gate", "all"],
        &["--only-analyses", "test-integrity"],
        &["--skip-analyses", "dead-code,duplication,health"],
        &["--decisions", "--max-decisions", "6"],
        &["--baseline", "x.json"],
        &["--save-baseline", "x.json"],
        &["--format", "badge"],
        &["--brief", "--format", "sarif"],
    ] {
        assert_eq!(audit(root, args).status.code(), Some(2), "{args:?}");
    }
}

/// A change with an introduced finding, a new crate edge and an importer that
/// the diff does not touch.
fn reviewed() -> tempfile::TempDir {
    let dir = repo();
    let root = dir.path();
    add_dead_item(root);
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"engine\", \"tools\"]\nresolver = \"3\"\n",
    );
    write(root, "tools/Cargo.toml", &manifest("tools", ""));
    write(
        root,
        "tools/src/lib.rs",
        "pub fn tool() -> u32 {\n    1\n}\n",
    );
    write(
        root,
        "engine/Cargo.toml",
        &manifest(
            "engine",
            "\n[dependencies]\ntools = { path = \"../tools\" }\n",
        ),
    );
    commit(root);
    dir
}

#[test]
fn the_brief_is_informational_and_the_same_on_each_run() {
    let dir = reviewed();
    let root = dir.path();
    let args = ["--base", "main", "--brief"];
    let (brief, code) = json(root, &args);
    assert_eq!(code, Some(0), "{brief:#}");
    assert_eq!(brief["kind"], "audit-brief");
    assert_eq!(brief["verdict"], "fail");
    assert_eq!(brief["triage"]["files"], 5, "{brief:#}");
    assert_eq!(brief["triage"]["risk_class"], "medium");
    assert_eq!(
        brief["impact_closure"]["affected_not_shown"],
        serde_json::json!(["app/src/main.rs"]),
        "{brief:#}"
    );
    assert_eq!(
        brief["deltas"]["workspace_dependency_added"],
        serde_json::json!(["engine/Cargo.toml::tools"])
    );
    let order = brief["partition"]["order"].as_array().expect("an order");
    assert_eq!(
        order.len(),
        brief["partition"]["units"].as_array().map_or(0, Vec::len)
    );
    assert_eq!(json(root, &args).0, brief, "two runs differ");
    for (format, text) in [("human", "Review brief"), ("markdown", "Review brief")] {
        let output = audit(root, &["--base", "main", "--brief", "--format", format]);
        assert_eq!(output.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&output.stdout).contains(text));
    }

    let (surface, code) = json(root, &["--base", "main", "--decisions"]);
    assert_eq!(code, Some(0));
    assert_eq!(surface["kind"], "decision-surface");
    let decision = &surface["decisions"][0];
    assert_eq!(decision["category"], "coupling-boundary", "{surface:#}");
    assert_eq!(decision["anchor_file"], "engine/Cargo.toml");
    assert_eq!(surface["signal_count"], 1);
}

#[test]
fn a_decision_of_a_root_package_counts_the_members_that_use_it() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    let workspace = "[workspace]\nmembers = [\"cli\", \"helper\"]\n\
                     [workspace.dependencies]\nhelper = { path = \"helper\" }\n";
    write(
        root,
        "Cargo.toml",
        &format!("{}{workspace}", manifest("base", "")),
    );
    write(root, "src/lib.rs", "pub fn value() -> u32 {\n    1\n}\n");
    let dependency = "[dependencies]\nbase = { path = \"..\" }\n";
    write(root, "cli/Cargo.toml", &manifest("cli", dependency));
    write(
        root,
        "cli/src/main.rs",
        "fn main() {\n    let _ = base::value();\n}\n",
    );
    write(root, "helper/Cargo.toml", &manifest("helper", ""));
    write(
        root,
        "helper/src/lib.rs",
        "pub fn number() -> u32 {\n    2\n}\n",
    );
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    let text = format!(
        "{}{workspace}[dependencies]\nhelper.workspace = true\n",
        manifest("base", "")
    );
    write(root, "Cargo.toml", &text);
    write(
        root,
        "src/lib.rs",
        "pub fn value() -> u32 {\n    helper::number()\n}\n",
    );
    let (surface, _) = json(root, &["--base", "main", "--decisions"]);
    let decision = &surface["decisions"][0];
    assert_eq!(decision["internal_consumer_count"], 1, "{surface:#}");
    // Not the line of the workspace table.
    assert_eq!(decision["anchor_line"], text.lines().count());
}

#[test]
fn each_format_marks_the_inherited_finding() {
    let dir = repo();
    let root = dir.path();
    add_dead_item(root);
    commit(root);
    let run = |format: &str| {
        let output = audit(root, &["--base", "main", "--format", format]);
        assert_eq!(output.status.code(), Some(1), "{format}: {output:?}");
        String::from_utf8(output.stdout).expect("UTF-8")
    };
    let value = |format: &str| -> Value { serde_json::from_str(&run(format)).expect("JSON") };

    let sarif = value("sarif");
    let results = sarif["runs"][0]["results"].as_array().expect("results");
    let mut states: Vec<(&str, &str)> = results
        .iter()
        .map(|row| {
            (
                row["baselineState"].as_str().unwrap_or_default(),
                row["level"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    states.sort_unstable();
    assert_eq!(states, [("new", "error"), ("unchanged", "note")]);

    let climate = value("codeclimate");
    let info = climate
        .as_array()
        .expect("issues")
        .iter()
        .filter(|issue| issue["severity"] == "info")
        .count();
    assert_eq!(info, 1, "{climate:#}");

    let human = run("human");
    assert!(human.contains("Introduced (1)"), "{human}");
    assert!(human.contains("Inherited (1)"), "{human}");
    let markdown = run("markdown");
    assert!(markdown.contains("### introduced (1)"), "{markdown}");
    assert!(run("compact").contains("[inherited]"));
    assert!(run("github-annotations").contains("::notice "));
    // The table has a limit, so the introduced finding comes first.
    let summary = run("github-summary");
    assert!(summary.contains("exit code 1"), "{summary}");
    let rows: Vec<&str> = summary
        .lines()
        .filter(|line| line.contains("dead"))
        .collect();
    assert_eq!(rows.len(), 2, "{summary}");
    assert!(!rows[0].contains("(inherited)"), "{summary}");
    assert!(rows[1].contains("(inherited)"), "{summary}");
    for format in ["pr-comment-github", "pr-comment-gitlab"] {
        let comment = run(format);
        assert!(comment.starts_with("<!-- fallow-id: "), "{comment}");
        assert!(comment.contains("new\\_dead") || comment.contains("new_dead"));
    }

    // Only the introduced finding is on a line that the change adds.
    let review = value("review-github");
    let comments = review["comments"].as_array().expect("comments");
    assert_eq!(comments.len(), 1, "{review:#}");
    assert_eq!(comments[0]["path"], "engine/src/lib.rs");
    assert_eq!(comments[0]["side"], "RIGHT");
    assert_eq!(review["event"], "COMMENT");
    assert_eq!(review["meta"]["check_conclusion"], "failure");
    let review = value("review-gitlab");
    let position = &review["comments"][0]["position"];
    assert_eq!(position["new_path"], "engine/src/lib.rs", "{review:#}");
    assert_eq!(position["position_type"], "text");

    // The same run also writes the report files.
    let files = [
        "--json-file",
        "a.json",
        "--sarif-file",
        "a.sarif",
        "-o",
        "a.md",
    ];
    let args = [&["--base", "main", "--format", "markdown"], &files[..]].concat();
    let output = audit(root, &args);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let read = |name: &str| fs::read_to_string(root.join(name)).expect("a report file");
    let saved: Value = serde_json::from_str(&read("a.json")).expect("JSON");
    assert_eq!(saved["verdict"], "fail");
    assert!(read("a.sarif").contains("baselineState"));
    assert!(read("a.md").contains("### introduced (1)"));
    for wrong in [
        &["--lean", "--format", "json"][..],
        &["--brief", "--sarif-file", "b"],
        &["--json-file", "Cargo.toml"],
        &["--json-file", "engine/src/lib.rs"],
    ] {
        let output = audit(root, &[&["--base", "main"], wrong].concat());
        assert_eq!(output.status.code(), Some(2), "{output:?}");
    }
}
