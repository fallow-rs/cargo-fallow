//! Black-box tests of `cargo fallow api --base <REF>`.
//!
//! Each test writes a workspace to a temporary git repository with a base
//! commit on `main` and a head commit on a branch, and compares the two.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const BASE_LIB: &str = "pub mod shapes {
    pub struct Circle {
        pub radius: f64,
    }
    impl Circle {
        pub fn area(&self) -> f64 {
            self.radius * self.radius * 3.0
        }
        pub fn grow(&mut self, by: f64) {
            self.radius += by;
        }
    }
}
mod other {
    pub struct Circle;
    impl Circle {
        pub fn hidden_twin(&self) {}
    }
}
mod inner {
    pub struct Moved;
}
pub use inner::Moved;
pub fn keep(a: u8) -> u8 {
    a
}
pub fn gone() {}
pub fn reshaped(a: u8) -> u8 {
    a
}
#[doc(hidden)]
pub fn secret() {}
#[cfg(unix)]
pub fn per_os() {}
#[cfg(windows)]
pub fn per_os() {}
pub trait Draw {
    fn draw(&self);
}
";

const HEAD_LIB: &str = "pub mod shapes {
    pub struct Circle {
        pub radius: f64,
    }
    impl Circle {
        pub fn area(&self) -> f64 {
            self.radius * self.radius * 3.14
        }
    }
}
mod other {
    pub struct Circle;
    impl Circle {}
}
mod inner {
    pub struct Moved;
}
pub fn keep(a: u8) -> u8 {
    a + 1
}
pub fn reshaped(a: u16) -> u8 {
    a as u8
}
pub fn fresh() {}
#[cfg(unix)]
pub fn per_os() {}
pub trait Draw {
    fn draw(&self);
    fn outline(&self) {}
}
";

struct Repo {
    dir: TempDir,
}

impl Repo {
    /// A repository with the base commit on `main` and the head commit on
    /// `feature`. `head_version` is the version of `demo` at HEAD.
    fn new(head_version: &str) -> Self {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let repo = Self { dir };
        repo.write_workspace(BASE_LIB, "0.3.1", &["serde", "fast"], true);
        repo.git(&["init", "-q"]);
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "base"]);
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.write_workspace(HEAD_LIB, head_version, &["fast"], false);
        fs::create_dir_all(repo.root().join("fresh/src")).expect("create fresh");
        fs::write(
            repo.root().join("fresh/Cargo.toml"),
            "[package]\nname = \"fresh\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("write fresh");
        fs::write(repo.root().join("fresh/src/lib.rs"), "pub fn hello() {}\n").expect("write lib");
        let manifest = repo.root().join("Cargo.toml");
        let text = fs::read_to_string(&manifest).expect("read the manifest");
        fs::write(
            &manifest,
            text.replace("\"internal\"]", "\"internal\", \"fresh\"]"),
        )
        .expect("write the manifest");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "head"]);
        repo
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn write_workspace(&self, lib: &str, version: &str, features: &[&str], legacy: bool) {
        let root = self.root();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"demo\", \"legacy\", \"internal\"]\nresolver = \"3\"\n",
        )
        .expect("write the root manifest");
        let mut table = String::from("[features]\n");
        for feature in features {
            let _ = writeln!(table, "{feature} = []");
        }
        package(root, "demo", version, "", &table, lib);
        // `legacy` is published at the base and `publish = false` at HEAD.
        let publish = if legacy { "" } else { "publish = false\n" };
        package(root, "legacy", "1.0.0", publish, "", "pub fn old() {}\n");
        package(
            root,
            "internal",
            "0.1.0",
            "publish = false\n",
            "",
            "pub fn inside() {}\n",
        );
    }

    fn git(&self, args: &[&str]) {
        let output = StdCommand::new("git")
            .current_dir(self.root())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("find the binary")
            .current_dir(self.root())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .arg("fallow")
            .args(args)
            .arg("--quiet")
            .output()
            .expect("run cargo-fallow");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let mut all = args.to_vec();
        all.extend(["--format", "json"]);
        let (code, stdout) = self.run(&all);
        let value = serde_json::from_str(&stdout).expect("the output is JSON");
        (code, value)
    }
}

