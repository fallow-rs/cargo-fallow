//! Black-box tests of `tests select` on a git repository with a written map.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");

const LIB: &str =
    "pub fn parse(text: &str) -> usize {\n    text.len()\n}\n\npub fn unused() -> u8 {\n    1\n}\n";

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A workspace with `core` and `cli`, where `cli` depends on `core`, one commit,
/// and a map of that commit. `parse` (lines 1-3) runs one test of each package,
/// `unused` (lines 5-7) runs no test.
fn repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "crates/core/Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(root, "crates/core/src/lib.rs", LIB);
    write(
        root,
        "crates/cli/Cargo.toml",
        "[package]\nname = \"cli\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ncore = { path = \"../core\" }\n",
    );
    write(root, "crates/cli/src/main.rs", "fn main() {}\n");
    write(root, ".gitignore", "target/\nmap.json\n");
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "start"]);
    let commit = git(root, &["rev-parse", "HEAD"]);
    let map = json!({
        "format": 1,
        "commit": commit,
        "rustc": "",
        "packages": { "core": "core", "cli::integration": "cli" },
        "tests": [
            { "binary_id": "core", "name": "tests::parses" },
            { "binary_id": "cli::integration", "name": "runs" },
        ],
        "unmapped": [],
        "files": {
            "crates/core/src/lib.rs": {
                "functions": [[1, 3], [5, 7]],
                "tests": [[0, 1], []],
            },
        },
    });
    write(root, "map.json", &map.to_string());
    (dir, commit)
}

/// Commits the working tree and moves the map to that commit, with `functions` as
/// the functions of the library of `core`.
fn commit_with_map(root: &Path, functions: &Value) {
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "source"]);
    let map = fs::read_to_string(root.join("map.json")).expect("read the map");
    let mut map: Value = serde_json::from_str(&map).expect("a map");
    map["commit"] = json!(git(root, &["rev-parse", "HEAD"]));
    map["files"]["crates/core/src/lib.rs"] = functions.clone();
    write(root, "map.json", &map.to_string());
}

fn select(root: &Path, extra: &[&str]) -> Output {
    Command::new(BIN)
        .args([
            "fallow",
            "tests",
            "select",
            "--map",
            "map.json",
            "--offline",
        ])
        .args(extra)
        .current_dir(root)
        .output()
        .expect("run cargo-fallow")
}

fn report(root: &Path) -> Value {
    let output = select(root, &["--format", "json"]);
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).expect("a JSON report")
}

#[test]
fn a_change_in_a_function_selects_the_tests_that_run_it() {
    let (dir, commit) = repo();
    write(
        dir.path(),
        "crates/core/src/lib.rs",
        &LIB.replace("text.len()", "text.len() + 1"),
    );
    let report = report(dir.path());
    assert_eq!(report["kind"], "tests-select");
    assert_eq!(report["protocol_version"], 1);
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["type_aware"]["enabled"], false);
    assert_eq!(report["commit"], commit.as_str());
    assert_eq!(report["all"], false);
    assert_eq!(report["packages"], json!([]));
    assert_eq!(
        report["tests"],
        json!([
            { "binary_id": "cli::integration", "name": "runs" },
            { "binary_id": "core", "name": "tests::parses" },
        ])
    );
    assert_eq!(report["files"][0]["outcome"], "tests");
    let filter = select(dir.path(), &["--print-filter"]);
    assert_eq!(
        String::from_utf8_lossy(&filter.stdout).trim(),
        "(binary_id(=cli::integration) & test(=runs)) | (binary_id(=core) & test(=tests::parses))"
    );
}

#[test]
fn a_change_in_a_function_that_no_test_runs_selects_no_test() {
    let (dir, _) = repo();
    write(
        dir.path(),
        "crates/core/src/lib.rs",
        &LIB.replace("    1\n", "    2\n"),
    );
    let report = report(dir.path());
    assert_eq!(report["tests"], json!([]));
    assert_eq!(report["filter"], "none()");
}

