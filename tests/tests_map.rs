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

/// The map build must not replace a flag source or the compiler wrapper of the
/// user. The fixture builds only with the flag of its Cargo config file.
#[test]
fn the_map_build_keeps_the_flags_and_the_wrapper_of_the_user() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", LIB);
    write(root, ".cargo/config.toml", CONFIG);
    write(root, ".gitignore", "target/\nmap.json\n");
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "start"]);
    // The wrapper of the user records a call and starts the compiler.
    let tools = tempfile::tempdir().expect("create a temporary directory");
    let calls = tools.path().join("calls");
    let wrapper = tools.path().join("wrap.sh");
    let script = format!(
        "#!/bin/sh\necho call >> '{}'\nexec \"$@\"\n",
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
    assert_eq!(report["tests"], 1, "{report}");
    assert_eq!(report["unmapped"], 0, "{report}");
    let text = fs::read_to_string(root.join("map.json")).expect("read the map");
    let map: Value = serde_json::from_str(&text).expect("a map");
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
    assert!(
        calls.is_file(),
        "the wrapper of the user did not start the compiler"
    );
}
