//! Integration tests for `similar-code`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;

fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("a file has a folder")).expect("make the folder");
        fs::write(full, text).expect("write the file");
    }
}

fn run(root: &Path, command: &str, args: &[&str]) -> (i32, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["fallow", command, "--quiet"])
        .args(args)
        .output()
        .expect("run the binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).expect("the output is UTF-8"),
    )
}

fn json(root: &Path, command: &str, args: &[&str]) -> Value {
    let (_, text) = run(root, command, &[&["--format", "json"], args].concat());
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("{err}: {text}"))
}

/// The names of the functions of each candidate.
fn names(report: &Value) -> Vec<(String, String)> {
    report["candidates"]
        .as_array()
        .expect("the document has candidates")
        .iter()
        .map(|pair| {
            let name = |at: usize| {
                let place = &pair["functions"][at];
                format!(
                    "{}:{}",
                    place["package"].as_str().unwrap_or("?"),
                    place["name"].as_str().unwrap_or("?")
                )
            };
            (name(0), name(1))
        })
        .collect()
}

/// Reads a price table with a loop, an `if` and early steps.
const ORDERS: &str = "use std::collections::HashMap;

pub struct Line { pub sku: String, pub quantity: u32, pub discount: Option<f64> }

pub fn invoice_total(lines: &[Line], prices: &HashMap<String, f64>) -> Result<f64, String> {
    let mut total = 0.0;
    for line in lines {
        let price = prices.get(&line.sku).ok_or_else(|| missing_price(&line.sku))?;
        let mut amount = price * f64::from(line.quantity);
        if let Some(discount) = line.discount {
            amount = amount - amount * discount;
        }
        total += amount;
    }
    if total < 0.0 {
        return Err(negative_total(total));
    }
    Ok(total)
}