#[test]
fn a_change_that_moves_the_end_of_a_function_selects_the_package() {
    const EDIT: &str = "fn a() {\n    one();\n}\n";
    const BLOCK: &str = "fn a() {\n    if x {\n        one();\n    }\n}\n";
    const COMMENT: &str =
        "fn a() {\n    /*\n    one();\n}\n#[test]\nfn b() {\n    */\n    two();\n}\n";
    const NEW_TEST: &str = "\n#[test]\nfn b() {\n    two();\n}\n";
    for (name, old, new, outcome) in [
        // The hunk replaces line 2 only. The `}` of the new test takes the
        // place of the old one.
        (
            "a new test in the hunk of an edit",
            EDIT,
            [&EDIT.replace("one", "three"), NEW_TEST].concat(),
            "package",
        ),
        // The `}` of the block ends `a`, and the hunk of `b` has no `}`.
        (
            "a new test below a removed brace",
            BLOCK,
            [
                &BLOCK.replace("    if x {\n", "").replace("}\n}\n", "}\n"),
                NEW_TEST,
            ]
            .concat(),
            "package",
        ),
        // Both hunks only remove a line, and each one stays in a function.
        (
            "a test in a removed comment",
            COMMENT,
            COMMENT.replace("    /*\n", "").replace("    */\n", ""),
            "package",
        ),
        (
            "a new block",
            EDIT,
            BLOCK.replace("one();\n    }\n", "zero();\n    }\n    one();\n"),
            "tests",
        ),
        (
            "a removed block below the first line",
            BLOCK,
            "fn a() {\n}\n".to_owned(),
            "tests",
        ),
    ] {
        let (dir, _) = repo();
        // The first function moves `a`, so its first line has another number on
        // each side.
        let above = "fn top() {\n    1;\n}\n";
        let last = 3 + old.lines().count();
        write(dir.path(), "crates/core/src/lib.rs", &[above, old].concat());
        commit_with_map(
            dir.path(),
            &json!({ "functions": [[1, 3], [4, last]], "tests": [[], [0]] }),
        );
        let above = above.replace("    1;\n", "    1;\n    2;\n");
        write(
            dir.path(),
            "crates/core/src/lib.rs",
            &[above.as_str(), &new].concat(),
        );
        let report = report(dir.path());
        assert_eq!(report["files"][0]["outcome"], outcome, "{name}");
        assert_eq!(report["files"][0]["tests"], 1, "{name}");
    }
}

#[test]
fn a_change_in_a_compile_time_crate_selects_its_dependents() {
    for (package, dependency) in [
        ("[lib]\nproc-macro = true\n", "dependencies"),
        ("", "build-dependencies"),
    ] {
        let (dir, _) = repo();
        let manifest = "[package]\nname = \"NAME\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n";
        // `core` is a dependency of `tool`, and `cli` uses only `tool`.
        write(
            dir.path(),
            "crates/tool/Cargo.toml",
            &format!(
                "{}{package}\n[dependencies]\ncore = {{ path = \"../core\" }}\n",
                manifest.replace("NAME", "tool")
            ),
        );
        write(dir.path(), "crates/tool/src/lib.rs", "");
        write(
            dir.path(),
            "crates/cli/Cargo.toml",
            &format!(
                "{}[{dependency}]\ntool = {{ path = \"../tool\" }}\n",
                manifest.replace("NAME", "cli")
            ),
        );
        commit_with_map(
            dir.path(),
            &json!({ "functions": [[1, 3], [5, 7]], "tests": [[0, 1], []] }),
        );
        write(
            dir.path(),
            "crates/core/src/lib.rs",
            &LIB.replace("    1\n", "    2\n"),
        );
        let report = report(dir.path());
        assert_eq!(report["files"][0]["outcome"], "package", "{dependency}");
        assert_eq!(
            report["packages"],
            json!(["cli", "core", "tool"]),
            "{dependency}"
        );
    }
}

#[test]
fn a_new_file_selects_its_package_and_its_dependents() {
    let (dir, _) = repo();
    write(
        dir.path(),
        "crates/core/src/extra.rs",
        "pub fn extra() {}\n",
    );
    let report = report(dir.path());
    assert_eq!(report["packages"], json!(["cli", "core"]));
    assert_eq!(report["filter"], "package(=cli) | package(=core)");
}

