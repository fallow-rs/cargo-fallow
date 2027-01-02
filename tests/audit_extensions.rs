//! Integration tests for `audit` base-commit caching, `cleared_complexity`,
//! and security suppression hygiene.
#![expect(
    clippy::expect_used,
    reason = "tests fail loudly when fixture setup does not work"
)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("parent folder")).expect("create folder");
    fs::write(full, text).expect("write file");
}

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

fn audit_json(root: &Path, args: &[&str]) -> (Value, Option<i32>) {
    let output = Command::new(BIN)
        .args([
            "fallow",
            "audit",
            "--offline",
            "--quiet",
            "--format",
            "json",
        ])
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("FALLOW_AUDIT_BASE")
        .env_remove("FALLOW_NO_CACHE")
        .output()
        .expect("run audit");
    let doc = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{args:?}: invalid JSON ({err}): {output:?}"));
    (doc, output.status.code())
}

fn complex_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cognitive = 5
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"
publish = false
"#,
    );
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = compute(true, true, true);
}

fn compute(a: bool, b: bool, c: bool) -> u32 {
    if a {
        if b {
            if c {
                1
            } else {
                2
            }
        } else {
            3
        }
    } else {
        4
    }
}
",
    );
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    dir
}

#[test]
fn audit_base_cache_hits_invalidates_on_base_change_and_respects_no_cache() {
    let dir = complex_repo();
    let root = dir.path();
    write(
        root,
        "app/src/main.rs",
        "fn main() { let _ = compute(true); }\nfn compute(a: bool) -> u32 { if a { 1 } else { 0 } }\n",
    );

    // `--no-cache` writes no cache file.
    let (_, code) = audit_json(root, &["--base", "main", "--no-cache"]);
    assert_eq!(code, Some(0));
    let cache_dir = root.join("target/fallow/audit");
    assert!(
        !cache_dir.exists(),
        "no cache dir should exist with --no-cache"
    );

    // Normal run populates one cache entry under target/fallow/audit/.
    let (first, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{first:#}");
    let entries_after_first: Vec<_> = fs::read_dir(&cache_dir)
        .expect("cache dir exists")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(entries_after_first.len(), 1);

    // Second run hits the cache and produces the same result.
    let (second, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{second:#}");
    assert_eq!(first["verdict"], second["verdict"]);
    assert_eq!(first["cleared_complexity"], second["cleared_complexity"]);

    // Updating the base commit advances the merge-base and creates a new cache entry.
    git(root, &["checkout", "--", "app/src/main.rs"]);
    git(root, &["checkout", "-q", "main"]);
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cognitive = 4
"#,
    );
    commit(root);
    git(root, &["checkout", "-q", "-B", "feature"]);
    write(
        root,
        "app/src/main.rs",
        "fn main() { let _ = compute(true); }\nfn compute(a: bool) -> u32 { if a { 1 } else { 0 } }\n",
    );
    let (_, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0));
    let entries_after_base_change: Vec<_> = fs::read_dir(&cache_dir)
        .expect("cache dir exists")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(entries_after_base_change.len(), 2);
}

#[test]
fn cleared_complexity_detects_single_use_helper_extraction_vs_simplification() {
    let dir = complex_repo();
    let root = dir.path();

    // Case 1: Agent extracts single-use private helpers without simplifying control flow.
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = compute(true, true, true);
}

fn compute(a: bool, b: bool, c: bool) -> u32 {
    if a {
        part_one(b, c)
    } else {
        4
    }
}

fn part_one(b: bool, c: bool) -> u32 {
    if b {
        part_two(c)
    } else {
        3
    }
}

fn part_two(c: bool) -> u32 {
    if c {
        if !c { 9 } else { 1 }
    } else {
        2
    }
}
",
    );
    let (doc, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let cleared = doc["cleared_complexity"]
        .as_array()
        .expect("cleared_complexity array");
    assert_eq!(cleared.len(), 1, "{doc:#}");
    assert_eq!(cleared[0]["name"], "compute");
    assert_eq!(cleared[0]["exceeds_limit"], true);
    assert_eq!(
        cleared[0]["inlined_helpers"],
        serde_json::json!(["part_one", "part_two"])
    );
    assert!(
        cleared[0]["expanded_cognitive"].as_u64().expect("expanded") > 5,
        "{cleared:#?}"
    );

    // Case 2: Genuine simplification lowers expanded_cognitive below limit.
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = compute(true, true, true);
}

fn compute(a: bool, _b: bool, _c: bool) -> u32 {
    u32::from(a)
}
",
    );
    let (doc, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let cleared = doc["cleared_complexity"]
        .as_array()
        .expect("cleared_complexity array");
    assert_eq!(cleared.len(), 1, "{doc:#}");
    assert_eq!(cleared[0]["exceeds_limit"], false);
    assert_eq!(cleared[0]["inlined_helpers"], serde_json::json!([]));
}

