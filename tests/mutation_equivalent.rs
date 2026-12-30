//! Black-box tests of the mutants that cannot change a result: `mutation --plan
//! --skipped` lists them, and a run leaves them out.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::process::Command as Process;

use serde_json::Value;

#[path = "support/mutation_demo.rs"]
mod demo;
use demo::{fixture, json, mutation};

/// This package does not compile, so only a command that reads the source works on it.
const LIB: &str = r#"mod broken {
    compile_error!("a plan compiles nothing");
}

pub struct Expr(String);

impl std::ops::Mul<i32> for Expr {
    type Output = Expr;
    fn mul(self, by: i32) -> Expr {
        Expr(format!("{}*{by}", self.0))
    }
}

pub fn identity(x: u32, f: f64) -> (u32, f64) {
    let shifted: u32 = x << 0;
    (shifted * 1, f / 1.0)
}

pub fn overloaded(x: Expr) -> Expr {
    x * 1
}

pub fn shadowed(x: u32, y: Expr) -> Expr {
    let _ = x;
    let x = y;
    x * 1
}

pub fn signed_zero(f: f64) -> f64 {
    f + 0.0
}

pub fn guard(x: u8) -> u8 {
    match x {
        1 if true => 10,
        _ => 20,
    }
}

pub fn same_arm(x: u8) -> u8 {
    match x {
        2 => 8,
        1 => 7,
        _ => 7,
    }
}

pub fn next_arm_differs(x: u8) -> u8 {
    match x {
        1 => 7,
        1..=9 => 8,
        _ => 7,
    }
}

pub fn literal() -> bool {
    1 < 2
}

pub fn same_value() -> bool {
    true
}
"#;

/// The function, the change and the reason of each skipped mutant.
fn skipped(report: &Value) -> Vec<(String, String, String, String)> {
    report["skipped"]
        .as_array()
        .expect("the report lists the skipped mutants")
        .iter()
        .map(|entry| {
            let text = |value: &Value| value.as_str().expect("a text").to_owned();
            let file = text(&entry["location"]["file"]);
            let line = entry["location"]["line"].as_u64().expect("a line") as usize;
            assert_eq!(file, "src/lib.rs");
            let function = LIB
                .lines()
                .take(line)
                .filter_map(|line| line.split_once("fn "))
                .last()
                .map(|(_, rest)| rest.split('(').next().unwrap_or_default().to_owned())
                .expect("a function");
            (
                function,
                text(&entry["change"]["from"]),
                text(&entry["change"]["to"]),
                text(&entry["reason"]),
            )
        })
        .collect()
}

#[test]
fn a_plan_lists_each_equivalent_mutant_with_its_reason_and_compiles_nothing() {
    let dir = fixture(LIB);
    let report = json(dir.path(), &["--plan", "--skipped"]);
    let found = skipped(&report);
    let expected = [
        ("identity", "<<", ">>", "identity-operand"),
        ("identity", "*", "/", "identity-operand"),
        ("identity", "/", "*", "identity-operand"),
        ("guard", "true", "true", "literal-truth"),
        ("same_arm", "1 => 7,", "", "same-arm"),
        ("literal", "<", "<=", "proven-comparison"),
        ("same_value", "{ true }", "{ true }", "same-value"),
    ]
    .map(|(function, from, to, reason)| {
        (
            function.to_owned(),
            from.to_owned(),
            to.to_owned(),
            reason.to_owned(),
        )
    });
    assert_eq!(found, expected);

    let entry = &report["skipped"][1];
    assert_eq!(entry["operator"], "arithmetic-operator");
    assert_eq!(entry["mutant_id"].as_str().map(str::len), Some(16));
    let span: Vec<usize> = entry["location"]["span"]
        .as_array()
        .expect("a span")
        .iter()
        .map(|at| at.as_u64().expect("an offset") as usize)
        .collect();
    assert_eq!(&LIB[span[0]..span[1]], "*");

    let counts = &report["summary"]["skipped_by_reason"];
    assert_eq!(counts["identity-operand"], 3);
    assert_eq!(counts["same-arm"], 1);

    // A skipped mutant is not in the plan, and its id still names it.
    let planned = report["mutants"].as_array().expect("the plan");
    assert!(
        planned
            .iter()
            .all(|mutant| mutant["id"] != entry["mutant_id"])
    );

    let (code, human) = mutation(dir.path(), &["--plan", "--skipped"]);
    assert_eq!(code, Some(0));
    assert!(human.contains("Skipped as equivalent (7)"), "{human}");
    assert!(human.contains("identity-operand: 3"), "{human}");
    assert!(human.contains("arithmetic-operator `*` -> `/`"), "{human}");
}

