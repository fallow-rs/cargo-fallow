//! Integration tests for `config show`, `config baselines prune`,
//! structured `doctor` remediation, and snapshot-stable `similar-code inspect`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["fallow"])
        .args(args)
        .output()
        .expect("run cargo-fallow");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn run_json(dir: &Path, args: &[&str]) -> (i32, Value) {
    let (code, stdout, stderr) = run(dir, args);
    let json = serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("not JSON ({err}): stdout={stdout:?} stderr={stderr:?}"));
    (code, json)
}

fn basic_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "app/src/main.rs", "fn main() {}\n");
    dir
}

#[test]
fn config_show_handles_zero_config_and_resolved_rules() {
    let dir = basic_workspace();
    let root = dir.path();

    // Zero-config workspace succeeds with configured = false.
    let (code, report) = run_json(root, &["config", "show", "--format", "json", "--quiet"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["kind"], "config-show");
    assert_eq!(report["language"], "rust");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["configured"], false);
    assert_eq!(report["resolved"], false);
    assert!(report.get("rules").is_none());

    // Configure rules and baseline, then inspect --resolved.
    write(
        root,
        "Cargo.toml",
        "\
[workspace]
members = [\"app\"]
resolver = \"3\"

[workspace.metadata.fallow]
baseline = \"fallow-baseline.json\"

[workspace.metadata.fallow.rules]
dead-public = \"warn\"
unused-file = \"off\"
",
    );

    let (code, resolved) = run_json(
        root,
        &[
            "config",
            "show",
            "--resolved",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{resolved:#}");
    assert_eq!(resolved["configured"], true);
    assert_eq!(resolved["resolved"], true);
    assert_eq!(resolved["baseline"], "fallow-baseline.json");
    assert_eq!(resolved["rules"]["dead-public"], "warn");
    assert_eq!(resolved["rules"]["unused-file"], "off");
    assert_eq!(resolved["rules"]["unused-dependency"], "error");
    assert_eq!(resolved["rules"]["test-empty-body"], "off");
}

#[test]
fn config_baselines_prune_previews_writes_and_refuses_narrowing() {
    let dir = basic_workspace();
    let root = dir.path();
    write(root, "app/src/orphan_a.rs", "pub fn a() {}\n");
    write(root, "app/src/orphan_b.rs", "pub fn b() {}\n");

    // Save a baseline with two unused-file findings.
    let (code, _) = run_json(
        root,
        &[
            "--save-baseline",
            "fallow-baseline.json",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0);

    // Fix one finding so its baseline entry becomes stale.
    fs::remove_file(root.join("app/src/orphan_b.rs")).expect("remove orphan_b.rs");
    let before_bytes =
        fs::read_to_string(root.join("fallow-baseline.json")).expect("read baseline");

    // Narrowed scope flags must be refused with exit 2.
    for args in [
        &[
            "config",
            "baselines",
            "prune",
            "--baseline",
            "fallow-baseline.json",
            "--package",
            "app",
            "--format",
            "json",
            "--quiet",
        ][..],
        &[
            "config",
            "baselines",
            "prune",
            "--baseline",
            "fallow-baseline.json",
            "--changed-since",
            "HEAD",
            "--format",
            "json",
            "--quiet",
        ],
    ] {
        let (code, err) = run_json(root, args);
        assert_eq!(code, 2, "{args:?}: {err:#}");
    }

    // Dry-run reports 1 kept, 1 pruned and does not touch disk.
    let (code, preview) = run_json(
        root,
        &[
            "config",
            "baselines",
            "prune",
            "--baseline",
            "fallow-baseline.json",
            "--dry-run",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{preview:#}");
    assert_eq!(preview["kind"], "baseline-prune");
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["kept"], 1);
    assert_eq!(preview["pruned"], 1);
    assert_eq!(
        fs::read_to_string(root.join("fallow-baseline.json")).expect("read baseline"),
        before_bytes
    );

    // `--yes` writes the pruned baseline atomically.
    let (code, written) = run_json(
        root,
        &[
            "config",
            "baselines",
            "prune",
            "--baseline",
            "fallow-baseline.json",
            "--yes",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{written:#}");
    assert_eq!(written["dry_run"], false);
    assert_eq!(written["kept"], 1);
    assert_eq!(written["pruned"], 1);

    let after: Value = serde_json::from_str(
        &fs::read_to_string(root.join("fallow-baseline.json")).expect("read updated baseline"),
    )
    .expect("valid json");
    assert_eq!(after["findings"].as_array().expect("findings").len(), 1);
}

#[cfg(unix)]
#[test]
fn config_baselines_prune_refuses_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = basic_workspace();
    let root = dir.path();
    write(
        root,
        "real-baseline.json",
        r#"{"schema_version":1,"kind":"combined","language":"rust","identity":"cargo-fallow-finding-id-v1","findings":[]}"#,
    );
    symlink(
        root.join("real-baseline.json"),
        root.join("link-baseline.json"),
    )
    .expect("symlink");

    let (code, err) = run_json(
        root,
        &[
            "config",
            "baselines",
            "prune",
            "--baseline",
            "link-baseline.json",
            "--yes",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 2, "{err:#}");
}

#[test]
fn doctor_emits_structured_remediation() {
    let dir = basic_workspace();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "\
[workspace]
members = [\"app\"]
resolver = \"3\"

[workspace.metadata.fallow]
baseline = \"missing-baseline.json\"
bogus_key = true
",
    );
    write(
        root,
        "scripts/ci.sh",
        "#!/bin/sh\ncargo fallow dead-code\ncargo fallow duplication\n",
    );

    let (code, report) = run_json(root, &["doctor", "--format", "json", "--quiet"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["healthy"], false);

    let warnings = report["warnings"].as_array().expect("warnings");
    let invalid = warnings
        .iter()
        .find(|w| w["code"] == "invalid-config")
        .expect("invalid-config warning");
    assert_eq!(
        invalid["remediation"]["command"],
        "cargo fallow config show --resolved --format json --quiet"
    );
    assert_eq!(invalid["remediation"]["mutating"], false);

    let missing_baseline = warnings
        .iter()
        .find(|w| w["code"] == "missing-baseline")
        .expect("missing-baseline warning");
    assert_eq!(
        missing_baseline["remediation"]["command"],
        "cargo fallow --save-baseline missing-baseline.json"
    );
    assert_eq!(missing_baseline["remediation"]["mutating"], true);

    let seq = warnings
        .iter()
        .find(|w| w["code"] == "sequential-invocations")
        .expect("sequential-invocations warning");
    assert_eq!(
        seq["remediation"]["command"],
        "cargo fallow --format json --quiet"
    );
    assert_eq!(seq["remediation"]["mutating"], false);

    let checks = report["checks"].as_array().expect("checks");
    let agent_check = checks
        .iter()
        .find(|c| c["name"] == "agent")
        .expect("agent check");
    assert_eq!(
        agent_check["remediation"]["command"],
        "cargo fallow setup agent install --dry-run --format json --quiet"
    );
    assert_eq!(agent_check["remediation"]["mutating"], false);
}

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

pub fn run_invoice(lines: &[Line], prices: &HashMap<String, f64>) -> Result<f64, String> {
    invoice_total(lines, prices)
}

fn missing_price(sku: &str) -> String { format!(\"no price for {sku}\") }
fn negative_total(total: f64) -> String { format!(\"negative total {total}\") }
";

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
";

fn similar_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create temporary directory");
    let root = dir.path();
    let manifest = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    write(
        root,
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"billing\", \"orders\"]\n",
    );
    write(root, "billing/Cargo.toml", &manifest("billing"));
    write(root, "billing/src/lib.rs", BILLING);
    write(root, "orders/Cargo.toml", &manifest("orders"));
    write(root, "orders/src/lib.rs", ORDERS);
    dir
}

fn discover_similar(root: &Path) -> (Value, String, String) {
    let (code, discovery) = run_json(
        root,
        &[
            "similar-code",
            "--min-score",
            "0.75",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{discovery:#}");
    assert_eq!(discovery["snapshot"]["schema_version"], 1);
    let digest = discovery["snapshot"]["digest"]
        .as_str()
        .expect("snapshot digest")
        .to_owned();
    assert!(digest.starts_with("snap_"), "{digest}");
    let pair_id = discovery["candidates"][0]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    fs::write(
        root.join("similar.json"),
        serde_json::to_string_pretty(&discovery).expect("serialize discovery"),
    )
    .expect("write similar.json");
    (discovery, digest, pair_id)
}

#[test]
fn similar_code_snapshot_inspect_extracts_source_and_callers() {
    let dir = similar_workspace();
    let root = dir.path();
    let (_, digest, pair_id) = discover_similar(root);

    let (code, inspected) = run_json(
        root,
        &[
            "similar-code",
            "inspect",
            "--candidates",
            "similar.json",
            "--id",
            &pair_id,
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{inspected:#}");
    assert_eq!(inspected["kind"], "similar-code-inspect");
    assert_eq!(inspected["snapshot_digest"], digest);
    assert_eq!(inspected["discovery_only"], true);
    let pairs = inspected["pairs"].as_array().expect("pairs");
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0]["id"], pair_id);
    assert!(
        pairs[0]["functions"][0]["source"]
            .as_str()
            .is_some_and(|s| s.contains("sum_cart"))
    );
    assert!(
        pairs[0]["functions"][1]["direct_callers"]
            .as_array()
            .expect("callers")
            .iter()
            .any(|c| c["function"] == "run_invoice")
    );
}

#[test]
fn similar_code_inspect_fails_closed_on_tamper_traversal_and_drift() {
    let dir = similar_workspace();
    let root = dir.path();
    let (discovery, _, _) = discover_similar(root);

    // Tampered digest fails closed with exit 2.
    let mut tampered = discovery.clone();
    tampered["snapshot"]["digest"] = Value::String("snap_0000000000000000".to_owned());
    fs::write(
        root.join("tampered.json"),
        serde_json::to_string(&tampered).expect("serialize tampered"),
    )
    .expect("write tampered.json");
    let (code, err) = run_json(
        root,
        &[
            "similar-code",
            "inspect",
            "--candidates",
            "tampered.json",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 2, "{err:#}");

    // Path traversal in snapshot fails closed with exit 2.
    let mut traversal = discovery;
    traversal["snapshot"]["files"]
        .as_object_mut()
        .expect("files")
        .insert(
            "../escape.rs".to_owned(),
            Value::String("0000000000000000".to_owned()),
        );
    fs::write(
        root.join("traversal.json"),
        serde_json::to_string(&traversal).expect("serialize traversal"),
    )
    .expect("write traversal.json");
    let (code, err) = run_json(
        root,
        &[
            "similar-code",
            "inspect",
            "--candidates",
            "traversal.json",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 2, "{err:#}");

    // Source modification after discovery fails closed with exit 2 naming the file.
    write(
        root,
        "orders/src/lib.rs",
        &format!("{ORDERS}\n// modified\n"),
    );
    let (code, err) = run_json(
        root,
        &[
            "similar-code",
            "inspect",
            "--candidates",
            "similar.json",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 2, "{err:#}");
    assert!(
        err["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("orders/src/lib.rs")),
        "{err:#}"
    );
}

#[test]
fn config_baselines_prune_fails_closed_when_sibling_module_has_syntax_error() {
    let dir = basic_workspace();
    let root = dir.path();
    write(root, "app/src/orphan.rs", "pub fn orphan() {}\n");

    let (code, _) = run_json(
        root,
        &["--save-baseline", "pe.json", "--format", "json", "--quiet"],
    );
    assert_eq!(code, 0);
    let before = fs::read_to_string(root.join("pe.json")).expect("read pe.json");

    // Break syntax in sibling module `a.rs` referenced from `main.rs`.
    write(root, "app/src/main.rs", "mod a;\nfn main() {}\n");
    write(root, "app/src/a.rs", "pub fn broken( {\n");

    let (code, err) = run_json(
        root,
        &[
            "config",
            "baselines",
            "prune",
            "--baseline",
            "pe.json",
            "--yes",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 2, "{err:#}");
    assert_eq!(
        fs::read_to_string(root.join("pe.json")).expect("read pe.json"),
        before
    );
}

#[test]
fn config_show_resolved_reflects_boundary_hierarchy_health_policy_and_visibility_kinds() {
    let dir = basic_workspace();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "\
[workspace]
members = [\"app\"]
resolver = \"3\"

[workspace.metadata.fallow.rules]
crate-dependency = \"off\"

[workspace.metadata.fallow.health]
cyclomatic-policy = \"flat-match\"

[workspace.metadata.fallow.visibility]
kinds = [\"dead-public\"]

[[workspace.metadata.fallow.boundaries.crates]]
rule = \"my-rule\"
from = [\"app\"]
deny = [\"app\"]
",
    );

    let (code, resolved) = run_json(
        root,
        &[
            "config",
            "show",
            "--resolved",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{resolved:#}");
    assert_eq!(resolved["rules"]["my-rule"], "off");
    assert_eq!(resolved["rules"]["crate-dependency"], "off");
    assert_eq!(resolved["rules"]["dead-public"], "error");
    assert_eq!(resolved["rules"]["unnecessary-public"], "off");
    assert_eq!(
        resolved["settings"]["health"]["cyclomatic-policy"],
        "flat-match"
    );
    assert_eq!(
        resolved["settings"]["visibility"]["kinds"],
        serde_json::json!(["dead-public"])
    );

    // `boundaries = "off"` turns off boundary kind rules too.
    write(
        root,
        "Cargo.toml",
        "\
[workspace]
members = [\"app\"]
resolver = \"3\"

[workspace.metadata.fallow.rules]
boundaries = \"off\"
",
    );
    let (code, off) = run_json(
        root,
        &[
            "config",
            "show",
            "--resolved",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{off:#}");
    assert_eq!(off["rules"]["crate-dependency"], "off");
    assert_eq!(off["rules"]["source-pattern"], "off");
}

#[test]
fn doctor_hooks_check_remediation_includes_target_and_quotes_baseline_with_spaces() {
    let dir = basic_workspace();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "\
[workspace]
members = [\"app\"]
resolver = \"3\"

[workspace.metadata.fallow]
baseline = \"my baselines/fallow.json\"
",
    );
    // Create a partial Claude agent hook by installing and then removing the gate script.
    let (install_code, stdout, stderr) =
        run(root, &["setup", "hooks", "install", "--target", "agent"]);
    assert_eq!(install_code, 0, "hooks install failed: {stdout}\n{stderr}");
    fs::remove_file(root.join(".claude/hooks/cargo-fallow-gate.sh")).expect("remove gate script");

    let (code, report) = run_json(root, &["doctor", "--format", "json", "--quiet"]);
    assert_eq!(code, 0, "{report:#}");

    let missing_baseline = report["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .find(|w| w["code"] == "missing-baseline")
        .expect("missing-baseline warning");
    assert_eq!(
        missing_baseline["remediation"]["command"],
        "cargo fallow --save-baseline 'my baselines/fallow.json'"
    );
    assert_eq!(missing_baseline["remediation"]["mutating"], true);

    let hooks_check = report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|c| c["name"] == "hooks")
        .expect("hooks check");
    assert_eq!(hooks_check["status"], "warn");
    let cmd = hooks_check["remediation"]["command"]
        .as_str()
        .expect("hooks remediation command");
    assert_eq!(
        cmd,
        "cargo fallow setup hooks install --target agent --dry-run --format json --quiet"
    );
    assert_eq!(hooks_check["remediation"]["mutating"], false);

    // Execute the remediation command itself to confirm it succeeds.
    let args: Vec<&str> = cmd.split_whitespace().skip(2).collect();
    let (remed_code, remed_report) = run_json(root, &args);
    assert_eq!(remed_code, 0, "{remed_report:#}");
}

fn seed_valid_cache_entry(dir: &Path, key: &str, age_days: Option<u64>) {
    let payload = serde_json::json!({
        "cache_version": 2,
        "tool_version": env!("CARGO_PKG_VERSION"),
        "key": key,
        "base_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "has_workspace": true,
        "findings": [],
        "baseline_entries": [],
        "finding_lines": [],
        "manifest_packages": {},
        "complexity": [],
    });
    let path = dir.join(format!("{key}.json"));
    fs::write(&path, serde_json::to_vec(&payload).expect("serialize")).expect("write cache");
    if let Some(days) = age_days {
        let past = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(days * 86_400 + 60))
            .expect("past timestamp");
        let file = fs::File::options()
            .write(true)
            .open(&path)
            .expect("open cache for mtime");
        file.set_modified(past).expect("set mtime");
    }
}

#[test]
fn config_cache_status_and_narrowing_rejection() {
    let dir = basic_workspace();
    let root = dir.path();

    let (code, empty) = run_json(
        root,
        &["config", "cache", "status", "--format", "json", "--quiet"],
    );
    assert_eq!(code, 0, "{empty:#}");
    assert_eq!(empty["kind"], "config-cache");
    assert_eq!(empty["action"], "status");
    assert_eq!(empty["exists"], false);
    assert_eq!(empty["entry_count"], 0);
    assert_eq!(empty["max_entries"], 16);
    assert_eq!(empty["cache_dir"], "target/fallow/audit");

    for args in [
        &[
            "config",
            "cache",
            "status",
            "--package",
            "app",
            "--format",
            "json",
            "--quiet",
        ][..],
        &[
            "config",
            "cache",
            "prune",
            "--changed-since",
            "HEAD",
            "--format",
            "json",
            "--quiet",
        ][..],
        &[
            "config",
            "cache",
            "clear",
            "--no-baseline",
            "--format",
            "json",
            "--quiet",
        ][..],
    ] {
        let (code, err) = run_json(root, args);
        assert_eq!(code, 2, "{args:?}: {err:#}");
    }
}

fn seed_stale_version_entry(dir: &Path, key: &str) {
    let payload = serde_json::json!({
        "cache_version": 1,
        "tool_version": "0.0.1",
        "key": key,
        "base_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "has_workspace": true,
        "findings": [],
        "baseline_entries": [],
        "finding_lines": [],
        "manifest_packages": {},
        "complexity": [],
    });
    fs::write(
        dir.join(format!("{key}.json")),
        serde_json::to_vec(&payload).expect("serialize stale"),
    )
    .expect("write stale version");
}

#[test]
fn config_cache_prune_and_clear_lifecycle() {
    let dir = basic_workspace();
    let root = dir.path();
    let cache_dir = root.join("target/fallow/audit");
    fs::create_dir_all(&cache_dir).expect("create cache dir");
    fs::write(cache_dir.join(".gitignore"), "*\n").expect("write gitignore");
    seed_valid_cache_entry(&cache_dir, "0000000000000001", Some(20));
    seed_valid_cache_entry(&cache_dir, "0000000000000002", Some(5));
    seed_valid_cache_entry(&cache_dir, "0000000000000003", None);
    seed_stale_version_entry(&cache_dir, "0000000000000005");
    fs::write(cache_dir.join("0000000000000004.json"), "{corrupt").expect("write corrupt");
    fs::write(cache_dir.join("leftover.tmp"), "junk").expect("write stale");

    let (code, status) = run_json(
        root,
        &["config", "cache", "status", "--format", "json", "--quiet"],
    );
    assert_eq!(code, 0, "{status:#}");
    assert_eq!(status["exists"], true);
    assert_eq!(status["entry_count"], 6);
    assert_eq!(status["kept"], 6);
    assert_eq!(status["removed"], 0);
    let entries = status["entries"].as_array().expect("entries");
    assert_eq!(
        entries
            .iter()
            .find(|e| e["key"] == "0000000000000005")
            .expect("stale")["status"],
        "stale"
    );
    assert_eq!(
        entries
            .iter()
            .find(|e| e["key"] == "0000000000000004")
            .expect("corrupt")["status"],
        "corrupt"
    );
    assert!(status["oldest_modified_unix_secs"].is_u64());
    assert!(status["newest_modified_unix_secs"].is_u64());

    let prune_args = |flag: &'static str| {
        [
            "config",
            "cache",
            "prune",
            flag,
            "--max-entries",
            "1",
            "--max-age-days",
            "10",
            "--format",
            "json",
            "--quiet",
        ]
    };

    let (code, dry) = run_json(root, &prune_args("--dry-run"));
    assert_eq!(code, 0, "{dry:#}");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["kept"], 1);
    assert_eq!(dry["removed"], 5);
    assert!(cache_dir.join("0000000000000001.json").exists());
    assert!(cache_dir.join("0000000000000004.json").exists());
    assert!(cache_dir.join("0000000000000005.json").exists());
    assert!(cache_dir.join("leftover.tmp").exists());

    let (code, applied) = run_json(root, &prune_args("--yes"));
    assert_eq!(code, 0, "{applied:#}");
    assert_eq!(applied["dry_run"], false);
    assert_eq!(applied["kept"], 1);
    assert_eq!(applied["removed"], 5);
    assert!(!cache_dir.join("0000000000000001.json").exists());
    assert!(!cache_dir.join("0000000000000002.json").exists());
    assert!(cache_dir.join("0000000000000003.json").exists());
    assert!(!cache_dir.join("0000000000000004.json").exists());
    assert!(!cache_dir.join("0000000000000005.json").exists());
    assert!(!cache_dir.join("leftover.tmp").exists());
    assert!(cache_dir.join(".gitignore").exists());

    let clear_args = |flag: &'static str| {
        [
            "config", "cache", "clear", flag, "--format", "json", "--quiet",
        ]
    };
    let (code, clear_dry) = run_json(root, &clear_args("--dry-run"));
    assert_eq!(code, 0, "{clear_dry:#}");
    assert_eq!(clear_dry["dry_run"], true);
    assert_eq!(clear_dry["removed"], 1);
    assert!(cache_dir.join("0000000000000003.json").exists());

    let (code, clear_yes) = run_json(root, &clear_args("--yes"));
    assert_eq!(code, 0, "{clear_yes:#}");
    assert_eq!(clear_yes["dry_run"], false);
    assert_eq!(clear_yes["removed"], 1);
    assert_eq!(clear_yes["kept"], 0);
    assert!(!cache_dir.join("0000000000000003.json").exists());
    assert!(cache_dir.join(".gitignore").exists());
}

#[cfg(unix)]
#[test]
fn config_cache_refuses_symlinks_safely() {
    use std::os::unix::fs::symlink;

    let dir = basic_workspace();
    let root = dir.path();
    let outside = root.join("outside.json");
    fs::write(&outside, "preserve").expect("write outside");

    // Symlink entry inside cache dir: status reports symlink, prune/clear refuse with exit 2.
    let cache_dir = root.join("target/fallow/audit");
    fs::create_dir_all(&cache_dir).expect("create cache dir");
    let link = cache_dir.join("00000000000000aa.json");
    symlink(&outside, &link).expect("symlink entry");

    let (code, status) = run_json(
        root,
        &["config", "cache", "status", "--format", "json", "--quiet"],
    );
    assert_eq!(code, 0, "{status:#}");
    assert_eq!(status["entries"][0]["status"], "symlink");

    for sub in ["prune", "clear"] {
        let (code, err) = run_json(
            root,
            &[
                "config", "cache", sub, "--yes", "--format", "json", "--quiet",
            ],
        );
        assert_eq!(code, 2, "{sub}: {err:#}");
    }
    assert_eq!(
        fs::read_to_string(&outside).expect("read outside"),
        "preserve"
    );

    // Symlinked cache directory itself is refused on status, prune, and clear.
    fs::remove_dir_all(&cache_dir).expect("remove cache dir");
    let outside_dir = root.join("outside_dir");
    fs::create_dir_all(&outside_dir).expect("create outside_dir");
    symlink(&outside_dir, &cache_dir).expect("symlink cache dir");

    for sub in ["status", "prune", "clear"] {
        let (code, err) = run_json(
            root,
            &["config", "cache", sub, "--format", "json", "--quiet"],
        );
        assert_eq!(code, 2, "{sub}: {err:#}");
    }
}
