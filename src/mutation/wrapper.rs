//! The compiler wrapper of each build: the `cargo-fallow` binary itself.
//!
//! cargo takes its flags from one source only: `CARGO_ENCODED_RUSTFLAGS`, else
//! `RUSTFLAGS`, else the `[target]` keys of the config, else `build.rustflags`. So
//! an environment variable can replace the flags of the project, or the project can
//! replace the flags of this tool. A wrapper does neither. The flags of the tool go
//! first, so `--cap-lints` of cargo for a registry package stays in force.
//!
//! cargo runs the wrapper with the compiler path first, then the compiler
//! arguments. The wrapper starts the compiler with the same environment. A shell
//! script cannot do this: Dash drops each variable with a hyphen in its name, for
//! example `CARGO_BIN_EXE_demo-cli` (fallow-rs/cargo-fallow#255). The binary
//! needs no file on disk, so no other process can supply the wrapper.
//!
//! The wrapper has two modes. The `mutants` mode adds the lint cap and optional
//! extra flags for a primary package, and it takes the place of `rustdoc`. The
//! map mode of `tests map` adds the coverage flag to local host crates and keeps
//! the compiler wrapper of the user.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use crate::mutation::coverage::INSTRUMENT;
use crate::mutation::process::new_command;

/// The compiler flags of each build. The first flag keeps each lint at the warning
/// level. A switch has parentheses and can hold a comparison that the compiler can
/// see through, so the other flags keep those warnings out of the build output.
const BUILD_FLAGS: &str = "--cap-lints=warn -Aunused_parens -Aunused_comparisons";
/// The flag that keeps each lint of a doctest build at the warning level.
const CAP_LINTS: &str = "--cap-lints=warn";
/// The real `rustdoc`. A process with this variable is a wrapper.
const REAL_RUSTDOC: &str = "CARGO_FALLOW_REAL_RUSTDOC";
/// More compiler flags for the crates of the selected package.
const EXTRA_FLAGS: &str = "CARGO_FALLOW_EXTRA_FLAGS";
/// The compiler wrapper of the user in a map build of `tests map`, or an empty
/// text. A process with this variable is the wrapper of a map build, or its
/// target runner.
const NEXT_WRAPPER: &str = "CARGO_FALLOW_TESTS_NEXT_WRAPPER";
/// The host target triple of a map build. Compiler calls for another `--target`
/// (for example a guest target built from a build script) do not get the
/// coverage flag.
const HOST_TARGET: &str = "CARGO_FALLOW_TESTS_HOST";
/// The canonical workspace root of a map build.
const MAP_ROOT: &str = "CARGO_FALLOW_TESTS_ROOT";
/// The arguments that start the binary as the target runner of a map build.
/// cargo and nextest give one environment to the wrapper and to the runner, so
/// the wrapper must know the runner call.
pub const MAP_RUNNER_CALL: [&str; 2] = ["tests", "profile-runner"];

/// The variables that make the binary the compiler wrapper of a map build.
///
/// `next` is the wrapper of the user, or an empty string.
pub fn coverage_vars(this: &str, next: &str, host: &str, root: &str) -> [(String, String); 4] {
    [
        ("RUSTC_WRAPPER".to_owned(), this.to_owned()),
        (NEXT_WRAPPER.to_owned(), next.to_owned()),
        (HOST_TARGET.to_owned(), host.to_owned()),
        (MAP_ROOT.to_owned(), root.to_owned()),
    ]
}

/// Makes the binary the compiler wrapper of the builds of `command`.
///
/// `extra` reaches only the crates of the selected package. A wrapper of the user
/// does not run: a compile cache only adds doubt to a comparison.
pub fn add_compiler_flags(command: &mut Command, extra: &str) {
    let Ok(this) = std::env::current_exe() else {
        add_flags_to_env(command, extra);
        return;
    };
    let real_rustdoc = std::env::var_os("RUSTDOC")
        .or_else(|| std::env::var_os("CARGO_BUILD_RUSTDOC"))
        .unwrap_or_else(|| "rustdoc".into());
    command
        .env("RUSTC_WRAPPER", &this)
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .env("RUSTDOC", &this)
        .env(REAL_RUSTDOC, real_rustdoc)
        .env(EXTRA_FLAGS, extra);
}