#[test]
fn a_changed_file_outside_each_package_selects_every_test() {
    let (dir, _) = repo();
    write(dir.path(), "README.md", "# Notes\n");
    let report = report(dir.path());
    assert_eq!(report["all"], true);
    assert_eq!(report["filter"], "all()");
}

#[test]
fn a_committed_change_counts_and_a_comment_outside_each_function_selects_the_package() {
    let (dir, _) = repo();
    write(
        dir.path(),
        "crates/core/src/lib.rs",
        &format!("// A note.\n{LIB}"),
    );
    git(dir.path(), &["commit", "-q", "-am", "note"]);
    let report = report(dir.path());
    assert_eq!(report["files"][0]["outcome"], "package");
    assert_eq!(report["filter"], "package(=cli) | package(=core)");
}

#[test]
fn a_path_with_a_space_keeps_its_line_data() {
    let (dir, _) = repo();
    write(
        dir.path(),
        "crates/core/src/my module.rs",
        "pub fn f() {\n    1;\n}\n",
    );
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-q", "-m", "module"]);
    let commit = git(dir.path(), &["rev-parse", "HEAD"]);
    let map = fs::read_to_string(dir.path().join("map.json")).expect("read the map");
    let mut map: Value = serde_json::from_str(&map).expect("a map");
    map["commit"] = json!(commit);
    map["files"]["crates/core/src/my module.rs"] = json!({ "functions": [[1, 3]], "tests": [[0]] });
    write(dir.path(), "map.json", &map.to_string());
    write(
        dir.path(),
        "crates/core/src/my module.rs",
        "pub fn f() {\n    2;\n}\n",
    );
    let report = report(dir.path());
    assert_eq!(report["files"][0]["path"], "crates/core/src/my module.rs");
    assert_eq!(report["files"][0]["outcome"], "tests", "{report}");
    assert_eq!(
        report["tests"],
        json!([{ "binary_id": "core", "name": "tests::parses" }])
    );
}

#[test]
fn no_cached_map_is_an_error_with_a_code() {
    let (dir, _) = repo();
    let output = Command::new(BIN)
        .args(["fallow", "tests", "select", "--format", "json", "--offline"])
        .current_dir(dir.path())
        .output()
        .expect("run cargo-fallow");
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stdout).expect("a JSON error");
    assert_eq!(error["code"], "CARGO_FALLOW_NO_TEST_MAP");
}

#[test]
fn the_run_line_has_the_features_of_the_map_and_the_paths_of_the_call() {
    let (dir, _) = repo();
    let root = dir.path();
    assert_eq!(report(root)["feature_flags"], json!([]));
    let map = fs::read_to_string(root.join("map.json")).expect("read the map");
    let mut map: Value = serde_json::from_str(&map).expect("a map");
    let flags = json!(["--features", "a b"]);
    map["feature_flags"] = flags.clone();
    write(root, "map.json", &map.to_string());
    assert_eq!(report(root)["feature_flags"], flags);
    let human = select(root, &["--manifest-path", "Cargo.toml"]);
    assert_eq!(
        String::from_utf8_lossy(&human.stdout).lines().next_back(),
        Some(
            "run: cargo nextest run --workspace --manifest-path Cargo.toml --features 'a b' \
             -E \"$(cargo fallow tests select --manifest-path Cargo.toml --map map.json \
             --print-filter)\""
        )
    );
}

#[test]
fn the_git_variables_of_a_hook_do_not_change_the_selection() {
    let (dir, _) = repo();
    let edited = LIB.replace("text.len()", "text.len() + 1");
    write(dir.path(), "crates/core/src/lib.rs", &edited);
    let direct = report(dir.path());
    assert_eq!(direct["all"], false, "{direct}");
    let output = Command::new(BIN)
        .args(["fallow", "tests", "select", "--map", "map.json"])
        .args(["--offline", "--format", "json"])
        .current_dir(dir.path())
        .env("GIT_DIR", "/nonexistent/.git")
        .env("GIT_WORK_TREE", "/nonexistent")
        .env("GIT_INDEX_FILE", "/nonexistent/index")
        .output()
        .expect("run cargo-fallow");
    assert!(output.status.success(), "{output:?}");
    let hook: Value = serde_json::from_slice(&output.stdout).expect("a JSON report");
    assert_eq!(hook, direct);
}

