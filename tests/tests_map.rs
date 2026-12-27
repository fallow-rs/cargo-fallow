//! Black-box test of `tests map`: real cargo, rustc, nextest and LLVM tools.
//!
//! The Windows job of the CI has no `llvm-tools` component, so the file is for
//! Unix only.
#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command as Process;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{Value, json};

/// The time limit of one map build.
const RUN_TIMEOUT: Duration = Duration::from_secs(280);

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[lints.rust]\nunexpected_cfgs = { level = \"warn\", check-cfg = ['cfg(special)'] }\n\n[workspace]\n";

/// `answer` exists only with `--cfg special`, and the test calls it.
const LIB: &str = "#[cfg(special)]\npub fn answer() -> u8 {\n    42\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn the_flag_is_set() {\n        assert_eq!(super::answer(), 42);\n    }\n}\n";

/// A `[target]` table: cargo joins it with a `[target]` table of the Cargo home,
/// so the config of a developer machine cannot hide the flag.
const CONFIG: &str = "[target.'cfg(all())']\nrustflags = [\"--cfg\", \"special\"]\n";

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn git(root: &Path, args: &[&str]) {
    let output = Process::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(output.status.success(), "{output:?}");
}

fn build_map(root: &Path, expected_tests: usize, unmapped: usize) -> (Value, String) {
    write(root, ".gitignore", "target/\nmap.json\n");
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "start"]);
    // The wrapper of the user records a call and starts the compiler.
    let tools = tempfile::tempdir().expect("create a temporary directory");
    let calls = tools.path().join("calls");
    let wrapper = tools.path().join("wrap.sh");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec \"$@\"\n",
        calls.display()
    );
    fs::write(&wrapper, script).expect("write the wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .expect("make the wrapper executable");

    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .args(["fallow", "tests", "map", "--format", "json", "--offline"])
        .args(["--no-default-features", "--out", "map.json"])
        .current_dir(root)
        .env("MBX_DISABLE", "1")
        // An outer nextest run names its own profile, and a fixture has no such profile.
        .env_remove("NEXTEST_PROFILE")
        // The map goes under the target folder of the fixture.
        .env_remove("CARGO_TARGET_DIR")
        // The Cargo config file of the fixture must be the flag source.
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env("RUSTC_WRAPPER", &wrapper)
        .timeout(RUN_TIMEOUT)
        .output()
        .expect("the binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("a JSON report");
    assert_eq!(report["tests"], expected_tests, "{report}");
    assert_eq!(report["unmapped"], unmapped, "{report}");
    let text = fs::read_to_string(root.join("map.json")).expect("read the map");
    let map: Value = serde_json::from_str(&text).expect("a map");
    let calls = fs::read_to_string(calls).expect("the wrapper of the user ran");
    (map, calls)
}

/// The fixture builds only with the flag of its Cargo config file.
#[test]
fn the_map_build_keeps_the_flags_and_the_wrapper_of_the_user() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", LIB);
    write(root, ".cargo/config.toml", CONFIG);
    let (map, calls) = build_map(root, 1, 0);
    assert_eq!(map["feature_flags"], json!(["--no-default-features"]));
    // Line 3 is the body of `answer`. The only test runs it.
    let file = &map["files"]["src/lib.rs"];
    let holds_line_3 = |range: &Value| {
        let (Some(start), Some(end)) = (range[0].as_u64(), range[1].as_u64()) else {
            return false;
        };
        (start..=end).contains(&3)
    };
    let index = file["functions"]
        .as_array()
        .and_then(|functions| functions.iter().position(holds_line_3))
        .expect("a function that holds line 3");
    assert_eq!(file["tests"][index], json!([0]), "{map}");
    assert!(calls.contains("--crate-name fixture "));
}

fn write_crate(dir: &Path, name: &str, config: &str, source: &str) {
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{config}\n"
    );
    write(dir, "Cargo.toml", &manifest);
    write(dir, "src/lib.rs", source);
}

#[test]
fn the_map_covers_crates_by_path_and_a_closure_in_an_external_generic() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = &dir.path().join("project");
    write_crate(
        root,
        "app",
        r#"[workspace]
members = ["macros", "consumer"]
exclude = ["excluded"]

[dependencies]
outside = { path = "../project-other" }
excluded = { path = "excluded" }"#,
        "#[test]\nfn callback() {\n    let value = outside::call(|| excluded::answer(42u8));\n    assert_eq!(value, 42);\n}\n",
    );
    write_crate(
        &dir.path().join("project-other"),
        "outside",
        "",
        "pub fn call<F: FnOnce() -> u8>(f: F) -> u8 { f() }\n",
    );
    write_crate(
        &root.join("excluded"),
        "excluded",
        "",
        "pub fn answer<T: Into<u8>>(n: T) -> u8 { n.into() }\n",
    );
    write_crate(
        &root.join("macros"),
        "macros",
        "[lib]\nproc-macro = true",
        "fn answer() -> u8 { 42 }\n#[test]\nfn unit() { assert_eq!(answer(), 42); }\n",
    );
    // The outside dependency compiles a second copy of the local generic.
    write_crate(
        &dir.path().join("bridge"),
        "bridge",
        "[dependencies]\nexcluded = { path = \"../project/excluded\" }",
        "pub fn indirect() -> u8 { excluded::answer(true) }\n",
    );
    write_crate(
        &root.join("consumer"),
        "consumer",
        "[dependencies]\nbridge = { path = \"../../bridge\" }",
        "#[test]\nfn via_bridge() { assert_eq!(bridge::indirect(), 1); }\n",
    );

    let (map, calls) = build_map(root, 2, 1);
    assert_eq!(
        map["unmapped"],
        json!([{"binary_id": "consumer", "name": "via_bridge"}])
    );
    let outside = calls
        .lines()
        .find(|call| call.contains("--crate-name outside "))
        .expect("the compiler built the outside dependency");
    assert!(!outside.contains("instrument-coverage"), "{outside}");
    for (path, line, test) in [
        ("src/lib.rs", 3, "callback"),
        ("excluded/src/lib.rs", 1, "callback"),
        ("macros/src/lib.rs", 1, "unit"),
    ] {
        let file = &map["files"][path];
        let index = file["functions"]
            .as_array()
            .and_then(|ranges| {
                ranges
                    .iter()
                    .position(|range| *range == json!([line, line]))
            })
            .unwrap_or_else(|| panic!("missing function at {path}:{line} in {map}"));
        let id = map["tests"]
            .as_array()
            .and_then(|tests| tests.iter().position(|entry| entry["name"] == test))
            .expect("a mapped test");
        assert_eq!(file["tests"][index], json!([id]), "{map}");
    }
}
