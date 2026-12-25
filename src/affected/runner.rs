//! The target runner of a map build.
//!
//! `cargo fallow tests map` makes nextest start each test binary through this
//! runner. The runner gives each test process its own profile folder, so one
//! parallel nextest run gives the data of each test. After the test ends, the
//! runner lists the functions that ran, keeps that short list, and deletes the
//! raw profiles, which can be 20 MB each.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::xxh3_64;

use crate::mutation::process::new_command;

/// The folder of the profile folders. The map build sets it.
pub const PROFILES_ENV: &str = "CARGO_FALLOW_TESTS_PROFILES";
/// The path of `llvm-profdata`. The map build sets it.
pub const PROFDATA_ENV: &str = "CARGO_FALLOW_TESTS_PROFDATA";
/// The runner that was in force before the map build, as a JSON list of the
/// program and its arguments. The runner starts the test binary through it.
pub const NEXT_RUNNER_ENV: &str = "CARGO_FALLOW_TESTS_NEXT_RUNNER";
/// The variables that the map build set, with the value of the user before the
/// build, as a JSON object of a name and a string or `null`. The test process
/// gets the value of the user back: a test that starts cargo or a binary of the
/// workspace must not run the instrumented build or this runner again.
pub const RESTORE_ENV: &str = "CARGO_FALLOW_TESTS_RESTORE";

/// The name of the record file of one test.
pub const RECORD: &str = "test.json";
/// The name of the folder with one raw profile of each binary. The map build
/// reads the function list of each binary from these profiles.
pub const SEED: &str = "seed";

/// The record of one test run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The path of the test binary.
    pub binary: PathBuf,
    /// The test name.
    pub name: String,
    /// True when the test passed and each profile converted.
    pub usable: bool,
    /// The hash of the name of each function that ran, sorted.
    pub functions: Vec<u64>,
}

/// The hash of a function name. The map build uses the same hash for the names
/// in the export of `llvm-cov`.
pub fn name_hash(name: &str) -> u64 {
    xxh3_64(name.as_bytes())
}

/// The test name in the arguments of a libtest binary: the value after
/// `--exact`. A list call or another call has no test name.
pub fn test_name(args: &[OsString]) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == "--exact")
        .and_then(|pair| pair[1].to_str())
        .map(str::to_owned)
}

/// Runs one test binary and returns its exit code. `args` starts with the
/// binary.
pub fn run(args: &[OsString]) -> u8 {
    match run_inner(args) {
        Ok(code) => code,
        Err(err) => {
            crate::console::warn(&format!("the test map runner failed: {err}"));
            101
        }
    }
}

fn run_inner(args: &[OsString]) -> io::Result<u8> {
    let Some((binary, rest)) = args.split_first() else {
        return Err(io::Error::other("no test binary"));
    };
    let root = std::env::var_os(PROFILES_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(format!("{PROFILES_ENV} is not set")))?;
    let name = test_name(rest);
    let folder = match &name {
        Some(name) => {
            let key = format!("{}|{name}", binary.to_string_lossy());
            root.join(format!("t-{:016x}", xxh3_64(key.as_bytes())))
        }
        // A list call writes the profile with each function of the binary. One
        // such profile for each binary is a seed.
        None => root.join("list"),
    };
    fs::create_dir_all(&folder)?;
    let cwd = std::env::current_dir()?;
    let before = default_profiles(&cwd);
    let status = start(binary, rest, &folder)?.wait()?;
    let code = exit_code(status);
    // A child with an empty environment writes `default*.profraw` in its working
    // folder. Another test in the same folder can be the writer, so each test
    // that sees a new file loses its data. The map build deletes the files.
    let lost = default_profiles(&cwd).difference(&before).next().is_some();
    if let Some(name) = name {
        let mut record = convert(&root, &folder, Path::new(binary), name, code == 0 && !lost);
        // A retry runs the test again in the same folder. The record keeps the
        // data of each attempt, and a failed attempt makes it unusable.
        let path = folder.join(RECORD);
        if let Some(earlier) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Record>(&text).ok())
        {
            record.usable &= earlier.usable;
            let mut functions: BTreeSet<u64> = record.functions.into_iter().collect();
            functions.extend(earlier.functions);
            record.functions = functions.into_iter().collect();
        }
        let text = serde_json::to_string(&record).map_err(io::Error::other)?;
        fs::write(path, text)?;
    } else {
        keep_seeds(&root, &folder);
    }
    Ok(code)
}