/// Removes the wrapper from `command`. A test that starts cargo gets the plain
/// compiler and the `rustdoc` of the user.
pub fn remove(command: &mut Command) {
    command
        .env("RUSTC_WRAPPER", "")
        .env_remove(REAL_RUSTDOC)
        .env_remove(EXTRA_FLAGS);
    match std::env::var_os("RUSTDOC") {
        Some(own) => command.env("RUSTDOC", own),
        None => command.env_remove("RUSTDOC"),
    };
}

/// With no path to the binary there is no wrapper. There `RUSTFLAGS` replaces
/// the flags of the Cargo config, so it gets an addition. Without it, the config
/// variable joins the flags of the Cargo config.
fn add_flags_to_env(command: &mut Command, extra: &str) {
    let flags = format!("{BUILD_FLAGS} {extra}");
    let flags = flags.trim_end();
    command
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "");
    match std::env::var("RUSTFLAGS") {
        Ok(own) => command.env("RUSTFLAGS", format!("{own} {flags}")),
        Err(_) => command.env("CARGO_BUILD_RUSTFLAGS", flags),
    };
    // rustdoc reads its own flags. A doctest build also reads the lint levels of
    // the crate, and the switch can start a lint that the crate denies.
    match std::env::var("RUSTDOCFLAGS") {
        Ok(own) => command.env("RUSTDOCFLAGS", format!("{own} {CAP_LINTS}")),
        Err(_) => command.env("CARGO_BUILD_RUSTDOCFLAGS", CAP_LINTS),
    };
}

/// Runs the binary as the compiler wrapper when cargo started it as one.
///
/// `args` starts with the binary name. The result is `None` for a normal CLI call.
pub fn run_if_wrapper(args: &[OsString]) -> Option<ExitCode> {
    if let Some(real_rustdoc) = std::env::var_os(REAL_RUSTDOC) {
        let primary = std::env::var_os("CARGO_PRIMARY_PACKAGE").is_some_and(|v| !v.is_empty());
        let extra = std::env::var(EXTRA_FLAGS).unwrap_or_default();
        let (program, flags) = compiler_call(args, real_rustdoc, primary, &extra);
        let mut command = new_command(program);
        // The compiler, a proc macro and a doctest are no wrappers. So a doctest that
        // starts `cargo-fallow` gets a normal CLI call.
        command
            .args(flags)
            .env_remove(REAL_RUSTDOC)
            .env_remove(EXTRA_FLAGS);
        return Some(start(command));
    }
    let next = std::env::var_os(NEXT_WRAPPER)?;
    let host = std::env::var_os(HOST_TARGET);
    let command = coverage_command(args, &next, host.as_deref())?;
    Some(start(command))
}

/// Builds the child compiler command for a map build.
///
/// Restores `RUSTC_WRAPPER` to the wrapper of the user (or clears it) so a proc
/// macro or build script that starts cargo does not call this binary as a
/// wrapper without its mode variable.
fn coverage_command(args: &[OsString], next: &OsStr, host: Option<&OsStr>) -> Option<Command> {
    let (program, flags) = coverage_call(args, next, host, in_map_root())?;
    let mut command = new_command(program);
    command
        .args(flags)
        .env("RUSTC_WRAPPER", next)
        .env_remove(NEXT_WRAPPER)
        .env_remove(HOST_TARGET)
        .env_remove(MAP_ROOT);
    Some(command)
}

/// A local dependency can have source files in the map even if the workspace
/// excludes the crate.
fn in_map_root() -> bool {
    let (Some(root), Some(dir)) = (
        std::env::var_os(MAP_ROOT),
        std::env::var_os("CARGO_MANIFEST_DIR"),
    ) else {
        return false;
    };
    PathBuf::from(dir)
        .canonicalize()
        .is_ok_and(|path| path.starts_with(root))
}

/// The program and the arguments of a compiler call of a map build: the wrapper
/// of the user when one exists, the arguments of cargo, then the coverage flag
/// for local host builds. The flag goes last: a workspace wrapper of the user can
/// stand before the compiler path. The result is `None` for the runner call, a
/// `fallow` CLI call, flag-only calls, and no arguments.
fn coverage_call(
    args: &[OsString],
    next: &OsStr,
    host: Option<&OsStr>,
    in_root: bool,
) -> Option<(PathBuf, Vec<OsString>)> {
    let rest = args.get(1..).unwrap_or_default();
    let runner: Vec<OsString> = MAP_RUNNER_CALL.iter().map(OsString::from).collect();
    if rest.is_empty()
        || rest.starts_with(&runner)
        || rest[0] == "fallow"
        || rest[0].as_encoded_bytes().starts_with(b"-")
    {
        return None;
    }
    let add_coverage = in_root && !host.is_some_and(|host| for_other_target(rest, host));
    let next = (!next.is_empty()).then(|| next.to_owned());
    let extra = add_coverage
        .then(|| words(INSTRUMENT))
        .into_iter()
        .flatten();
    let mut call = next.into_iter().chain(rest.iter().cloned()).chain(extra);
    let program = call.next()?;
    Some((PathBuf::from(program), call.collect()))
}

