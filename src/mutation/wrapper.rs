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

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Command, ExitCode};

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
    let real_rustdoc = std::env::var_os(REAL_RUSTDOC)?;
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
    Some(start(command))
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
}