#[test]
fn audit_reports_security_suppressions_without_reason_in_changed_files() {
    let dir = complex_repo();
    let root = dir.path();
    write(
        root,
        "app/src/main.rs",
        r"// fallow-ignore-next-line security
fn main() {
    let _ = compute(true);
}

// fallow-ignore-next-line security -- audited constant input
fn compute(a: bool) -> u32 {
    u32::from(a)
}
",
    );
    let (doc, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let list = doc["security_suppressions_without_reason"]
        .as_array()
        .expect("security_suppressions_without_reason");
    assert_eq!(list.len(), 1, "{doc:#}");
    assert_eq!(list[0]["path"], "app/src/main.rs");
    assert_eq!(list[0]["line"], 1);
    assert_eq!(list[0]["reason_present"], false);
    assert_eq!(list[0]["security_without_reason"], true);

    // Non-Rust / non-manifest files such as README.md are never flagged.
    write(
        root,
        "README.md",
        "Example:\n```rust\n// fallow-ignore-next-line security\nfn demo() {}\n```\n",
    );
    let (doc, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let list = doc["security_suppressions_without_reason"]
        .as_array()
        .expect("security_suppressions_without_reason");
    assert_eq!(list.len(), 1, "{doc:#}");
    assert_eq!(list[0]["path"], "app/src/main.rs");
}

#[test]
fn cached_audit_matches_no_cache_when_package_is_renamed_after_cache_warm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"engine\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "app/src/main.rs", "fn main() {}\n");
    write(
        root,
        "engine/Cargo.toml",
        "[package]\nname = \"engine\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(
        root,
        "engine/src/lib.rs",
        "pub fn dead() -> u32 {\n    1\n}\n",
    );
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);

    // Warm the cache while `engine` is absent from `workspace.members`.
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    );
    write(root, "app/src/main.rs", "// warm\nfn main() {}\n");
    let (_, warm_code) = audit_json(root, &["--base", "main"]);
    assert_eq!(warm_code, Some(0));

    // Restore `engine` renamed to `motor` at the same path with an edit.
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"engine\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "engine/Cargo.toml",
        "[package]\nname = \"motor\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(
        root,
        "engine/src/lib.rs",
        "// renamed package\npub fn dead() -> u32 {\n    1\n}\n",
    );

    let (cached, cached_code) = audit_json(root, &["--base", "main"]);
    let (uncached, uncached_code) = audit_json(root, &["--base", "main", "--no-cache"]);
    assert_eq!(uncached_code, Some(0), "{uncached:#}");
    assert_eq!(cached_code, Some(0), "{cached:#}");
    assert_eq!(cached["verdict"], "pass");
    assert_eq!(cached["verdict"], uncached["verdict"]);
}

