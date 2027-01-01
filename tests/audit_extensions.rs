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