fn missing_price(sku: &str) -> String { format!(\"no price for {sku}\") }
fn negative_total(total: f64) -> String { format!(\"negative total {total}\") }
";

/// The same work with other names, a `match`, a log line and no intermediate
/// value.
const BILLING: &str = "use std::collections::HashMap;

pub struct Item { pub sku: String, pub quantity: u32, pub discount: Option<f64> }

pub fn sum_cart(cart: Vec<Item>, table: HashMap<String, f64>) -> Result<f64, String> {
    println!(\"adding {} items\", cart.len());
    let mut sum = 0.0;
    for entry in cart.iter() {
        let mut cost = f64::from(entry.quantity)
            * match table.get(&entry.sku) {
                Some(found) => found,
                None => return Err(missing_price(&entry.sku)),
            };
        match entry.discount {
            Some(part) => cost -= cost * part,
            None => {}
        }
        sum = sum + cost;
    }
    if 0.0 > sum {
        Err(negative_total(sum))
    } else {
        Ok(sum)
    }
}

fn missing_price(sku: &str) -> String { format!(\"price of {sku} is unknown\") }
fn negative_total(total: f64) -> String { format!(\"total {total} is below zero\") }

pub fn longest_word(text: &str, limit: usize) -> Option<String> {
    let mut best: Option<&str> = None;
    for word in text.split_whitespace() {
        let shorter = best.is_none_or(|known| known.chars().count() < word.chars().count());
        if shorter && word.chars().count() <= limit {
            best = Some(word);
        }
    }
    best.map(|word| word.trim_matches('.').to_lowercase())
}
";

fn workspace(root: &Path) {
    let manifest = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    write(
        root,
        &[
            (
                "Cargo.toml",
                "[workspace]\nresolver = \"3\"\nmembers = [\"billing\", \"orders\"]\n",
            ),
            ("billing/Cargo.toml", &manifest("billing")),
            ("billing/src/lib.rs", BILLING),
            ("orders/Cargo.toml", &manifest("orders")),
            ("orders/src/lib.rs", ORDERS),
        ],
    );
}

#[test]
fn a_rewritten_function_in_another_crate_is_a_candidate() {
    let dir = tempfile::tempdir().expect("make a folder");
    workspace(dir.path());
    let clones = json(dir.path(), "duplication", &["--mode", "loose"]);
    assert_eq!(
        clones["total_issues"], 0,
        "the clone search does not find it"
    );

    let report = json(
        dir.path(),
        "similar-code",
        &["--cross-crate", "--min-score", "0.75"],
    );
    let pair = (
        "billing:sum_cart".to_owned(),
        "orders:invoice_total".to_owned(),
    );
    assert_eq!(names(&report), [pair]);
    let shared = &report["candidates"][0]["shared_names"];
    assert!(shared.to_string().contains("missing_price"), "{shared}");

    let (code, text) = run(dir.path(), "similar-code", &["--min-score", "0.75"]);
    assert_eq!(code, 0, "a candidate does not fail the run");
    assert!(
        text.contains("billing/src/lib.rs:5 sum_cart [billing]"),
        "{text}"
    );
}

#[test]
fn a_copy_and_an_expected_twin_are_no_candidates() {
    let dir = tempfile::tempdir().expect("make a folder");
    workspace(dir.path());
    let root = dir.path();
    // A renamed copy belongs to `duplication`.
    let copy = ORDERS.replace("line", "row").replace("total", "whole");
    write(root, &[("billing/src/lib.rs", &copy)]);
    let report = json(root, "similar-code", &["--min-score", "0.5"]);
    assert_eq!(names(&report), []);

    // The comment above one function hides the pair.
    let marked = BILLING.replace(
        "pub fn sum_cart",
        "// fallow-ignore-next-line code-duplication\npub fn sum_cart",
    );
    write(root, &[("billing/src/lib.rs", &marked)]);
    let report = json(root, "similar-code", &["--min-score", "0.75"]);
    assert_eq!(names(&report), []);

    let helpers = format!("mod helpers {{\n    #![cfg(test)]\n{BILLING}}}\n");
    write(root, &[("billing/src/lib.rs", &helpers)]);
    let report = json(root, "similar-code", &["--min-score", "0.75"]);
    assert_eq!(names(&report), []);
}

/// Two modules of one file can have a function with one name.
#[test]
fn each_pair_has_its_own_id() {
    let dir = tempfile::tempdir().expect("make a folder");
    workspace(dir.path());
    let modules = format!("pub mod a {{\n{BILLING}}}\npub mod b {{\n{BILLING}}}\n");
    write(dir.path(), &[("billing/src/lib.rs", &modules)]);
    let report = json(
        dir.path(),
        "similar-code",
        &["--cross-crate", "--min-score", "0.75"],
    );
    let pairs = report["candidates"].as_array().expect("the pairs");
    assert_eq!(pairs.len(), 2, "{report}");
    assert_ne!(pairs[0]["id"], pairs[1]["id"]);
}

/// `--min-tokens` leaves out the short method, and that changes no id.
#[test]
fn an_option_of_the_search_changes_no_id() {
    let dir = tempfile::tempdir().expect("make a folder");
    workspace(dir.path());
    let modules = format!(
        "pub mod a {{\n    pub fn SHORT() -> u8 {{\n        1 + 1 + 1\n    }}\n}}\npub mod b {{\n{BILLING}}}\n"
    );
    let report = json(dir.path(), "similar-code", &["--min-score", "0.75"]);
    let name = report["candidates"][0]["functions"][0]["name"]
        .as_str()
        .expect("a pair")
        .to_owned();
    write(
        dir.path(),
        &[("billing/src/lib.rs", &modules.replace("SHORT", &name))],
    );
    let id_with = |tokens: &str| {
        let args = ["--min-score", "0.75", "--min-tokens", tokens];
        json(dir.path(), "similar-code", &args)["candidates"][0]["id"].clone()
    };
    assert!(id_with("60").is_string());
    assert_eq!(id_with("60"), id_with("5"));
}

/// The path of an example does not have to be in `examples/`.
#[test]
fn an_example_at_another_path_is_no_candidate() {
    let dir = tempfile::tempdir().expect("make a folder");
    workspace(dir.path());
    let manifest = fs::read_to_string(dir.path().join("billing/Cargo.toml")).expect("the manifest");
    let manifest = format!("{manifest}\n[[example]]\nname = \"demo\"\npath = \"demo/main.rs\"\n");
    let example = format!("{BILLING}\nfn main() {{}}\n");
    write(
        dir.path(),
        &[
            ("billing/Cargo.toml", &manifest),
            ("billing/demo/main.rs", &example),
            ("billing/src/lib.rs", ""),
        ],
    );
    let report = json(dir.path(), "similar-code", &["--min-score", "0.75"]);
    assert_eq!(names(&report), []);
}

#[test]
fn a_flag_with_no_meaning_for_the_search_stops_the_run() {
    let dir = tempfile::tempdir().expect("make a folder");
    workspace(dir.path());
    for args in [
        &["--fail-on-findings"][..],
        &["--baseline", "x.json"],
        &["--format", "sarif"],
        &["--min-score", "2"],
    ] {
        assert_eq!(run(dir.path(), "similar-code", args).0, 2, "{args:?}");
    }
}