fn package(root: &Path, name: &str, version: &str, publish: &str, features: &str, lib: &str) {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n{publish}\n{features}"
        ),
    )
    .expect("write a manifest");
    fs::write(dir.join("src/lib.rs"), lib).expect("write lib.rs");
}

/// `(crate, change, path)` of each finding, sorted.
fn changes(report: &Value) -> Vec<(String, String, String)> {
    let mut found: Vec<(String, String, String)> = report["findings"]
        .as_array()
        .expect("a findings list")
        .iter()
        .map(|finding| {
            let text = |key: &str| finding[key].as_str().unwrap_or_default().to_owned();
            (text("crate"), text("change"), text("path"))
        })
        .collect();
    found.sort();
    found
}

fn entry(krate: &str, change: &str, path: &str) -> (String, String, String) {
    (krate.to_owned(), change.to_owned(), path.to_owned())
}

#[test]
fn api_reports_the_changes_of_each_published_library() {
    let repo = Repo::new("0.3.2");
    let (code, report) = repo.json(&["api", "--base", "main"]);
    assert_eq!(code, 0, "{report:#}");
    let mut expected = vec![
        entry("demo", "added", "demo::Draw::outline"),
        entry("demo", "added", "demo::fresh"),
        entry("demo", "changed", "demo::per_os"),
        entry("demo", "changed", "demo::reshaped"),
        entry("demo", "feature-removed", "serde"),
        entry("demo", "removed", "demo::Moved"),
        entry("demo", "removed", "demo::gone"),
        entry("demo", "removed", "demo::shapes::Circle::grow"),
        entry("fresh", "crate-added", "fresh"),
        entry("legacy", "crate-removed", "legacy"),
    ];
    expected.sort();
    assert_eq!(changes(&report), expected, "{report:#}");
    let reshaped = report["findings"]
        .as_array()
        .and_then(|all| all.iter().find(|f| f["path"] == "demo::reshaped"))
        .expect("the reshaped finding");
    assert_eq!(reshaped["item_kind"], "function");
    assert_eq!(reshaped["before"], "pub fn reshaped ( u8 ) -> u8");
    assert_eq!(reshaped["after"], "pub fn reshaped ( u16 ) -> u8");
    assert_eq!(reshaped["file"], "demo/src/lib.rs");
    assert_eq!(reshaped["version_base"], "0.3.1");
    assert_eq!(reshaped["version_head"], "0.3.2");
    let summary = &report["summary"];
    assert_eq!(summary["base"], "main");
    assert_eq!(summary["crates"], 3);
    assert_eq!(summary["added"], 3);
    assert_eq!(summary["removed"], 5);
    assert_eq!(summary["changed"], 2);
    assert_eq!(summary["merge_base"].as_str().map(str::len), Some(40));
    // The breaking part of 0.3.x is the minor version, which did not change.
    let gate = &report["gate_outcomes"]["api-removals"];
    assert_eq!(gate["status"], "fail", "{report:#}");
    assert_eq!(gate["observed"], 5.0, "{report:#}");
    let (code, _) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 1);
}

#[test]
fn a_breaking_version_bump_lets_the_removals_pass_the_gate() {
    let repo = Repo::new("0.4.0");
    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    // `legacy` is gone from the published crates, which no bump covers.
    assert_eq!(
        report["gate_outcomes"]["api-removals"]["observed"], 1.0,
        "{report:#}"
    );
    assert_eq!(code, 1);
    let (code, report) = repo.json(&["api", "--base", "main", "-p", "demo", "--fail-on-issues"]);
    assert_eq!(code, 0, "{report:#}");
}

