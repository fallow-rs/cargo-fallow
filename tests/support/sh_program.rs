//! A program for a test that has a POSIX shell script as its body.

use std::path::{Path, PathBuf};

/// Writes a program that runs `script` and returns the path to start it.
///
/// `path` has no extension. On Unix, the script file is the program.
#[cfg(unix)]
pub fn sh_program(path: &Path, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::write(path, script).expect("write the script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make the script executable");
    path.to_path_buf()
}

/// The `sh` of Git for Windows. An installation can have only `git` on the `PATH`.
#[cfg(windows)]
pub fn git_sh() -> PathBuf {
    let output = std::process::Command::new("git")
        .arg("--exec-path")
        .output()
        .expect("run git");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
        .ancestors()
        .map(|folder| folder.join("bin/sh.exe"))
        .find(|sh| sh.is_file())
        .expect("Git for Windows has a shell")
}

/// Writes a program that runs `script` and returns the path to start it.
///
/// `path` has no extension. Windows does not start a script file, and a search
/// of the `PATH` finds only an `.exe` file. So a small launcher with the name of
/// the program runs the script next to it with the `sh` of Git for Windows.
#[cfg(windows)]
pub fn sh_program(path: &Path, script: &str) -> PathBuf {
    std::fs::write(path.with_extension("sh"), script).expect("write the script");
    let program = path.with_extension("exe");
    std::fs::copy(launcher(), &program).expect("copy the launcher");
    program
}

/// The arguments stay as they are: without the variables, the shell changes an
/// argument that looks like a POSIX path and expands `*` and `?` in each argument.
/// A signal ends the shell with its number above the low byte of the exit code. A
/// caller that reads only the low byte then sees a success.
#[cfg(windows)]
const LAUNCHER: &str = r#"
fn main() {
    let script = std::env::current_exe().unwrap().with_extension("sh");
    let status = std::process::Command::new(SH)
        .arg(script)
        .args(std::env::args_os().skip(1))
        .env("MSYS", "noglob")
        .env("MSYS_NO_PATHCONV", "1")
        .env("MSYS2_ARG_CONV_EXCL", "*")
        .status()
        .unwrap();
    let code = status.code().unwrap_or(1);
    std::process::exit(if code > 255 { 128 + (code >> 8 & 0x7f) } else { code });
}
"#;

/// Compiles the launcher once for all test processes.
#[cfg(windows)]
fn launcher() -> PathBuf {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};

    let text = format!("const SH: &str = {:?};{LAUNCHER}", git_sh());
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let shared = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sh-launcher-{:016x}.exe", hasher.finish()));
    if shared.is_file() {
        return shared;
    }
    let build = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create a build folder");
    let source = build.path().join("launcher.rs");
    let program = build.path().join("launcher.exe");
    std::fs::write(&source, text).expect("write the launcher");
    let output = std::process::Command::new("rustc")
        .args(["--edition", "2024", "-o"])
        .args([&program, &source])
        .output()
        .expect("run rustc");
    assert!(output.status.success(), "{output:?}");
    // Another test process can win the race. Its launcher is the same.
    if let Err(err) = std::fs::rename(&program, &shared) {
        assert!(shared.is_file(), "keep the launcher: {err}");
    }
    shared
}