/// Each function changes its result with the mutant that a weaker proof would leave
/// out. `Value` has its own `Mul` and `Div`.
#[test]
fn a_change_that_the_syntax_does_not_prove_stays_in_the_plan() {
    for source in [
        "type u32 = Value;\npub fn f(x: u32) -> Value { x * 1 }",
        "use kinds::*;\npub fn f(x: u32) -> Value { x * 1 }",
        "pub fn f(x: Value) -> Value { #[cfg(any())] let x: u8 = 5; x * 1 }",
        "macro_rules! dbg { ($n:ident) => { let $n = Value; } }\n\
         pub fn f(x: u8) -> Value { dbg!(x); x * 1 }",
        "pub fn f(x: u8) -> Value { let r#x = Value; x * 1 }",
        "pub fn f(x: Option<u8>) -> u8 { let V = 0; match x { Some(V) => V, _ => V } }",
        "pub fn f(x: u8) -> u32 {\n    match x {\n        1 => place(),\n        _ => place(),\n    }\n}",
        "use kinds::u32;\npub fn f(x: u32) -> Value { x * 1 }",
        "kinds!();\npub fn f(x: u32) -> Value { x * 1 }",
        "pub fn f(x: u8) -> Value { use kinds::x; x * 1 }",
        "pub fn f(x: u8) -> Value { return x * 1; use kinds::*; }",
        "pub fn f(x: u8) -> Value { return x * 1; const x: Value = Value; }",
        "#[allow(overflowing_literals)]\npub fn f() -> bool { 256u8 < 0u8 }",
    ] {
        let dir = fixture(source);
        let report = json(dir.path(), &["--plan", "--skipped"]);
        assert_eq!(report["skipped"], serde_json::json!([]), "{source}");
    }
}

#[test]
fn the_plan_without_the_flag_has_no_skipped_member() {
    let dir = fixture(LIB);
    let plan = json(dir.path(), &["--plan"]);
    let list = json(dir.path(), &["--list"]);
    assert!(plan.get("skipped").is_none());
    assert!(plan["summary"].get("skipped_by_reason").is_none());
    assert_eq!(plan["mutants"], list["mutants"]);
    assert_eq!(mutation(dir.path(), &["--skipped"]).0, Some(2));
}

#[test]
fn skipped_follows_the_file_and_diff_scope() {
    let dir = fixture("mod other;\npub fn one() -> bool {\n    true\n}\n");
    fs::write(
        dir.path().join("src/other.rs"),
        "pub fn two(x: u8) -> u8 {\n    x * 1\n}\n",
    )
    .expect("write a module");
    let git = |args: &[&str]| {
        let status = Process::new("git")
            .current_dir(dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success());
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    fs::write(
        dir.path().join("src/other.rs"),
        "pub fn two(x: u8) -> u8 {\n    x / 1\n}\n",
    )
    .expect("change a module");

    let files = |report: &Value| -> Vec<String> {
        report["skipped"]
            .as_array()
            .expect("the skipped mutants")
            .iter()
            .map(|entry| {
                entry["location"]["file"]
                    .as_str()
                    .expect("a path")
                    .to_owned()
            })
            .collect()
    };
    let all = json(dir.path(), &["--plan", "--skipped"]);
    assert_eq!(files(&all), ["src/lib.rs", "src/other.rs"]);
    let one = json(dir.path(), &["--plan", "--skipped", "--file", "src/lib.rs"]);
    assert_eq!(files(&one), ["src/lib.rs"]);
    let diff = json(dir.path(), &["--plan", "--skipped", "--in-diff", "HEAD"]);
    assert_eq!(files(&diff), ["src/other.rs"]);
    // The replacement `true` of the body `true` was never a mutant.
    assert_eq!(diff["in_diff"]["mutants_outside"], 1, "{diff}");
}