#[test]
fn print_filter_short_circuits_on_workspace_wide_trigger() {
    let (dir, _) = repo();
    write(
        dir.path(),
        "crates/core/src/lib.rs",
        &LIB.replace("text.len()", "text.len() + 1"),
    );
    write(dir.path(), "Cargo.lock", "# lock\n");
    let json_report = report(dir.path());
    assert_eq!(json_report["all"], true);
    assert_eq!(json_report["filter"], "all()");
    assert_eq!(
        json_report["files"].as_array().expect("files array").len(),
        2
    );
    let filter = select(dir.path(), &["--print-filter"]);
    assert!(filter.status.success(), "{filter:?}");
    assert_eq!(String::from_utf8_lossy(&filter.stdout).trim(), "all()");
}

/// Cargo can spell the workspace path differently from `fs::canonicalize` on Windows.
fn maps_dir(root: &Path) -> std::path::PathBuf {
    let workspace = cargo_metadata::MetadataCommand::new()
        .current_dir(root)
        .no_deps()
        .exec()
        .expect("read the workspace root")
        .workspace_root;
    let key = xxhash_rust::xxh3::xxh3_64(workspace.as_str().as_bytes());
    root.join("target/fallow/tests").join(format!("{key:016x}"))
}

#[test]
fn cached_map_lookup_picks_closest_ancestor_on_merge_history() {
    let (dir, base) = repo();
    let root = dir.path();
    let base_map = fs::read_to_string(root.join("map.json")).expect("read base map");

    // Create a feature branch with 3 commits and a main branch with 1 commit, then merge.
    git(root, &["checkout", "-q", "-b", "feature"]);
    for step in 1..=3 {
        write(
            root,
            "crates/cli/src/main.rs",
            &format!("fn main() {{ let _ = {step}; }}\n"),
        );
        git(root, &["commit", "-q", "-am", &format!("feature {step}")]);
    }
    let feature_tip = git(root, &["rev-parse", "HEAD"]);

    git(root, &["checkout", "-q", "-"]);
    write(root, "crates/core/src/extra.rs", "pub fn extra() {}\n");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "main 1"]);
    let main_tip = git(root, &["rev-parse", "HEAD"]);

    git(root, &["merge", "-q", "--no-ff", "feature", "-m", "merge"]);

    // Seed cached maps in the exact folder `tests select` scans.
    let maps_dir = maps_dir(root);
    for commit in [&base, &main_tip, &feature_tip] {
        let mut map: Value = serde_json::from_str(&base_map).expect("parse map");
        map["commit"] = json!(commit);
        let path = maps_dir.join(format!("map-{commit}.json"));
        fs::create_dir_all(&maps_dir).expect("create maps dir");
        fs::write(path, map.to_string()).expect("write cached map");
    }

    let output = Command::new(BIN)
        .args(["fallow", "tests", "select", "--format", "json", "--offline"])
        .current_dir(root)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run cargo-fallow");
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).expect("parse report");
    // feature_tip..HEAD has 2 commits (merge + main_tip); main_tip..HEAD has 4 commits.
    assert_eq!(report["commit"], feature_tip.as_str());
}

#[test]
fn unborn_head_with_cached_map_reports_no_test_map() {
    let (dir, base) = repo();
    let root = dir.path();
    let base_map = fs::read_to_string(root.join("map.json")).expect("read base map");
    let maps_dir = maps_dir(root);
    fs::create_dir_all(&maps_dir).expect("create maps dir");
    fs::write(maps_dir.join(format!("map-{base}.json")), base_map).expect("write cached map");

    git(root, &["checkout", "-q", "--orphan", "unborn"]);
    let output = Command::new(BIN)
        .args(["fallow", "tests", "select", "--format", "json", "--offline"])
        .current_dir(root)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run cargo-fallow");
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stdout).expect("a JSON error");
    assert_eq!(error["code"], "CARGO_FALLOW_NO_TEST_MAP");
}