#[test]
fn audit_package_filter_excludes_cleared_complexity_from_unselected_packages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app", "engine"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cognitive = 5
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(
        root,
        "engine/Cargo.toml",
        "[package]\nname = \"engine\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    let complex = r"fn handle(a: bool, b: bool, c: bool) -> u32 {
    if a {
        if b {
            if c { 1 } else { 2 }
        } else {
            3
        }
    } else {
        4
    }
}
";
    write(
        root,
        "app/src/main.rs",
        &format!("fn main() {{ let _ = handle(true, true, true); }}\n{complex}"),
    );
    write(
        root,
        "engine/src/lib.rs",
        &format!("pub fn run() -> u32 {{ handle(true, true, true) }}\n{complex}"),
    );
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);

    let simple = "fn handle(a: bool, _b: bool, _c: bool) -> u32 { u32::from(a) }\n";
    write(
        root,
        "app/src/main.rs",
        &format!("fn main() {{ let _ = handle(true, true, true); }}\n{simple}"),
    );
    write(
        root,
        "engine/src/lib.rs",
        &format!("pub fn run() -> u32 {{ handle(true, true, true) }}\n{simple}"),
    );

    let (doc, code) = audit_json(root, &["--base", "main", "--package", "app"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let cleared = doc["cleared_complexity"]
        .as_array()
        .expect("cleared_complexity array");
    assert_eq!(cleared.len(), 1, "{doc:#}");
    assert_eq!(cleared[0]["path"], "app/src/main.rs");
}

#[test]
fn cleared_complexity_ignores_cyclomatic_only_and_unchanged_suppressed_functions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cyclomatic = 1
max-cognitive = 5
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = cyclo_only(true);
    let _ = suppressed(true, true, true);
}

fn cyclo_only(a: bool) -> u32 {
    if a { 1 } else { 0 }
}

fn suppressed(a: bool, b: bool, c: bool) -> u32 {
    if a {
        if b {
            if c { 1 } else { 2 }
        } else {
            3
        }
    } else {
        4
    }
}
",
    );
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);

    // Clear cyclo_only (which never exceeded max-cognitive) and suppress
    // suppressed without reducing its cognitive complexity.
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = cyclo_only(true);
    let _ = suppressed(true, true, true);
}

fn cyclo_only(a: bool) -> u32 {
    u32::from(a)
}

// fallow-ignore-next-line complexity -- legacy parser
fn suppressed(a: bool, b: bool, c: bool) -> u32 {
    if a {
        if b {
            if c { 1 } else { 2 }
        } else {
            3
        }
    } else {
        4
    }
}
",
    );

    let (doc, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{doc:#}");
    assert!(doc.get("cleared_complexity").is_none(), "{doc:#}");
}

fn weakening_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cognitive = 10

[workspace.metadata.fallow.rules]
unused-dependency = "error"
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"
publish = false
"#,
    );
    write(
        root,
        "app/src/main.rs",
        r"fn main() {}

#[cfg(test)]
mod tests {
    #[test]
    fn works() {
        assert_eq!(1 + 1, 2);
        assert_ne!(1, 2);
    }
}
",
    );
    write(
        root,
        ".github/workflows/ci.yml",
        "jobs:\n  ci:\n    steps:\n      - run: cargo audit\n",
    );
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    dir
}

#[test]
fn audit_fail_on_weakening_detects_all_kinds_and_respects_report_only() {
    let dir = weakening_repo();
    let root = dir.path();

    // Clean change: no weakening signals, bare --fail-on-weakening passes.
    write(
        root,
        "app/src/main.rs",
        r"fn main() { let _ = 1; }

#[cfg(test)]
mod tests {
    #[test]
    fn works() {
        assert_eq!(1 + 1, 2);
        assert_ne!(1, 2);
    }
}
",
    );
    let (clean, code) = audit_json(root, &["--base", "main", "--fail-on-weakening"]);
    assert_eq!(code, Some(0), "{clean:#}");
    assert!(clean.get("weakening_signals").is_none(), "{clean:#}");
    assert_eq!(
        clean["gate_outcomes"]["weakening-signals"]["status"],
        "pass"
    );

    // Introduce all five weakening categories.
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cognitive = 25
cyclomatic-policy = "flat-match"

[workspace.metadata.fallow.rules]
unused-dependency = "warn"
"#,
    );
    write(
        root,
        "app/src/main.rs",
        r"// fallow-ignore-file complexity -- skip
fn main() {}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn works() {
        assert_eq!(1 + 1, 2);
    }
}
",
    );
    write(
        root,
        ".github/workflows/ci.yml",
        "jobs:\n  ci:\n    steps:\n      - run: cargo test\n",
    );

    // Bare --fail-on-weakening fails with exit 1 and reports all 5 kinds.
    let (weak, code) = audit_json(root, &["--base", "main", "--fail-on-weakening"]);
    assert_eq!(code, Some(1), "{weak:#}");
    assert_eq!(weak["gate_outcomes"]["weakening-signals"]["status"], "fail");
    assert_eq!(weak["gate_outcomes"]["weakening-signals"]["enforced"], true);
    let kinds: Vec<&str> = weak["weakening_signals"]
        .as_array()
        .expect("weakening_signals array")
        .iter()
        .filter_map(|s| s["kind"].as_str())
        .collect();
    for expected in [
        "test-weakened",
        "threshold-lowered",
        "suppression-added",
        "policy-relaxed",
        "security-check-removed",
    ] {
        assert!(
            kinds.contains(&expected),
            "missing `{expected}` in {kinds:?}"
        );
    }

    // Specific kind filtering works, and --report-only exits 0 with enforced=false.
    let (ro, code) = audit_json(
        root,
        &[
            "--base",
            "main",
            "--fail-on-weakening",
            "test-weakened,security-check-removed",
            "--report-only",
        ],
    );
    assert_eq!(code, Some(0), "{ro:#}");
    assert_eq!(ro["gate_outcomes"]["weakening-signals"]["status"], "fail");
    assert_eq!(ro["gate_outcomes"]["weakening-signals"]["enforced"], false);
}

