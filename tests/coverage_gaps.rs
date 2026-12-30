//! Integration tests for `health --coverage-gaps`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{Value, json};

fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("a file has a folder")).expect("make the folder");
        fs::write(full, text).expect("write the file");
    }
}

fn run(root: &Path, args: &[&str]) -> (i32, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["fallow", "health", "--quiet"])
        .args(args)
        .output()
        .expect("run the binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).expect("the output is UTF-8"),
    )
}

fn json(root: &Path, args: &[&str]) -> (i32, Value) {
    let (code, text) = run(root, &[&["--format", "json"], args].concat());
    let value = serde_json::from_str(&text).unwrap_or_else(|err| panic!("{err}: {text}"));
    (code, value)
}

/// The rule and the place of each coverage gap.
fn gaps(report: &Value) -> Vec<String> {
    report["sections"]["coverage-gaps"]["findings"]
        .as_array()
        .expect("the section has findings")
        .iter()
        .map(|finding| {
            format!(
                "{} {} {}",
                finding["rule"].as_str().unwrap_or("?"),
                finding["path"].as_str().unwrap_or("?"),
                finding["export"].as_str().unwrap_or("-"),
            )
        })
        .collect()
}

const MANIFEST: &str = "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";

/// A library with one tested file, one file that no test reaches, and one
/// value whose operator runs with no name in the test.
fn library(root: &Path) {
    write(
        root,
        &[
            ("Cargo.toml", MANIFEST),
            (
                "src/lib.rs",
                "pub mod export;\npub mod shape;\n\n\
                 pub fn encode(value: u8) -> u8 {\n    helper(value)\n}\n\n\
                 fn helper(value: u8) -> u8 {\n    value.wrapping_add(1)\n}\n\n\
                 pub fn decode(value: u8) -> u8 {\n    value.wrapping_sub(1)\n}\n\n\
                 #[cfg(test)]\nmod tests {\n    #[test]\n    fn encodes() {\n        \
                 assert_eq!(super::encode(1), 2);\n    }\n}\n",
            ),
            (
                "src/export.rs",
                "pub fn write() -> u8 {\n    inner()\n}\n\nfn inner() -> u8 {\n    7\n}\n",
            ),
            (
                "src/shape.rs",
                "pub struct Shape(pub u8);\n\n\
                 impl std::ops::Add for Shape {\n    type Output = Self;\n    \
                 fn add(self, other: Self) -> Self {\n        Self(sum(self.0, other.0))\n    }\n}\n\n\
                 pub fn sum(a: u8, b: u8) -> u8 {\n    a.wrapping_add(b)\n}\n",
            ),
            (
                "tests/shape.rs",
                "use core::shape::Shape;\n\n#[test]\nfn adds() {\n    \
                 assert_eq!((Shape(1) + Shape(2)).0, 3);\n}\n",
            ),
        ],
    );
}

#[test]
fn the_module_graph_finds_the_code_that_no_test_reaches() {
    let dir = tempfile::tempdir().expect("make a folder");
    library(dir.path());
    let (code, report) = json(dir.path(), &["--coverage-gaps"]);
    assert_eq!(code, 0, "a warning does not fail the run");
    assert_eq!(
        gaps(&report),
        [
            "untested-file src/export.rs -",
            "untested-export src/lib.rs decode"
        ]
    );
    let summary = &report["sections"]["coverage-gaps"]["summary"];
    assert_eq!(
        *summary,
        json!({
            "source": "static",
            "runtime_files": 3,
            "covered_files": 2,
            "file_coverage_pct": 66.7,
            "untested_files": 1,
            "untested_exports": 1,
            "undecided_files": 0,
            "undecided_packages": [],
        })
    );
    let gate = &report["gate_outcomes"]["health-coverage-gaps"];
    assert_eq!(
        (&gate["status"], &gate["enforced"]),
        (&json!("pass"), &json!(true))
    );

    let (code, report) = json(dir.path(), &["--coverage-gaps", "--fail-on-findings"]);
    assert_eq!(code, 1);
    assert_eq!(
        report["gate_outcomes"]["health-coverage-gaps"]["status"],
        "fail"
    );

    let (code, report) = json(dir.path(), &[]);
    assert_eq!(code, 0);
    assert!(
        report["sections"]["coverage-gaps"].is_null(),
        "the check is opt-in"
    );
    assert!(report["gate_outcomes"]["health-coverage-gaps"].is_null());
}

/// serde calls `codec::deserialize` through the module name in the attribute.
#[test]
fn a_module_in_an_attribute_gives_credit_to_its_functions() {
    let dir = tempfile::tempdir().expect("make a folder");
    write(
        dir.path(),
        &[
            ("Cargo.toml", MANIFEST),
            (
                "src/lib.rs",
                "pub mod codec;\npub mod idle;\n\n\
                 #[derive(serde::Deserialize)]\npub struct Config {\n    \
                 #[serde(with = \"codec\")]\n    pub value: u8,\n}\n\n\
                 #[cfg(test)]\nmod tests {\n    #[test]\n    fn reads() {\n        \
                 let _: Option<super::Config> = None;\n    }\n}\n",
            ),
            ("src/codec.rs", "pub fn deserialize() -> u8 {\n    1\n}\n"),
            ("src/idle.rs", "pub fn deserialize() -> u8 {\n    2\n}\n"),
        ],
    );
    let (_, report) = json(dir.path(), &["--coverage-gaps"]);
    assert_eq!(gaps(&report), ["untested-file src/idle.rs -"]);
}