fn start(binary: &OsString, rest: &[OsString], folder: &Path) -> io::Result<std::process::Child> {
    let next: Vec<String> = std::env::var(NEXT_RUNNER_ENV)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut command = match next.split_first() {
        Some((program, runner_args)) => {
            let mut command = new_command(program);
            command.args(runner_args).arg(binary);
            command
        }
        None => new_command(binary),
    };
    let restore: BTreeMap<String, Option<String>> = std::env::var(RESTORE_ENV)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    for (key, value) in restore {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    command
        .args(rest)
        .env("LLVM_PROFILE_FILE", folder.join("%p-%m.profraw"))
        .env_remove(PROFILES_ENV)
        .env_remove(PROFDATA_ENV)
        .env_remove(NEXT_RUNNER_ENV)
        .env_remove(RESTORE_ENV)
        .spawn()
}

fn exit_code(status: std::process::ExitStatus) -> u8 {
    match status.code() {
        Some(code) => u8::try_from(code).unwrap_or(1),
        None => signal_code(status),
    }
}

#[cfg(unix)]
fn signal_code(status: std::process::ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;
    status
        .signal()
        .and_then(|signal| u8::try_from(128 + signal).ok())
        .unwrap_or(1)
}

#[cfg(not(unix))]
fn signal_code(_status: std::process::ExitStatus) -> u8 {
    1
}

/// Lists the functions of each profile of one test, keeps a seed of each binary
/// that has none yet, and deletes the other profiles.
fn convert(root: &Path, folder: &Path, binary: &Path, name: String, passed: bool) -> Record {
    let mut functions = BTreeSet::new();
    let found = profiles(folder);
    // A test process always writes a profile. No profile means lost data.
    let mut usable = passed && !found.is_empty();
    for profile in found {
        if usable {
            match covered(&profile) {
                Some(names) => functions.extend(names.iter().map(|name| name_hash(name))),
                None => usable = false,
            }
        }
        if !keep_seed(root, &profile) {
            // A failed removal only leaves a file in the work folder.
            let _ = fs::remove_file(&profile);
        }
    }
    Record {
        binary: binary.to_path_buf(),
        name,
        usable,
        functions: functions.into_iter().collect(),
    }
}

fn keep_seeds(root: &Path, folder: &Path) {
    for profile in profiles(folder) {
        if !keep_seed(root, &profile) {
            // A failed removal only leaves a file in the work folder.
            let _ = fs::remove_file(&profile);
        }
    }
}

/// Moves the profile to the seed folder when the folder has no profile of its
/// binary yet. The `%m` part of the file name is the signature of the binary.
fn keep_seed(root: &Path, profile: &Path) -> bool {
    let Some(signature) = profile
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.rsplit_once('-'))
        .map(|(_, signature)| signature.to_owned())
    else {
        return false;
    };
    let seeds = root.join(SEED);
    if fs::create_dir_all(&seeds).is_err() {
        return false;
    }
    let target = seeds.join(format!("{signature}.profraw"));
    // A hard link fails when the target exists, so two runs never write one seed.
    if fs::hard_link(profile, &target).is_ok() {
        let _ = fs::remove_file(profile);
        return true;
    }
    false
}

/// The profiles with the default name in a folder.
pub fn default_profiles(folder: &Path) -> BTreeSet<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return BTreeSet::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("default") && name.ends_with(".profraw"))
        })
        .collect()
}

fn profiles(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "profraw"))
        .collect();
    found.sort();
    found
}

/// The names of the functions that ran, from `llvm-profdata show --covered`.
fn covered(profile: &Path) -> Option<Vec<String>> {
    let profdata = std::env::var_os(PROFDATA_ENV)?;
    let output = new_command(profdata)
        .args(["show", "--covered"])
        .arg(profile)
        .output()
        .ok()?;
    output.status.success().then(|| {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    #[test]
    fn the_test_name_is_the_value_after_exact() {
        let args: Vec<OsString> = ["--exact", "a::b", "--nocapture"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(test_name(&args).as_deref(), Some("a::b"));
        let list: Vec<OsString> = ["--list", "--format", "terse"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(test_name(&list), None);
    }

    #[test]
    fn one_seed_is_kept_for_each_binary() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let first = root.path().join("100-abc.profraw");
        let second = root.path().join("200-abc.profraw");
        fs::write(&first, "one").expect("write a profile");
        fs::write(&second, "two").expect("write a profile");
        assert!(keep_seed(root.path(), &first));
        assert!(!keep_seed(root.path(), &second));
        let seed = root.path().join(SEED).join("abc.profraw");
        assert_eq!(fs::read_to_string(seed).expect("read the seed"), "one");
        assert!(!first.exists());
        assert!(second.exists());
    }
}
