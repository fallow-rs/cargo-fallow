//! Primary output and additional files from the same run.

use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::Value;

use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::{console, fsio, section};

/// The file and JSON options of an analysis or a saved report.
#[derive(Args, Debug, Default, PartialEq, Eq)]
#[command(next_help_heading = "Output")]
pub struct Output {
    /// Write the primary output to this file instead of stdout.
    #[arg(short = 'o', long = "output-file", global = true, value_name = "PATH")]
    pub primary_file: Option<PathBuf>,
    /// Also write the full JSON report to this file.
    #[arg(long, global = true, value_name = "PATH")]
    pub json_file: Option<PathBuf>,
    /// Also write the SARIF log to this file.
    #[arg(long, global = true, value_name = "PATH")]
    pub sarif_file: Option<PathBuf>,
    /// Indent JSON, also with --lean or a review format.
    #[arg(long, global = true)]
    pub pretty: bool,
    /// Keep a compact summary and the findings in the primary JSON output.
    #[arg(long, global = true)]
    pub lean: bool,
}

impl Output {
    /// Reject conflicts before the run creates any file.
    pub fn validate(&self, format: Format, inputs: &[&Path]) -> Result<(), CliError> {
        if self.lean && format != Format::Json {
            return Err(invalid("`--lean` requires `--format json`"));
        }
        if self.pretty && self.json_file.is_none() && !format.is_json() {
            return Err(invalid("`--pretty` requires JSON output"));
        }
        let mut paths = Vec::new();
        for path in [&self.primary_file, &self.json_file, &self.sarif_file]
            .into_iter()
            .flatten()
        {
            let full = file_key(path)?;
            if paths.contains(&full) || inputs.iter().any(|p| file_key(p).is_ok_and(|p| p == full))
            {
                return Err(invalid("Use distinct paths for the input and output files"));
            }
            if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                return Err(invalid(format!("{} is not a regular file", path.display())));
            }
            if is_cargo_file(path) {
                return Err(invalid(format!(
                    "{} is a manifest or a lock file of Cargo",
                    path.display()
                )));
            }
            paths.push(full);
        }
        Ok(())
    }

    /// Render each requested format once. The full JSON file never uses the lean profile.
    pub fn write(
        &self,
        format: Format,
        render: &dyn Fn(Format) -> Result<String, CliError>,
    ) -> Result<(), CliError> {
        let mut primary = render(format)?;
        for (path, other) in [
            (&self.json_file, Format::Json),
            (&self.sarif_file, Format::Sarif),
        ] {
            if let Some(path) = path {
                if format == other {
                    write(path, &primary)?;
                } else {
                    write(path, &render(other)?)?;
                }
            }
        }
        if self.lean || (self.pretty && format.is_review()) {
            let mut value: Value =
                serde_json::from_str(&primary).map_err(|e| invalid(e.to_string()))?;
            if self.lean {
                lean(&mut value);
            }
            primary = if self.pretty {
                section::pretty(&value)?
            } else {
                compact(&value)?
            };
        }
        self.primary(&primary)
    }

    /// Write the primary report or the HTML map.
    pub fn primary(&self, text: &str) -> Result<(), CliError> {
        match &self.primary_file {
            Some(path) => write(path, text),
            None => console::write_report(text.trim_end()).map_err(|err| CliError::output(&err)),
        }
    }
}

/// The largest file that the check for a manifest reads.
const CARGO_FILE_CAP: u64 = 16 * 1024 * 1024;

/// True for a manifest or a lock file, also with another name: `Cargo.toml` can
/// be a link to it. No report has these tables. `project` and `root` are the old
/// names of `package`.
fn is_cargo_file(path: &Path) -> bool {
    let named = path
        .file_name()
        .is_some_and(|name| name == "Cargo.toml" || name == "Cargo.lock");
    named
        || path
            .metadata()
            .is_ok_and(|file| file.len() <= CARGO_FILE_CAP)
            && std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
                .is_some_and(|file| {
                    ["package", "workspace", "project", "root"]
                        .iter()
                        .filter_map(|name| file.get(name))
                        .any(|item| item.is_table_like() || item.is_array_of_tables())
                })
}

pub(super) fn compact(value: &Value) -> Result<String, CliError> {
    serde_json::to_string(value).map_err(|err| CliError::output(&std::io::Error::other(err)))
}

/// Compare a path before the analysis creates the file, also through a directory link.
fn file_key(path: &Path) -> Result<PathBuf, CliError> {
    if let Ok(existing) = fsio::canonical(path) {
        return Ok(existing);
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let dir = fsio::canonical(parent).map_err(|err| write_error(path, &err))?;
    let name = path
        .file_name()
        .ok_or_else(|| invalid("Expected an output file name"))?;
    Ok(dir.join(name))
}

fn write(path: &Path, text: &str) -> Result<(), CliError> {
    let mut bytes = text.trim_end().as_bytes().to_vec();
    if !bytes.is_empty() {
        bytes.push(b'\n');
    }
    fsio::write_owned(path, &bytes, fsio::Mode::Keep).map_err(|err| write_error(path, &err))
}

fn write_error(path: &Path, err: &std::io::Error) -> CliError {
    CliError::new(
        ErrorCode::OutputFailed,
        format!("Cannot write {}: {err}", path.display()),
    )
}

pub fn invalid(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::InvalidArgument, message)
}

fn lean(value: &mut Value) {
    if let Some(findings) = value["render"].get_mut("findings").map(Value::take) {
        value["findings"] = findings;
    }
    let Some(map) = value.as_object_mut() else {
        return;
    };
    map.retain(|name, _| {
        matches!(
            name.as_str(),
            "protocol_version"
                | "schema_version"
                | "type_aware"
                | "version"
                | "language"
                | "kind"
                | "summary"
                | "total_issues"
                | "gate_outcomes"
                | "findings"
                | "health"
                | "checks"
                | "hotspots"
                | "file_scores"
                | "packages"
                | "changed_since"
                | "baseline"
        )
    });
    map.insert("profile".into(), Value::from("lean"));
    for key in ["hotspots", "file_scores"] {
        if let Some(rows) = map.get_mut(key).and_then(Value::as_array_mut) {
            rows.truncate(10);
        }
    }
    for row in map
        .get_mut("findings")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(fields) = row.as_object_mut() {
            fields.retain(|name, _| !matches!(name.as_str(), "actions" | "category" | "impact"));
        }
    }
}