#[test]
fn a_missing_base_exits_2_and_check_does_not_run_api() {
    let repo = Repo::new("0.3.2");
    let (code, report) = repo.json(&["api", "--base", "nothing"]);
    assert_eq!(code, 2);
    assert_eq!(report["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
    let (_, report) = repo.json(&["check", "--skip", "deps"]);
    assert!(report["sections"].get("api").is_none(), "{report:#}");
}

#[test]
fn a_shallow_clone_without_the_merge_base_names_the_fetch_depth() {
    let repo = Repo::new("0.3.2");
    let clone = tempfile::tempdir().expect("create a temporary directory");
    let url = format!("file://{}", repo.root().display());
    let output = StdCommand::new("git")
        .args(["clone", "-q", "--depth", "1", "--no-single-branch", &url])
        .arg(clone.path().join("c"))
        .output()
        .expect("run git clone");
    assert!(output.status.success(), "{output:?}");
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(clone.path().join("c"))
        .args([
            "fallow",
            "api",
            "--base",
            "origin/main",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run cargo-fallow");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(output.status.code(), Some(2), "{report:#}");
    assert!(
        report["help"]
            .as_str()
            .is_some_and(|help| help.contains("fetch-depth: 0")),
        "{report:#}"
    );
}

#[test]
fn sarif_has_no_added_result_and_a_removed_item_points_to_its_module() {
    let repo = Repo::new("0.3.2");
    let (_, sarif) = repo.run(&["api", "--base", "main", "--format", "sarif"]);
    let sarif: Value = serde_json::from_str(&sarif).expect("SARIF is JSON");
    let results = sarif["runs"][0]["results"].as_array().expect("results");
    assert_eq!(results.len(), 7, "{sarif:#}");
    let gone = results
        .iter()
        .find(|result| {
            result["message"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("demo::gone"))
        })
        .expect("the removed function");
    let location = &gone["locations"][0]["physicalLocation"]["artifactLocation"]["uri"];
    assert_eq!(location, "demo/src/lib.rs");
    let legacy = results
        .iter()
        .find(|result| {
            result["message"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("legacy"))
        })
        .expect("the removed crate");
    let location = &legacy["locations"][0]["physicalLocation"]["artifactLocation"]["uri"];
    assert_eq!(location, "legacy/Cargo.toml");
    let (_, human) = repo.run(&["api", "--base", "main"]);
    assert!(human.contains("3 added"), "{human}");
}

#[test]
fn a_glob_cycle_a_hidden_reexport_and_a_rename_give_no_extra_finding() {
    let repo = Repo::new("0.3.2");
    let lib = repo.root().join("demo/src/lib.rs");
    let head = fs::read_to_string(&lib).expect("read lib.rs");
    // The base of this branch is the HEAD of the fixture.
    repo.git(&["checkout", "-q", "-b", "second"]);
    let base = format!(
        "{head}pub mod cycle {{\n    pub use super::*;\n    pub fn inner<T>(value: T) -> T {{\n        #[doc(hidden)]\n        pub use crate::inner::Moved as BlockHidden;\n        pub use crate::inner::Moved as BlockPublic;\n        value\n    }}\n}}\n#[doc(hidden)]\npub use inner::Moved as HiddenMoved;\nfeature! {{\n#[doc(hidden)]\npub use inner::Moved as HiddenToo;\n}}\n"
    );
    fs::write(&lib, &base).expect("write lib.rs");
    repo.git(&["commit", "-q", "-am", "base 2"]);
    repo.git(&["checkout", "-q", "-b", "third"]);
    let renamed = base
        .replace(
            "pub fn inner<T>(value: T) -> T",
            "pub fn inner<U>(other: U) -> U",
        )
        .replace("pub fn fresh() {}\n", "")
        .replace("#[doc(hidden)]\npub use inner::Moved as HiddenMoved;\n", "")
        .replace(
            "        #[doc(hidden)]\n        pub use crate::inner::Moved as BlockHidden;\n        pub use crate::inner::Moved as BlockPublic;\n",
            "",
        )
        .replace(
            "feature! {\n#[doc(hidden)]\npub use inner::Moved as HiddenToo;\n}\n",
            "",
        );
    fs::write(&lib, renamed).expect("write lib.rs");
    repo.git(&["commit", "-q", "-am", "head 2"]);
    let (_, report) = repo.json(&["api", "--base", "second"]);
    // Only `fresh` is gone. A glob that points back up the walk adds no path,
    // so the removal counts one time.
    assert_eq!(
        changes(&report),
        [entry("demo", "removed", "demo::fresh")],
        "{report:#}"
    );
}

#[test]
fn a_baseline_flag_is_an_error() {
    let repo = Repo::new("0.3.2");
    let (code, report) = repo.json(&["api", "--base", "main", "--save-baseline", "b.json"]);
    assert_eq!(code, 2, "{report:#}");
    assert_eq!(report["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
}

#[test]
fn a_rule_set_to_off_removes_its_findings() {
    let repo = Repo::new("0.3.2");
    let manifest = repo.root().join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("read the manifest");
    fs::write(
        &manifest,
        format!("{text}\n[workspace.metadata.fallow.rules]\napi-addition = \"off\"\napi-change = \"off\"\n"),
    )
    .expect("write the manifest");
    let (_, report) = repo.json(&["api", "--base", "main"]);
    let kinds: BTreeSet<String> = changes(&report)
        .into_iter()
        .map(|(_, change, _)| change)
        .collect();
    assert!(
        !kinds.contains("added") && !kinds.contains("changed"),
        "{report:#}"
    );
    assert!(kinds.contains("removed"), "{report:#}");
}

/// With `public-crates`, `api` reads only the libraries that the list names,
/// so the removals of the unlisted `demo` give no finding. These are
/// the libraries that `visibility` treats as an external API. A library
/// with `publish = false` in the list counts too.
#[test]
fn public_crates_selects_the_libraries_of_api() {
    let repo = Repo::new("0.3.2");
    let manifest = repo.root().join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("read the manifest");
    let with = |list: &str| {
        fs::write(
            &manifest,
            format!("{text}\n[workspace.metadata.fallow.visibility]\npublic-crates = [{list}]\n"),
        )
        .expect("write the manifest");
    };
    with("\"fresh\", \"internal\"");
    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("fresh", "crate-added", "fresh")],
        "{report:#}"
    );
    assert_eq!(report["summary"]["crates"], 2, "{report:#}");
    with("\"nothing-*\"");
    let (code, report) = repo.json(&["api", "--base", "main"]);
    assert_eq!(code, 2, "{report:#}");
    assert_eq!(report["code"], "CARGO_FALLOW_INVALID_CONFIG", "{report:#}");
}

/// A library that a change deletes together with its name in
/// `public-crates` still gives `crate-removed`: the list of the base adds its
/// names.
#[test]
fn a_library_removed_with_its_public_crates_name_is_crate_removed() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root().to_path_buf();
    let write_root = |members: &str, list: &str| {
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[workspace]\nmembers = [{members}]\nresolver = \"3\"\n\n[workspace.metadata.fallow.visibility]\npublic-crates = [{list}]\n"
            ),
        )
        .expect("write the root manifest");
    };
    write_root("\"a\", \"b\"", "\"a\", \"b\"");
    package(&root, "a", "0.1.0", "", "", "pub fn a() {}\n");
    package(&root, "b", "0.1.0", "", "", "pub fn b() {}\n");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    fs::remove_dir_all(root.join("b")).expect("remove b");
    write_root("\"a\"", "\"a\"");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "head"]);
    let (code, report) = repo.json(&["api", "--base", "main"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("b", "crate-removed", "b")],
        "{report:#}"
    );
}