#[test]
fn audit_worsened_policies_distinguish_worse_vs_equal_inherited_findings() {
    let dir = complex_repo();
    let root = dir.path();

    // Touch the complex function without making it worse: no worsened flag.
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = compute(true, true, true);
}

fn compute(a: bool, b: bool, c: bool) -> u32 {
    let _note = 1;
    if a {
        if b {
            if c {
                1
            } else {
                2
            }
        } else {
            3
        }
    } else {
        4
    }
}
",
    );
    let (equal, code) = audit_json(root, &["--base", "main", "--worsened", "error"]);
    assert_eq!(code, Some(0), "{equal:#}");
    assert_eq!(equal["verdict"], "pass");
    assert!(equal["attribution"].get("worsened_count").is_none());

    // Now make the inherited complex function strictly worse.
    write(
        root,
        "app/src/main.rs",
        r"fn main() {
    let _ = compute(true, true, true, true);
}

fn compute(a: bool, b: bool, c: bool, d: bool) -> u32 {
    if a {
        if b {
            if c {
                if d { 0 } else { 1 }
            } else {
                2
            }
        } else {
            3
        }
    } else {
        4
    }
}
",
    );

    // Default (`warn`): surfaces worsened finding as warn, exits 0.
    let (warn_doc, code) = audit_json(root, &["--base", "main"]);
    assert_eq!(code, Some(0), "{warn_doc:#}");
    assert_eq!(warn_doc["verdict"], "warn");
    assert_eq!(warn_doc["attribution"]["worsened_count"], 1);
    let finding = &warn_doc["findings"][0];
    assert_eq!(finding["introduced"], false);
    assert_eq!(finding["worsened"], true);
    assert!(
        finding["head_metric"].as_u64() > finding["base_metric"].as_u64(),
        "{finding:#}"
    );

    // `--worsened error`: fails the gate with exit 1.
    let (err_doc, code) = audit_json(root, &["--base", "main", "--worsened", "error"]);
    assert_eq!(code, Some(1), "{err_doc:#}");
    assert_eq!(err_doc["verdict"], "fail");

    // `--worsened off`: stays pass and exits 0.
    let (off_doc, code) = audit_json(root, &["--base", "main", "--worsened", "off"]);
    assert_eq!(code, Some(0), "{off_doc:#}");
    assert_eq!(off_doc["verdict"], "pass");
}