fn for_other_target(args: &[OsString], host: &OsStr) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--target" {
            return iter.next().is_some_and(|target| target != host);
        }
        if let Some(target) = arg.as_encoded_bytes().strip_prefix(b"--target=") {
            return target != host.as_encoded_bytes();
        }
    }
    false
}

/// The program and the arguments of the real compiler.
///
/// As `RUSTC_WRAPPER`, the binary gets the compiler path first. As `RUSTDOC`, it
/// gets the arguments of `rustdoc`, and cargo starts each such call with a flag,
/// for example `-vV` or `--crate-type`, or with an `@` argument file.
fn compiler_call(
    args: &[OsString],
    real_rustdoc: OsString,
    primary: bool,
    extra: &str,
) -> (PathBuf, Vec<OsString>) {
    let rest = args.get(1..).unwrap_or_default();
    match rest.split_first() {
        Some((rustc, rest))
            if !rustc.as_encoded_bytes().starts_with(b"-")
                && !rustc.as_encoded_bytes().starts_with(b"@") =>
        {
            let mut flags = words(BUILD_FLAGS);
            if primary {
                flags.extend(words(extra));
            }
            flags.extend(rest.iter().cloned());
            (PathBuf::from(rustc), flags)
        }
        _ => {
            let mut flags = words(CAP_LINTS);
            flags.extend(rest.iter().cloned());
            (PathBuf::from(real_rustdoc), flags)
        }
    }
}

fn words(text: &str) -> Vec<OsString> {
    text.split_whitespace().map(OsString::from).collect()
}

/// Replaces this process with the compiler. The process id, the open files and
/// the environment stay the same.
#[cfg(unix)]
fn start(mut command: Command) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = command.exec();
    failed(command.get_program(), &err)
}

/// Starts the compiler as a child and ends with its exit code. cargo reads only
/// success or failure, so a code over 255 becomes a plain failure.
#[cfg(not(unix))]
fn start(mut command: Command) -> ExitCode {
    match command.status() {
        Ok(status) => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(err) => failed(command.get_program(), &err),
    }
}