/// `exclude-crates` adds a library without `public-crates`, as for
/// `visibility`. `--public-crate` replaces the list, and `--all-published`
/// reads each library that a registry can publish.
#[test]
fn the_flags_and_exclude_crates_select_the_libraries() {
    let repo = Repo::new("0.3.2");
    let manifest = repo.root().join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("read the manifest");
    fs::write(
        &manifest,
        format!(
            "{text}\n[workspace.metadata.fallow.visibility]\nexclude-crates = [\"internal\"]\n"
        ),
    )
    .expect("write the manifest");
    let crates = |args: &[&str]| -> Value {
        let mut all = vec!["api", "--base", "main"];
        all.extend_from_slice(args);
        let (code, report) = repo.json(&all);
        assert_eq!(code, 0, "{report:#}");
        report["summary"]["crates"].clone()
    };
    assert_eq!(crates(&[]), 4);
    assert_eq!(crates(&["--all-published"]), 3);
    assert_eq!(
        crates(&["--public-crate", "fresh"]),
        2,
        "fresh and the excluded internal"
    );
    let (code, _) = repo.json(&[
        "api",
        "--base",
        "main",
        "--public-crate",
        "fresh",
        "--all-published",
    ]);
    assert_eq!(code, 2);
}

/// A function whose sum is too deep for the parser.
fn too_deep() -> String {
    format!("pub fn deep() -> u32 {{ 1{} }}\n", " + 1".repeat(20_000))
}