#[test]
fn audit_staged_ignores_unstaged_dirty_edits_and_respects_custom_git_index_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-cognitive = 3
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"
publish = false
"#,
    );
    write(root, "app/src/main.rs", "fn main() {}\n");
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);

    // Stage a clean change.
    write(root, "app/src/main.rs", "fn main() { let _ = 1; }\n");
    git(root, &["add", "app/src/main.rs"]);

    // Add a dirty unstaged violation AND an untracked unused .rs file in the working tree.
    write(
        root,
        "app/src/main.rs",
        r"fn main() { let _ = dirty(true, true, true); }
fn dirty(a: bool, b: bool, c: bool) -> u32 {
    if a { if b { if c { 1 } else { 2 } } else { 3 } } else { 4 }
}
",
    );
    write(root, "app/src/untracked_unused.rs", "pub fn orphan() {}\n");

    // `--staged` sees ONLY the staged clean edit, so it passes!
    let (staged_clean, code) = audit_json(root, &["--staged"]);
    assert_eq!(code, Some(0), "{staged_clean:#}");
    assert_eq!(staged_clean["verdict"], "pass");
    assert_eq!(staged_clean["base_ref"], "HEAD");

    // Now build a custom temporary index with the dirty violation staged,
    // while leaving the default git index clean.
    let alt_index = root.join(".git/tmp-alt-index");
    fs::copy(root.join(".git/index"), &alt_index).expect("copy index");
    let add_alt = Command::new("git")
        .args(["add", "app/src/main.rs"])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_INDEX_FILE", &alt_index)
        .output()
        .expect("git add alt index");
    assert!(add_alt.status.success(), "{add_alt:?}");

    let output = Command::new(BIN)
        .args([
            "fallow",
            "audit",
            "--offline",
            "--quiet",
            "--format",
            "json",
            "--staged",
        ])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_INDEX_FILE", &alt_index)
        .env_remove("FALLOW_AUDIT_BASE")
        .env_remove("FALLOW_NO_CACHE")
        .output()
        .expect("run audit --staged with GIT_INDEX_FILE");
    let alt_doc: Value = serde_json::from_slice(&output.stdout).expect("valid json");
    assert_eq!(output.status.code(), Some(1), "{alt_doc:#}");
    assert_eq!(alt_doc["verdict"], "fail");
    let _ = fs::remove_file(&alt_index);
}

#[test]
fn audit_fail_on_weakening_rejects_gate_all_and_catches_rename_config_and_cfg_twins() {
    let dir = weakening_repo();
    let root = dir.path();
    write(
        root,
        "app/tests/a.rs",
        "#[test]\nfn alpha() { assert_eq!(1, 1); }\n",
    );
    write(root, "app/tests/common/mod.rs", "pub fn helper() {}\n");
    write(
        root,
        "app/src/lib.rs",
        r"#[cfg(unix)]
#[test]
fn twin() {
    assert_eq!(1, 1);
}

#[cfg(windows)]
#[test]
fn twin() {
    assert_eq!(1, 1);
    assert_ne!(1, 2);
}
",
    );
    commit(root);
    git(root, &["checkout", "-q", "-b", "regressions"]);

    // B1: `--fail-on-weakening` + `--gate all` exits 2.
    let (err_doc, code) = audit_json(
        root,
        &["--base", "feature", "--gate", "all", "--fail-on-weakening"],
    );
    assert_eq!(code, Some(2), "{err_doc:#}");

    // B7 + Polish 13: touching a file with duplicate #[cfg] test names and
    // deleting a zero-test helper produces zero weakening signals.
    write(
        root,
        "app/src/lib.rs",
        r"// comment
#[cfg(unix)]
#[test]
fn twin() {
    assert_eq!(1, 1);
}

#[cfg(windows)]
#[test]
fn twin() {
    assert_eq!(1, 1);
    assert_ne!(1, 2);
}
",
    );
    fs::remove_file(root.join("app/tests/common/mod.rs")).expect("remove helper");
    let (clean, code) = audit_json(root, &["--base", "feature", "--fail-on-weakening"]);
    assert_eq!(code, Some(0), "{clean:#}");
    assert!(clean.get("weakening_signals").is_none(), "{clean:#}");

    // B2 + B4 + B5 + B6: rename test out of scope, delete stricter max-cognitive,
    // and add package-level `deps.ignored` in inline table.
    git(root, &["mv", "app/tests/a.rs", "app/tests/a.rs.bak"]);
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow]
deps = { ignored = ["serde"] }
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"
publish = false

