//! A demo package and the `mutation` command on it.

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

pub const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n";

pub fn fixture(lib: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::create_dir_all(dir.path().join("src")).expect("create src");
    fs::write(dir.path().join("Cargo.toml"), MANIFEST).expect("write the manifest");
    fs::write(dir.path().join("src/lib.rs"), lib).expect("write the library");
    dir
}

pub fn mutation(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .env("MBX_DISABLE", "1")
        // An outer nextest run names its own profile, and a fixture has no such profile.
        .env_remove("NEXTEST_PROFILE")
        // The cache of a fixture goes to the target folder. A shared folder of the
        // outer run gives a journal from an earlier run.
        .env_remove("CARGO_TARGET_DIR")
        .arg("mutation")
        .args(args)
        .output()
        .expect("run the binary");
    (
        output.status.code(),
        String::from_utf8(output.stdout).expect("read UTF-8"),
    )
}

pub fn json(root: &Path, args: &[&str]) -> Value {
    let args = [args, &["--format", "json"]].concat();
    let (code, stdout) = mutation(root, &args);
    assert_eq!(code, Some(0), "{stdout}");
    serde_json::from_str(&stdout).expect("read the report")
}