/// The packages of `summary.skipped_packages`.
fn skipped(report: &Value) -> Vec<&str> {
    report["summary"]["skipped_packages"]
        .as_array()
        .expect("a list of skipped packages")
        .iter()
        .filter_map(|entry| entry["package"].as_str())
        .collect()
}

/// The command cannot see the items of a file that does not parse, so it does
/// not compare the library of that file. The other libraries keep their
/// findings, also a library that uses the skipped one only in its tests.
#[test]
fn an_unread_file_at_head_gives_no_removal() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"demo\", \"other\"]\nresolver = \"3\"\n",
    )
    .expect("write the root manifest");
    package(root, "demo", "0.1.0", "", "", "pub mod deep;\n");
    let dev = "[dev-dependencies]\ndemo = { path = \"../demo\" }\n";
    package(root, "other", "0.1.0", "", dev, "pub fn dropped() {}\n");
    let deep = root.join("demo/src/deep.rs");
    fs::write(&deep, "pub fn gone() {}\n").expect("write deep.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    fs::write(&deep, format!("pub fn gone() {{}}\n{}", too_deep())).expect("write deep.rs");
    fs::write(root.join("other/src/lib.rs"), "").expect("write lib.rs");
    repo.git(&["commit", "-q", "-am", "head"]);

    let demo = ["api", "--base", "main", "-p", "demo", "--fail-on-issues"];
    let (code, report) = repo.json(&demo);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(changes(&report), [], "{report:#}");
    assert_eq!(skipped(&report), ["demo"], "{report:#}");
    let reason = report["summary"]["skipped_packages"][0]["reason"]
        .as_str()
        .expect("a reason");
    assert!(reason.contains("demo/src/deep.rs"), "{reason}");
    let (_, human) = repo.run(&demo);
    assert!(human.contains("skipped package demo: "), "{human}");
    assert!(!human.contains("No API change"), "{human}");

    let (code, report) = repo.json(&["api", "--base", "main", "-p", "other", "--fail-on-issues"]);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("other", "removed", "other::dropped")],
        "{report:#}"
    );
    assert!(skipped(&report).is_empty(), "{report:#}");

    // Only the base of this branch has the file that does not parse. The
    // command cannot know that `gone` is not a new item.
    repo.git(&["checkout", "-q", "-b", "repaired"]);
    fs::write(&deep, "pub fn gone() {}\n").expect("write deep.rs");
    repo.git(&["commit", "-q", "-am", "repair"]);
    let (_, report) = repo.json(&["api", "--base", "feature"]);
    assert_eq!(changes(&report), [], "{report:#}");
    assert_eq!(skipped(&report), ["demo"], "{report:#}");
    let reason = report["summary"]["skipped_packages"][0]["reason"].as_str();
    assert!(
        reason.is_some_and(|text| text.starts_with("at the merge base, ")),
        "{report:#}"
    );
}