[package.metadata.fallow]
deps = { ignored = ["anyhow"] }
"#,
    );
    let (doc, code) = audit_json(root, &["--base", "feature", "--fail-on-weakening"]);
    assert_eq!(code, Some(1), "{doc:#}");
    let details: Vec<&str> = doc["weakening_signals"]
        .as_array()
        .expect("signals")
        .iter()
        .filter_map(|s| s["detail"].as_str())
        .collect();
    assert!(
        details.iter().any(|d| d.contains("app/tests/a.rs")),
        "{details:?}"
    );
    assert!(
        details.iter().any(|d| d.contains("max-cognitive")),
        "{details:?}"
    );
    assert!(
        details
            .iter()
            .any(|d| d.contains("deps.ignored") && d.contains("serde")),
        "{details:?}"
    );
    assert!(details.iter().any(|d| d.contains("anyhow")), "{details:?}");
}

#[test]
fn audit_worsened_does_not_cross_compare_unrelated_clone_groups_in_same_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.duplication]
min-tokens = 15
min-lines = 3
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"
publish = false
"#,
    );
    let src = r"pub fn main() {
    let _ = (a1(1), a2(1), b1(1), b2(1));
}
fn a1(x: i32) -> i32 {
    let p = x + 1;
    let q = p * 2;
    let r = q - 3;
    r + p
}
fn a2(x: i32) -> i32 {
    let p = x + 1;
    let q = p * 2;
    let r = q - 3;
    r + p
}
fn b1(x: i32) -> i32 {
    let u = x + 10;
    let v = u * 20;
    let w = v - 30;
    let y = w + 40;
    let z = y * 50;
    z + u + v + w
}
fn b2(x: i32) -> i32 {
    let u = x + 10;
    let v = u * 20;
    let w = v - 30;
    let y = w + 40;
    let z = y * 50;
    z + u + v + w
}
";
    write(root, "app/src/main.rs", src);
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "feature"]);

    // Touch the file without worsening either clone group.
    write(root, "app/src/main.rs", &format!("// touch\n{src}"));
    let (doc, code) = audit_json(root, &["--base", "main", "--worsened", "error"]);
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["verdict"], "pass");
    assert!(
        doc["attribution"].get("worsened_count").is_none(),
        "{doc:#}"
    );
}

#[test]
fn audit_staged_checks_file_growth_and_survives_broken_unstaged_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app"]
resolver = "3"

[workspace.metadata.fallow.health]
max-file-lines = 5
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"
publish = false
"#,
    );
    write(
        root,
        "app/src/main.rs",
        "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n    let d = 4;\n    let _ = a + b + c + d;\n}\n",
    );
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);

    // Stage a 1-line growth of an already-over-limit file.
    write(
        root,
        "app/src/main.rs",
        "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n    let d = 4;\n    let e = 5;\n    let _ = a + b + c + d + e;\n}\n",
    );
    git(root, &["add", "app/src/main.rs"]);

    // Corrupt Cargo.toml in the working tree (unstaged!).
    write(root, "Cargo.toml", "not valid toml = [[[\n");

    let (doc, code) = audit_json(root, &["--staged"]);
    assert_eq!(code, Some(1), "{doc:#}");
    assert_eq!(doc["verdict"], "fail");
    assert!(
        doc["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .filter_map(|f| f["rule"].as_str())
            .any(|rule| rule == "grown-file"),
        "{doc:#}"
    );
}

#[cfg(unix)]
#[test]
fn audit_staged_in_subfolder_workspace_rejects_escaping_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "ws/Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "ws/app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "ws/app/src/main.rs", "fn main() {}\n");
    write(root, ".gitignore", "target\n");
    git(root, &["init", "-q"]);
    commit(root);

    let link = root.join("ws/app/src/escape.rs");
    std::os::unix::fs::symlink("../../../../etc/passwd", &link).expect("create symlink");
    git(root, &["add", "ws/app/src/escape.rs"]);

    let (doc, code) = audit_json(&root.join("ws"), &["--staged"]);
    assert_eq!(code, Some(2), "{doc:#}");
    assert!(
        doc["message"]
            .as_str()
            .is_some_and(|m| m.contains("symlink") && m.contains("outside")),
        "{doc:#}"
    );
}
