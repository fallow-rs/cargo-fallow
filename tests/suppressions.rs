//! Black-box tests of the suppression comments across the checks.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// Writes a workspace with the library `core` and the binary `app`, which
/// calls `core::used`. `root_extra` goes after the `[workspace]` table.
fn workspace(root_extra: &str, files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    write(
        dir.path(),
        "Cargo.toml",
        &format!("[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"3\"\n{root_extra}"),
    );
    write(
        dir.path(),
        "core/Cargo.toml",
        "[package]\nname = \"core-lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[lib]\nname = \"core_lib\"\n",
    );
    write(
        dir.path(),
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\ncore-lib = { path = \"../core\" }\n",
    );
    write(
        dir.path(),
        "app/src/main.rs",
        "fn main() { core_lib::used(); }\n",
    );
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

/// Runs the command with `--format json --quiet` and returns the report and
/// the stderr text.
fn run(dir: &TempDir, args: &[&str]) -> (Value, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args(args)
        .args(["--format", "json", "--quiet"])
        .output()
        .expect("run the binary");
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout is JSON ({err}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    (report, String::from_utf8_lossy(&output.stderr).into_owned())
}

/// The `rule path` of each finding.
fn findings(report: &Value) -> Vec<String> {
    report["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .map(|finding| {
            let path = finding["file"]
                .as_str()
                .or_else(|| finding["path"].as_str())
                .or_else(|| finding["location"]["path"].as_str())
                .unwrap_or("?");
            let rule = finding["kind"]
                .as_str()
                .or_else(|| finding["rule"].as_str())
                .unwrap_or("?");
            format!("{rule} {path}")
        })
        .collect()
}

const CORE: &str = "pub fn used() { helper(); }\n\
                    // fallow-ignore-next-line visibility -- kept for a plugin\n\
                    #[inline]\n\
                    pub fn helper() {}\n\
                    pub fn other() {}\n";

#[test]
fn next_line_comment_hides_a_visibility_finding_and_counts_it() {
    let dir = workspace("", &[("core/src/lib.rs", CORE)]);
    let (report, _) = run(
        &dir,
        &["dead-code", "--only-rules", "visibility", "--report-only"],
    );
    let vis = &report["sections"]["visibility"];
    assert_eq!(findings(vis), ["dead-public core/src/lib.rs"], "{report}");
    assert_eq!(vis["findings"][0]["item"], "other");
    assert_eq!(vis["suppressed"], 1);
}

#[test]
fn file_comment_hides_each_finding_of_the_kind_in_the_file() {
    let core = format!("/* fallow-ignore-file dead_public */\n{CORE}");
    let dir = workspace("", &[("core/src/lib.rs", &core)]);
    let (report, _) = run(
        &dir,
        &["dead-code", "--only-rules", "visibility", "--report-only"],
    );
    let vis = &report["sections"]["visibility"];
    assert_eq!(findings(vis), Vec::<String>::new(), "{report}");
}

#[test]
fn comment_that_hides_nothing_is_a_stale_suppression() {
    let core = "pub fn used() {}\n// fallow-ignore-next-line visibility\nfn private() {}\n";
    let dir = workspace("", &[("core/src/lib.rs", core)]);
    let (report, _) = run(
        &dir,
        &["dead-code", "--only-rules", "visibility", "--report-only"],
    );
    let stale = &report["sections"]["visibility"]["stale_suppressions"][0];
    assert_eq!(stale["path"], "core/src/lib.rs", "{report}");
    assert_eq!(stale["line"], 2);
    // In `dead-code`, the warning is a finding in the shared shape.
    let rules: Vec<&str> = report["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .filter_map(|finding| finding["rule"].as_str())
        .collect();
    assert_eq!(rules, ["stale-suppression"], "{report}");
    assert_eq!(report["findings"][0]["severity"], "warn");
    let (explained, _) = run(
        &dir,
        &[
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--explain",
        ],
    );
    assert_eq!(
        explained["_meta"]["rules"]["stale-suppression"]["check"], "any",
        "{explained}"
    );
}

#[test]
fn unknown_kind_gives_a_warning() {
    let core = "pub fn used() {}\n// fallow-ignore-next-line no-such-rule\nfn private() {}\n";
    let dir = workspace("", &[("core/src/lib.rs", core)]);
    let (_, stderr) = run(
        &dir,
        &["dead-code", "--only-rules", "visibility", "--report-only"],
    );
    assert!(stderr.contains("`no-such-rule`"), "{stderr}");
}

#[test]
fn manifest_comment_hides_a_dependency_finding() {
    let dir = workspace("", &[("core/src/lib.rs", "pub fn used() {}\n")]);
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\n# fallow-ignore-next-line unused-dependency\ncore-lib = { path = \"../core\" }\n";
    write(dir.path(), "app/Cargo.toml", manifest);
    write(dir.path(), "app/src/main.rs", "fn main() {}\n");
    let (report, _) = run(
        &dir,
        &["dead-code", "--only-rules", "deps", "--report-only"],
    );
    let deps = &report["sections"]["deps"];
    assert_eq!(findings(deps), Vec::<String>::new(), "{report}");
    assert_eq!(deps["suppressed"], 1);
}

#[test]
fn file_comment_hides_an_unused_file() {
    let dir = workspace(
        "",
        &[
            ("core/src/lib.rs", "pub fn used() {}\n"),
            ("core/src/kept.rs", "// fallow-ignore-file unused-file\n"),
            ("core/src/orphan.rs", ""),
        ],
    );
    let (report, _) = run(
        &dir,
        &["dead-code", "--only-rules", "files", "--report-only"],
    );
    let files = &report["sections"]["files"];
    assert_eq!(
        findings(files),
        ["unused-file core/src/orphan.rs"],
        "{report}"
    );
}

#[test]
fn next_line_comment_hides_a_boundary_violation() {
    let rules = "\n[workspace.metadata.fallow.boundaries]\nsources = [{ rule = \"no-exit\", paths = [\"core/src\"], deny = [\"std::process::exit\"], message = \"no exit\" }]\n";
    let core = "mod other;\npub fn used() {\n    // fallow-ignore-next-line no-exit\n    std::process::exit(0);\n}\n";
    let other = "pub fn stop() {\n    std::process::exit(1);\n}\n";
    let dir = workspace(
        rules,
        &[("core/src/lib.rs", core), ("core/src/other.rs", other)],
    );
    let (report, stderr) = run(&dir, &["architecture", "--report-only"]);
    let places: Vec<String> = report["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .map(|finding| {
            format!(
                "{}:{}",
                finding["path"].as_str().unwrap_or("?"),
                finding["line"]
            )
        })
        .collect();
    assert_eq!(places, ["core/src/other.rs:2"], "{report} {stderr}");
    assert_eq!(report["suppressed"], 1);
    assert!(!stderr.contains("names no check"), "{stderr}");
}

/// One `items`, one `reexports` and one `cfg` rule. The file that
/// [`graph_rules_lib`] writes has a violation of each, and a second violation of
/// the `items` rule in a macro.
const GRAPH_RULES: &str = r#"
[[workspace.metadata.fallow.boundaries.items]]
rule = "no-hidden"
from = ["core-lib"]
deny = ["core_lib::inner::hidden"]

[[workspace.metadata.fallow.boundaries.reexports]]
rule = "no_glob"
from = ["core-lib"]
deny = ["core_lib::facade"]

[[workspace.metadata.fallow.boundaries.cfg]]
rule = "miri-build"
builds = [["test"], ["test", "miri"]]
"#;

/// The library `core`, with `marker(rule)` on the line before each violation
/// of [`GRAPH_RULES`].
fn graph_rules_lib(marker: impl Fn(&str) -> String) -> String {
    format!(
        "pub mod inner {{\n    pub fn hidden() {{}}\n}}\n\
         pub mod facade {{\n    pub struct Item;\n}}\n\
         {}\npub use facade::*;\n\
         {}\nmacro_rules! hop {{\n    () => {{ pub use crate::inner::hidden; }};\n}}\n\
         pub fn used() {{\n{}\n    crate::inner::hidden();\n}}\n\
         #[cfg(all(test, not(miri)))]\nmod helpers {{\n    pub fn parse() {{}}\n}}\n\
         #[cfg(test)]\nmod checks {{\n    fn call() {{\n{}\n        crate::helpers::parse();\n    }}\n}}\n",
        marker("no_glob"),
        marker("no-hidden"),
        marker("no-hidden"),
        marker("miri-build"),
    )
}

#[test]
fn the_name_of_an_item_reexport_or_cfg_rule_works_in_a_comment_and_in_the_rules_table() {
    let plain = graph_rules_lib(|_| String::new());
    let dir = workspace(GRAPH_RULES, &[("core/src/lib.rs", &plain)]);
    let (report, stderr) = run(&dir, &["architecture", "--report-only"]);
    let mut kinds = findings(&report);
    kinds.sort();
    assert_eq!(
        kinds,
        [
            "cfg-path core/src/lib.rs",
            "glob-reexport core/src/lib.rs",
            "item-path core/src/lib.rs",
            "item-path core/src/lib.rs"
        ],
        "{report} {stderr}"
    );

    let marked = graph_rules_lib(|rule| format!("// fallow-ignore-next-line {rule}"));
    let dir = workspace(GRAPH_RULES, &[("core/src/lib.rs", &marked)]);
    let (report, stderr) = run(&dir, &["architecture", "--report-only"]);
    assert_eq!(findings(&report), Vec::<String>::new(), "{report}");
    assert_eq!(report["suppressed"], 4, "{report}");
    assert!(!stderr.contains("names no check"), "{stderr}");

    let levels = format!(
        "{GRAPH_RULES}\n[workspace.metadata.fallow.rules]\n\
         no-hidden = \"off\"\nno-glob = \"off\"\nmiri-build = \"off\"\n"
    );
    let dir = workspace(&levels, &[("core/src/lib.rs", &plain)]);
    let (report, _) = run(&dir, &["architecture", "--report-only"]);
    assert_eq!(report["total_issues"], 0, "{report}");
}

#[test]
fn a_narrowed_run_and_size_without_a_base_judge_no_stale_comment() {
    let core = "pub fn used() {}\n// fallow-ignore-next-line unnecessary_public\npub fn helper() {}\n// fallow-ignore-next-line grown-file\nfn f() {}\n";
    let dir = workspace("", &[("core/src/lib.rs", core)]);
    let (narrowed, _) = run(
        &dir,
        &["dead-code", "--only-rules", "dead-public", "--report-only"],
    );
    assert!(
        narrowed["sections"]["visibility"]
            .get("stale_suppressions")
            .is_none(),
        "{narrowed}"
    );
    let (check, _) = run(&dir, &["health", "--only-rules", "size", "--report-only"]);
    assert!(
        check["findings"]
            .as_array()
            .expect("findings is an array")
            .iter()
            .all(|finding| finding["rule"] != "stale-suppression"),
        "{check}"
    );
}

#[test]
fn a_run_judges_only_the_comments_of_the_rules_that_it_looks_for() {
    let core = "\
pub fn used() {}
// fallow-ignore-next-line visibility
fn a() {}
// fallow-ignore-next-line unnecessary-public
fn b() {}
// fallow-ignore-next-line unnecessary_restricted_visibility
fn c() {}
// fallow-ignore-next-line dead-public
fn d() {}
// fallow-ignore-next-line complexity-crap
fn e() {}
// fallow-ignore-next-line complexity, complexity-crap
fn f() {}
// fallow-ignore-next-line complexity
fn g() {}
";
    let dir = workspace(
        "\n[workspace.metadata.fallow.visibility]\nkinds = [\"dead-public\"]\n",
        &[("core/src/lib.rs", core)],
    );
    let stale_lines = |report: &Value| -> Vec<u64> {
        report["stale_suppressions"]
            .as_array()
            .map_or_default(|rows| rows.iter().filter_map(|row| row["line"].as_u64()).collect())
    };

    let (vis_doc, _) = run(
        &dir,
        &["dead-code", "--only-rules", "visibility", "--report-only"],
    );
    assert_eq!(
        stale_lines(&vis_doc["sections"]["visibility"]),
        [8],
        "{vis_doc}"
    );

    let check_lines: Vec<u64> = vis_doc["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .filter(|finding| finding["rule"] == "stale-suppression")
        .filter_map(|finding| finding["location"]["line"].as_u64())
        .collect();
    assert_eq!(check_lines, [8], "{vis_doc}");

    let (complexity, _) = run(
        &dir,
        &["health", "--only-rules", "complexity", "--report-only"],
    );
    assert_eq!(
        stale_lines(&complexity["sections"]["complexity"]),
        [14],
        "{complexity}"
    );

    // Listing every visibility kind still judges the check-level `visibility` comment.
    let all_kinds = workspace(
        "\n[workspace.metadata.fallow.visibility]\nkinds = [\"dead-public\", \"unnecessary-public\", \"unnecessary-restricted-visibility\"]\n",
        &[("core/src/lib.rs", core)],
    );
    let (vis_all, _) = run(
        &all_kinds,
        &["dead-code", "--only-rules", "visibility", "--report-only"],
    );
    assert_eq!(
        stale_lines(&vis_all["sections"]["visibility"]),
        [2, 4, 6, 8],
        "{vis_all}"
    );
}

#[test]
fn sarif_names_the_stale_suppression_rule() {
    let core = "pub fn used() {}\n// fallow-ignore-next-line visibility\nfn private() {}\n";
    let dir = workspace("", &[("core/src/lib.rs", core)]);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "sarif",
            "--quiet",
        ])
        .output()
        .expect("run the binary");
    let sarif: Value = serde_json::from_slice(&output.stdout).expect("SARIF is JSON");
    let rules = &sarif["runs"][0]["tool"]["driver"]["rules"];
    assert!(
        rules
            .as_array()
            .expect("rules is an array")
            .iter()
            .any(|rule| rule["id"] == "stale-suppression"),
        "{sarif}"
    );
}

#[test]
fn comment_in_a_skipped_package_is_not_stale() {
    let dir = workspace(
        "",
        &[
            ("core/src/lib.rs", "pub fn used() {}\n"),
            ("app/src/extra.rs", "// fallow-ignore-file unused-file\n"),
        ],
    );
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\n# fallow-ignore-next-line unused-dependency\ncore-lib = { path = \"../core\" }\n";
    write(dir.path(), "app/Cargo.toml", manifest);
    write(dir.path(), "app/src/main.rs", "fn main( {\n");

    let (deps_doc, _) = run(
        &dir,
        &["dead-code", "--only-rules", "deps", "--report-only"],
    );
    let deps = &deps_doc["sections"]["deps"];
    assert_eq!(deps["skipped"][0]["package"], "app", "{deps}");
    assert_eq!(deps["suppressed"], 0, "{deps}");
    assert!(deps.get("stale_suppressions").is_none(), "{deps}");

    let (files_doc, _) = run(
        &dir,
        &["dead-code", "--only-rules", "files", "--report-only"],
    );
    let files = &files_doc["sections"]["files"];
    assert_eq!(
        files["summary"]["skipped_packages"][0]["package"], "app",
        "{files}"
    );
    assert_eq!(files["suppressed"], 0, "{files}");
    assert!(files.get("stale_suppressions").is_none(), "{files}");
}