/// Unix only: the test takes the access away with a file mode.
#[cfg(unix)]
#[test]
fn a_module_in_an_inaccessible_folder_gives_no_removal() {
    use std::os::unix::fs::PermissionsExt;

    struct Restore<'a>(&'a Path, fs::Permissions);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            fs::set_permissions(self.0, self.1.clone()).expect("restore access to the folder");
        }
    }

    let repo = Repo {
        dir: tempfile::tempdir().expect("create a temporary directory"),
    };
    fs::write(
        repo.root().join("Cargo.toml"),
        "[workspace]\nmembers = [\"demo\"]\nresolver = \"3\"\n",
    )
    .expect("write the root manifest");
    package(repo.root(), "demo", "0.1.0", "", "", "pub mod private;\n");
    let folder = repo.root().join("demo/src/private");
    let module = folder.join("mod.rs");
    fs::create_dir(&folder).expect("create the module folder");
    fs::write(&module, "pub fn keep() {}\n").expect("write the module");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);

    let args = ["api", "--base", "main", "--fail-on-issues"];
    let restore = Restore(
        &folder,
        folder.metadata().expect("read the mode").permissions(),
    );
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o600)).expect("restrict the folder");
    match module.metadata() {
        Ok(_) => return, // A privileged user can still access the file.
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
    }
    let (code, report) = repo.json(&args);
    drop(restore);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(skipped(&report), ["demo"], "{report:#}");
    assert_eq!(report["summary"]["removed"], 0, "{report:#}");
    let reason = report["summary"]["skipped_packages"][0]["reason"].as_str();
    assert!(
        reason.is_some_and(|text| text.contains("src/private/mod.rs")),
        "{report:#}"
    );

    fs::write(&module, "").expect("remove the public function");
    let (code, report) = repo.json(&args);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("demo", "removed", "demo::private::keep")]
    );
}

/// A library re-exports the items of its dependencies, so an unread file of a
/// dependency skips the library too. The findings of the manifests stay.
#[test]
fn an_unread_file_of_a_dependency_keeps_the_manifest_findings() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"demo\", \"middle\", \"core\", \"legacy\"]\nresolver = \"3\"\n",
    )
    .expect("write the root manifest");
    let private = "publish = false\n";
    let write_demo = |features: &str| {
        let table = format!("[dependencies]\nmiddle = {{ path = \"../middle\" }}\n{features}");
        package(root, "demo", "0.1.0", "", &table, "pub use middle::*;\n");
    };
    write_demo("[features]\nfast = []\n");
    package(
        root,
        "middle",
        "0.1.0",
        private,
        "[dependencies]\ncore-items = { path = \"../core\", package = \"core\" }\n",
        "pub use core_items::*;\n",
    );
    package(root, "core", "0.1.0", private, "", "pub fn gone() {}\n");
    package(root, "legacy", "0.1.0", "", "", "pub fn old() {}\n");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    write_demo("");
    package(root, "legacy", "0.1.0", private, "", "pub fn old() {}\n");
    fs::write(
        root.join("core/src/lib.rs"),
        format!("pub fn gone() {{}}\n{}", too_deep()),
    )
    .expect("write lib.rs");
    repo.git(&["commit", "-q", "-am", "head"]);

    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [
            entry("demo", "feature-removed", "fast"),
            entry("legacy", "crate-removed", "legacy"),
        ],
        "{report:#}"
    );
    assert_eq!(skipped(&report), ["demo"], "{report:#}");
}