fn failed(program: &OsStr, err: &std::io::Error) -> ExitCode {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "error: cargo-fallow cannot start the compiler `{}`: {err}",
        program.to_string_lossy()
    );
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_rustc_role_adds_the_build_flags_before_the_arguments() {
        let args = os(&["cargo-fallow", "/bin/rustc", "--crate-name", "a"]);
        let (program, flags) = compiler_call(&args, "rustdoc".into(), false, "-C x");
        assert_eq!(program, PathBuf::from("/bin/rustc"));
        assert_eq!(
            flags,
            os(&[
                "--cap-lints=warn",
                "-Aunused_parens",
                "-Aunused_comparisons",
                "--crate-name",
                "a"
            ])
        );
    }

    #[test]
    fn only_the_selected_package_gets_the_extra_flags() {
        let args = os(&["cargo-fallow", "rustc", "-vV"]);
        let (_, flags) = compiler_call(&args, "rustdoc".into(), true, "-C instrument-coverage");
        assert_eq!(
            flags,
            os(&[
                "--cap-lints=warn",
                "-Aunused_parens",
                "-Aunused_comparisons",
                "-C",
                "instrument-coverage",
                "-vV"
            ])
        );
    }

    #[test]
    fn an_argument_file_goes_to_rustdoc() {
        let args = os(&["cargo-fallow", "@/target/cargo-argfile.1"]);
        let (program, flags) = compiler_call(&args, "rustdoc".into(), false, "");
        assert_eq!(program, PathBuf::from("rustdoc"));
        assert_eq!(flags, os(&["--cap-lints=warn", "@/target/cargo-argfile.1"]));
    }

    #[test]
    fn the_rustdoc_role_caps_the_lints_of_the_real_rustdoc() {
        let args = os(&["cargo-fallow", "--crate-type", "lib", "src/lib.rs"]);
        let (program, flags) = compiler_call(&args, "/tc/my rustdoc".into(), true, "-C x");
        assert_eq!(program, PathBuf::from("/tc/my rustdoc"));
        assert_eq!(
            flags,
            os(&["--cap-lints=warn", "--crate-type", "lib", "src/lib.rs"])
        );
    }

    #[test]
    fn a_map_build_adds_the_coverage_flag_after_the_arguments_of_cargo() {
        let args = os(&["cargo-fallow", "/bin/rustc", "--crate-name", "a"]);
        let flags = os(&["--crate-name", "a", "-C", "instrument-coverage"]);
        let host = Some(OsStr::new("aarch64-apple-darwin"));
        assert_eq!(
            coverage_call(&args, OsStr::new(""), host, true),
            Some((PathBuf::from("/bin/rustc"), flags.clone()))
        );
        // The wrapper of the user starts the compiler.
        let mut through = os(&["/bin/rustc"]);
        through.extend(flags);
        assert_eq!(
            coverage_call(&args, OsStr::new("/bin/cache"), host, true),
            Some((PathBuf::from("/bin/cache"), through))
        );
    }

    #[test]
    fn the_runner_call_of_a_map_build_is_no_compiler_call() {
        let host = Some(OsStr::new("aarch64-apple-darwin"));
        let runner = os(&[
            "cargo-fallow",
            "tests",
            "profile-runner",
            "/t/a-1",
            "--list",
        ]);
        assert_eq!(coverage_call(&runner, OsStr::new(""), host, true), None);
        let cli = os(&["cargo-fallow", "fallow", "deps", "--help"]);
        assert_eq!(coverage_call(&cli, OsStr::new(""), host, true), None);
        let flag = os(&["cargo-fallow", "--version"]);
        assert_eq!(coverage_call(&flag, OsStr::new(""), host, true), None);
        // Control: the version call of cargo is a compiler call.
        let version = os(&["cargo-fallow", "/bin/rustc", "-vV"]);
        assert!(coverage_call(&version, OsStr::new(""), host, true).is_some());
    }

    #[test]
    fn a_non_host_target_does_not_get_the_coverage_flag() {
        let host = Some(OsStr::new("aarch64-apple-darwin"));
        let guest = os(&[
            "cargo-fallow",
            "/bin/rustc",
            "--target",
            "wasm32-unknown-unknown",
            "src/lib.rs",
        ]);
        assert_eq!(
            coverage_call(&guest, OsStr::new(""), host, true),
            Some((
                PathBuf::from("/bin/rustc"),
                os(&["--target", "wasm32-unknown-unknown", "src/lib.rs"]),
            ))
        );
        let guest_eq = os(&[
            "cargo-fallow",
            "/bin/rustc",
            "--target=wasm32-unknown-unknown",
            "src/lib.rs",
        ]);
        assert_eq!(
            coverage_call(&guest_eq, OsStr::new(""), host, true),
            Some((
                PathBuf::from("/bin/rustc"),
                os(&["--target=wasm32-unknown-unknown", "src/lib.rs"]),
            ))
        );
        // Control: an explicit host target still gets the coverage flag.
        let same = os(&[
            "cargo-fallow",
            "/bin/rustc",
            "--target",
            "aarch64-apple-darwin",
            "src/lib.rs",
        ]);
        assert_eq!(
            coverage_call(&same, OsStr::new(""), host, true),
            Some((
                PathBuf::from("/bin/rustc"),
                os(&[
                    "--target",
                    "aarch64-apple-darwin",
                    "src/lib.rs",
                    "-C",
                    "instrument-coverage",
                ]),
            ))
        );
    }

    #[test]
    fn coverage_command_restores_rustc_wrapper_and_clears_mode_vars() {
        let args = os(&["cargo-fallow", "/bin/rustc", "--crate-name", "a"]);
        let host = Some(OsStr::new("aarch64-apple-darwin"));
        let Some(command) = coverage_command(&args, OsStr::new("/bin/cache"), host) else {
            panic!("expected a compiler command");
        };
        let envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("RUSTC_WRAPPER"), Some(OsStr::new("/bin/cache")))));
        assert!(envs.contains(&(OsStr::new(NEXT_WRAPPER), None)));
        assert!(envs.contains(&(OsStr::new(HOST_TARGET), None)));
        assert!(envs.contains(&(OsStr::new(MAP_ROOT), None)));
    }
}