#[test]
fn the_lcov_data_decides_over_the_module_graph() {
    let dir = tempfile::tempdir().expect("make a folder");
    library(dir.path());
    // The data shows a run of `decode`, no run of `encode`, and no line of
    // `src/shape.rs`.
    write(
        dir.path(),
        &[(
            "lcov.info",
            "SF:src/lib.rs\nDA:4,0\nDA:5,0\nDA:6,0\nDA:8,1\nDA:9,1\nDA:12,2\nDA:13,2\nend_of_record\n\
             SF:src/export.rs\nDA:1,0\nDA:2,0\nDA:5,0\nDA:6,0\nend_of_record\n",
        )],
    );
    let (_, report) = json(dir.path(), &["--coverage-gaps", "--coverage", "lcov.info"]);
    assert_eq!(
        gaps(&report),
        [
            "untested-file src/export.rs -",
            "untested-export src/lib.rs encode"
        ]
    );
    let summary = &report["sections"]["coverage-gaps"]["summary"];
    assert_eq!(summary["source"], "lcov");
    assert_eq!(summary["undecided_files"], 1, "`src/shape.rs` has no data");
    assert_eq!(summary["file_coverage_pct"], 50.0);
}

#[test]
fn code_outside_the_module_graph_gives_credit() {
    let dir = tempfile::tempdir().expect("make a folder");
    library(dir.path());
    write(
        dir.path(),
        &[(
            "tests/generated.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/cases.rs\"));\n",
        )],
    );
    let (_, report) = json(dir.path(), &["--coverage-gaps"]);
    assert_eq!(gaps(&report), [""; 0]);
    let summary = &report["sections"]["coverage-gaps"]["summary"];
    assert_eq!(summary["undecided_packages"], json!(["core"]));
}

/// The name and the files of a workspace where a test runs `src/idle.rs`.
type Case<'a> = (&'a str, &'a [(&'a str, &'a str)]);

fn assert_credit(cases: &[Case<'_>]) {
    let idle = ("src/idle.rs", "pub fn run() -> u8 {\n    1\n}\n");
    for (name, files) in cases {
        let dir = tempfile::tempdir().expect("make a folder");
        write(dir.path(), &[("Cargo.toml", MANIFEST), idle]);
        write(dir.path(), files);
        let (_, report) = json(dir.path(), &["--coverage-gaps"]);
        assert_eq!(gaps(&report), [""; 0], "{name}");
    }
}

/// A test runs `src/idle.rs` in each case, and no name in a plain test shows it.
#[test]
fn each_kind_of_test_code_gives_credit() {
    let app = ("src/bin/app.rs", "fn main() {\n    core::idle::run();\n}\n");
    let cases: [Case<'_>; 7] = [
        (
            "a `doc` attribute",
            &[(
                "src/lib.rs",
                "#[doc = \"```\"]\n#[doc = \"core::idle::run();\"]\n#[doc = \"```\"]\npub mod idle;\n",
            )],
        ),
        (
            "an indented block",
            &[(
                "src/lib.rs",
                "/// Text.\n///\n///     core::idle::run();\npub mod idle;\n",
            )],
        ),
        (
            "a conditional test attribute",
            &[(
                "src/lib.rs",
                "pub mod idle;\n#[cfg_attr(all(), test)]\nfn runs() {\n    idle::run();\n}\n",
            )],
        ),
        (
            "a build script",
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nmembers = [\"user\"]\n\n[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                ),
                ("src/lib.rs", "pub mod idle;\n"),
                (
                    "user/Cargo.toml",
                    "[package]\nname = \"user\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[build-dependencies]\ncore = { path = \"..\" }\n",
                ),
                ("user/build.rs", "fn main() {\n    core::idle::run();\n}\n"),
                ("user/src/lib.rs", ""),
            ],
        ),
        (
            "a binary with no harness",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"app\"\nharness = false\ntest = true\n",
                ),
                ("src/lib.rs", "pub mod idle;\n"),
                app,
            ],
        ),
        (
            "a process in a unit test",
            &[
                (
                    "src/lib.rs",
                    "pub mod idle;\n#[test]\nfn starts() {\n    std::process::Command::new(\"target/debug/app\");\n}\n",
                ),
                app,
            ],
        ),
        (
            "a process behind an alias",
            &[
                (
                    "src/lib.rs",
                    "pub mod idle;\nuse std::process::Command as Process;\nfn start() {\n    Process::new(\"target/debug/app\");\n}\n#[test]\nfn starts() {\n    start();\n}\n",
                ),
                app,
            ],
        ),
    ];
    assert_credit(&cases);
}