#[test]
fn an_unread_member_only_skips_its_dependents() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"direct\", \"patched\", \"itoa\"]\nresolver = \"3\"\n\
         [patch.crates-io]\nitoa = { path = \"itoa\" }\n",
    )
    .expect("write the root manifest");
    package(
        root,
        "itoa",
        "0.1.0",
        "publish = false\n",
        "",
        "pub fn local() {}\n",
    );
    for (name, dependency) in [
        ("app", "itoa = \"1.0\""),
        (
            "direct",
            "local = { package = \"itoa\", path = \"../itoa\" }",
        ),
        (
            "patched",
            "local = { package = \"itoa\", version = \"=0.1.0\" }",
        ),
    ] {
        let table = format!("[dependencies]\n{dependency}\n");
        package(root, name, "0.1.0", "", &table, "pub fn removed() {}\n");
    }
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    fs::write(root.join("itoa/src/lib.rs"), too_deep()).expect("write itoa");
    fs::write(root.join("app/src/lib.rs"), "").expect("write app");

    let (code, report) = repo.json(&["api", "--base", "HEAD", "--offline"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(skipped(&report), ["direct", "patched"], "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("app", "removed", "app::removed")],
        "{report:#}"
    );
}

/// `api` reads only the selected libraries and the libraries that they depend
/// on. No selected library can call the exported macro of `macros` here, so the
/// `mod` declaration in that macro adds no file and no path.
#[test]
fn an_exported_macro_counts_only_for_a_library_that_can_call_it() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"demo\", \"macros\"]\nresolver = \"3\"\n",
    )
    .expect("write the root manifest");
    let lib = "local! {}\npub fn kept() {}\npub use kept as alias;\n";
    package(
        root,
        "demo",
        "0.1.0",
        "",
        "",
        &format!("{lib}pub fn gone() {{}}\n"),
    );
    let exported = "#[macro_export]\nmacro_rules! local { () => { mod deep; pub use deep::*; }; }\n#[macro_export]\nmacro_rules! kept { () => {}; }\n";
    package(root, "macros", "0.1.0", "publish = false\n", "", exported);
    // `demo` does not declare this file. The parser cannot read it.
    fs::write(root.join("demo/src/deep.rs"), too_deep()).expect("write deep.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    fs::write(root.join("demo/src/lib.rs"), lib).expect("write lib.rs");
    repo.git(&["commit", "-q", "-am", "head"]);

    let (_, report) = repo.json(&["api", "--base", "main"]);
    assert!(skipped(&report).is_empty(), "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("demo", "removed", "demo::gone")],
        "{report:#}"
    );

    // With the dependency, the call can be the exported macro.
    let depends = "[dependencies]\nmacros = { path = \"../macros\" }\n";
    package(root, "demo", "0.1.0", "", depends, lib);
    repo.git(&["commit", "-q", "-am", "depend on macros"]);
    let (_, report) = repo.json(&["api", "--base", "main"]);
    assert_eq!(skipped(&report), ["demo"], "{report:#}");
}

/// Both trees use the libraries of either tree. `other` has a hidden local
/// module with the name of `demo`, so its `impl` block counts for the type of
/// `demo`. When `demo` drops the dependency, the block must count at HEAD too.
#[test]
fn a_dropped_dependency_removes_no_item_of_an_unchanged_library() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"demo\", \"other\"]\nresolver = \"3\"\n",
    )
    .expect("write the root manifest");
    let lib = "pub struct Widget;\npub fn gone() {}\n";
    let depends = "[dependencies]\nother = { path = \"../other\" }\n";
    package(root, "demo", "0.1.0", "", depends, lib);
    package(
        root,
        "other",
        "0.1.0",
        "publish = false\n",
        "[dev-dependencies]\ndemo = { path = \"../demo\" }\n",
        "include!(\"local.rs\");\nimpl demo::Widget {\n    pub fn local(&self) {}\n}\n",
    );
    fs::write(
        root.join("other/src/local.rs"),
        "mod demo { pub struct Widget; }\n",
    )
    .expect("write local.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    package(root, "demo", "0.1.0", "", "", "pub struct Widget;\n");
    repo.git(&["commit", "-q", "-am", "head"]);

    let (_, report) = repo.json(&["api", "--base", "main"]);
    let removed: Vec<_> = changes(&report)
        .into_iter()
        .filter(|(_, change, _)| change == "removed")
        .collect();
    assert_eq!(
        removed,
        [entry("demo", "removed", "demo::gone")],
        "{report:#}"
    );
}

#[test]
fn moving_an_item_into_a_literal_include_file_is_not_a_removal() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(root.join("src/lib.rs"), "pub fn kept() {}\n").expect("write lib.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    fs::write(root.join("src/lib.rs"), "include!(\"part.rs\");\n").expect("write lib.rs");
    fs::write(root.join("src/part.rs"), "pub fn kept() {}\n").expect("write part.rs");

    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 0, "{report:#}");
    assert!(changes(&report).is_empty(), "{report:#}");
}

#[test]
fn unresolvable_include_holds_removals_only_when_new_or_changed() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(
        root.join("src/lib.rs"),
        "pub fn moved() {}\npub fn gone() {}\n",
    )
    .expect("write lib.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);

    // Case 1: a new unresolvable include! holds removals conservatively.
    fs::write(
        root.join("src/lib.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n",
    )
    .expect("write lib.rs");
    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["summary"]["removed"], 0, "{report:#}");

    // Case 2: an unchanged unresolvable include! in both trees keeps reporting
    // genuine removals of other items, even when lines above it shift.
    fs::write(
        root.join("src/lib.rs"),
        "pub fn gone() {}\ninclude!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\npub fn kept() {}\n",
    )
    .expect("write lib.rs");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "with-gen"]);
    repo.git(&["branch", "-f", "with-gen"]);
    fs::write(
        root.join("src/lib.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\npub fn kept() {}\n",
    )
    .expect("write lib.rs");
    let (code, report) = repo.json(&["api", "--base", "with-gen", "--fail-on-issues"]);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("app", "removed", "app::gone")],
        "{report:#}"
    );
}

#[test]
fn reexport_through_alias_in_include_file_reports_removal() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(
        root.join("src/lib.rs"),
        "include!(\"imports.rs\");\nmod inner { pub mod sub { pub fn gone() {} pub fn kept() {} } }\npub use facade::sub::*;\n",
    )
    .expect("write lib.rs");
    fs::write(root.join("src/imports.rs"), "use inner as facade;\n").expect("write imports.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    fs::write(
        root.join("src/lib.rs"),
        "include!(\"imports.rs\");\nmod inner { pub mod sub { pub fn kept() {} } }\npub use facade::sub::*;\n",
    )
    .expect("write lib.rs");

    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("demo", "removed", "demo::gone")],
        "{report:#}"
    );
}

#[test]
fn cyclic_include_files_terminate_without_looping() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(root.join("src/lib.rs"), "include!(\"a.rs\");\n").expect("write lib.rs");
    fs::write(
        root.join("src/a.rs"),
        "include!(\"b.rs\");\npub fn from_a() {}\n",
    )
    .expect("write a.rs");
    fs::write(
        root.join("src/b.rs"),
        "include!(\"a.rs\");\npub fn from_b() {}\n",
    )
    .expect("write b.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    fs::write(root.join("src/b.rs"), "include!(\"a.rs\");\n").expect("write b.rs");

    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [entry("app", "removed", "app::from_b")],
        "{report:#}"
    );
}

#[test]
fn include_edge_cases_for_modules_non_rs_and_opaque_calls() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let repo = Repo { dir };
    let root = repo.root();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(
        root.join("src/lib.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/a.rs\")); include!(concat!(env!(\"OUT_DIR\"), \"/b.rs\"));\n\
         include!(\"part.in\");\n\
         pub mod inner;\n\
         pub fn value() -> i32 { 1 }\n\
         pub fn gone() {}\n",
    )
    .expect("write lib.rs");
    fs::write(
        root.join("src/part.in"),
        "pub fn from_in() {}\npub fn gone_in() {}\n",
    )
    .expect("write part.in");
    fs::write(root.join("src/inner.rs"), "pub fn inside() {}\n").expect("write inner.rs");
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "base"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);

    // Split the two generated includes across lines, move `pub mod inner;` into
    // `part.rs`, add an expression-position `include!` and a `#[cfg(test)]`
    // generated `include!`, and remove `gone` and `gone_in`.
    fs::write(
        root.join("src/lib.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));\n\
         include!(concat!(env!(\"OUT_DIR\"), \"/b.rs\"));\n\
         include!(\"part.in\");\n\
         include!(\"part.rs\",);\n\
         #[cfg(test)]\n\
         include!(concat!(env!(\"OUT_DIR\"), \"/test_gen.rs\"));\n\
         pub fn value() -> i32 { include!(\"expr.rs\") }\n",
    )
    .expect("write lib.rs");
    fs::write(root.join("src/part.rs"), "pub mod inner;\n").expect("write part.rs");
    fs::write(root.join("src/part.in"), "pub fn from_in() {}\n").expect("write part.in");
    fs::write(root.join("src/expr.rs"), "1\n").expect("write expr.rs");

    let (code, report) = repo.json(&["api", "--base", "main", "--fail-on-issues"]);
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(
        changes(&report),
        [
            entry("app", "removed", "app::gone"),
            entry("app", "removed", "app::gone_in"),
        ],
        "{report:#}"
    );
}