/// The file, the crate or the attribute hides the test from a plain search.
#[test]
fn an_indirect_test_gives_credit() {
    let cases: [Case<'_>; 7] = [
        (
            "a nested conditional test attribute",
            &[(
                "src/lib.rs",
                "pub mod idle;\n#[cfg_attr(all(), cfg_attr(all(), test))]\nfn runs() {\n    idle::run();\n}\n",
            )],
        ),
        (
            "a documentation text with more than one part",
            &[
                (
                    "src/lib.rs",
                    "#![doc = concat!(include_str!(\"../README.md\"), \"\\n\")]\npub mod idle;\n",
                ),
                ("README.md", "```\ncore::idle::run();\n```\n"),
            ],
        ),
        (
            "a macro that makes documentation",
            &[(
                "src/lib.rs",
                "macro_rules! with_doc {\n    ($text:expr, $item:item) => {\n        #[doc = $text]\n        $item\n    };\n}\nwith_doc!(\"```\\ncore::idle::run();\\n```\", pub mod other {});\npub mod idle;\n",
            )],
        ),
        (
            "an imported entry point",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"app\"\nharness = false\n",
                ),
                ("src/lib.rs", "pub mod idle;\n"),
                ("src/bin/app.rs", "use core::idle::run as main;\n"),
            ],
        ),
        (
            "a public alias",
            &[(
                "src/lib.rs",
                "/// ```\n/// core::go();\n/// ```\npub use idle::run as go;\nmod idle;\n",
            )],
        ),
        (
            "a test that compiles the file",
            &[
                ("src/lib.rs", "pub mod idle;\n"),
                (
                    "tests/unit.rs",
                    "#[path = \"../src/idle.rs\"]\nmod idle;\n#[test]\nfn runs() {\n    idle::run();\n}\n",
                ),
            ],
        ),
        (
            "an example with no harness",
            &[
                (
                    "Cargo.toml",
                    "example = [{ name = \"app\", harness = false, test = true }]\n[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                ),
                ("src/lib.rs", "pub mod idle;\n"),
                (
                    "examples/app.rs",
                    "fn main() {\n    core::idle::run();\n}\n",
                ),
            ],
        ),
    ];
    assert_credit(&cases);
}

#[test]
fn a_trait_method_alone_is_no_gap() {
    let dir = tempfile::tempdir().expect("make a folder");
    let implementation = "pub struct Foo;\nimpl Default for Foo {\n    fn default() -> Self {\n        Foo\n    }\n}\n";
    write(
        dir.path(),
        &[("Cargo.toml", MANIFEST), ("src/lib.rs", implementation)],
    );
    let (_, report) = json(dir.path(), &["--coverage-gaps"]);
    assert_eq!(gaps(&report), [""; 0]);
}

/// `init` writes a baseline, so a check that a run does not have by default must
/// not add its findings there.
#[test]
fn only_a_flag_of_health_starts_the_check() {
    let dir = tempfile::tempdir().expect("make a folder");
    library(dir.path());
    let command = |args: &[&str]| {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("find the binary")
            .current_dir(dir.path())
            .arg("fallow")
            .args(args)
            .output()
            .expect("run the binary");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let text = command(&["inspect", "--file", "src/export.rs", "--format", "json"]);
    assert!(text.contains("src/export.rs"), "{text}");
    assert!(!text.contains("untested-file"), "{text}");
    command(&["init", "--write"]);
    let (_, report) = json(dir.path(), &["--coverage-gaps"]);
    assert_eq!(gaps(&report).len(), 2, "{report}");
}

#[test]
fn the_policy_of_the_other_checks_applies_to_a_gap() {
    let dir = tempfile::tempdir().expect("make a folder");
    library(dir.path());
    let root = dir.path();
    let (_, report) = json(root, &["--only-rules", "untested-export"]);
    assert_eq!(gaps(&report), ["untested-export src/lib.rs decode"]);

    let (_, text) = run(root, &["--coverage-gaps", "--format", "sarif"]);
    assert!(text.contains("\"ruleId\": \"untested-file\""), "{text}");

    let (_, report) = json(root, &["--coverage-gaps", "--save-baseline", "gaps.json"]);
    assert_eq!(gaps(&report).len(), 2);
    let (_, report) = json(root, &["--coverage-gaps", "--baseline", "gaps.json"]);
    assert_eq!(gaps(&report), [""; 0]);

    let lib = fs::read_to_string(root.join("src/lib.rs")).expect("read the library");
    fs::write(
        root.join("src/lib.rs"),
        lib.replace(
            "pub fn decode",
            "// fallow-ignore-next-line untested-export\npub fn decode",
        ),
    )
    .expect("write the library");
    let (_, report) = json(root, &["--coverage-gaps"]);
    assert_eq!(gaps(&report), ["untested-file src/export.rs -"]);
    fs::write(root.join("report.json"), report.to_string()).expect("write the report");
    let replay = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .args([
            "fallow",
            "report",
            "--from",
            "report.json",
            "--format",
            "compact",
        ])
        .output()
        .expect("run the binary");
    let replay = String::from_utf8_lossy(&replay.stdout).into_owned();
    assert!(replay.contains("untested-file"), "{replay}");
}
