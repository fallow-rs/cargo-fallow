//! Verdict documents (`--verdicts <PATH>`) for dismissing equivalent or ignored
//! mutants.
//!
//! A verdict document is a small JSON file checked into the repository or passed
//! at the command line:
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "verdicts": [
//!     {
//!       "id": "0123456789abcdef",
//!       "verdict": "equivalent",
//!       "reason": "guard only avoids a redundant allocation"
//!     }
//!   ]
//! }
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CliError, ErrorCode};
use crate::fsio;
use crate::mutation::report::MutantRow;
use crate::mutation::status::Status;

/// Current schema version for verdict documents.
pub const VERDICT_SCHEMA_VERSION: u32 = 1;

/// Maximum size of a verdict document (16 MiB).
const MAX_VERDICTS_BYTES: u64 = 16 * 1024 * 1024;

/// Length of a valid mutant identifier in hexadecimal digits.
const ID_LEN: usize = 16;

/// Classification assigned to a mutant by a verdict document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    /// The mutant cannot change observable behavior.
    Equivalent,
    /// The mutant is accepted without a killing test.
    Ignore,
}

impl VerdictKind {
    /// Wire name of the verdict kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Equivalent => "equivalent",
            Self::Ignore => "ignore",
        }
    }
}

/// One entry in a verdict document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MutantVerdict {
    /// Stable 16-hex-digit mutant id.
    pub id: String,
    /// Verdict classification (`equivalent` or `ignore`).
    pub verdict: VerdictKind,
    /// Non-empty explanation for the verdict.
    pub reason: String,
}

/// Validated JSON verdict document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerdictDocument {
    /// Must equal `1`.
    pub schema_version: u32,
    /// List of mutant verdicts.
    pub verdicts: Vec<MutantVerdict>,
}

/// Verdict metadata attached to a mutant row when a verdict dismisses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AppliedVerdict {
    /// Classification from the verdict document.
    pub kind: VerdictKind,
    /// Trimmed reason from the verdict document.
    pub reason: String,
}

/// Lookup table of validated mutant verdicts, keyed by lowercase 16-hex-digit id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerdictMap {
    entries: BTreeMap<String, MutantVerdict>,
}

impl VerdictMap {
    /// Loads and validates a verdict document from `path`.
    ///
    /// Rejects symlinks that escape `workspace_root` (or the current directory
    /// when no workspace root is given), unreadable or non-regular files,
    /// unknown JSON fields, unsupported schema versions, malformed or duplicate
    /// mutant ids, and blank reasons.
    pub fn load(path: &Path, workspace_root: Option<&Path>) -> Result<Self, CliError> {
        let validated = validate_verdict_path(path, workspace_root)?;
        let text = fsio::read_bounded(&validated, MAX_VERDICTS_BYTES).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot read verdict file `{}`: {err}", path.display()),
            )
        })?;
        Self::parse(&text, path)
    }

    /// Parses and validates a verdict document from JSON text.
    pub fn parse(text: &str, path: &Path) -> Result<Self, CliError> {
        let doc: VerdictDocument = serde_json::from_str(text).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("invalid verdict file `{}`: {err}", path.display()),
            )
            .with_help(
                "Use JSON with `schema_version: 1` and `verdicts: [{ id, verdict, reason }]`.",
            )
        })?;
        if doc.schema_version != VERDICT_SCHEMA_VERSION {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "unsupported verdict schema_version {} in `{}` (expected {})",
                    doc.schema_version,
                    path.display(),
                    VERDICT_SCHEMA_VERSION
                ),
            ));
        }
        let mut entries = BTreeMap::new();
        for (index, raw) in doc.verdicts.into_iter().enumerate() {
            let id = normalize_id(&raw.id, path, index)?;
            let reason = raw.reason.trim().to_owned();
            if reason.is_empty() {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!(
                        "verdict for mutant `{id}` in `{}` has a blank reason",
                        path.display()
                    ),
                )
                .with_help(
                    "Provide a non-empty `reason` explaining why the mutant is dismissed.",
                ));
            }
            let normalized = MutantVerdict {
                id: id.clone(),
                verdict: raw.verdict,
                reason,
            };
            if entries.insert(id.clone(), normalized).is_some() {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("duplicate verdict id `{id}` in `{}`", path.display()),
                )
                .with_help("Keep at most one verdict entry for each mutant id."));
            }
        }
        Ok(Self { entries })
    }

    /// Returns the verdict entry for a mutant id, if present.
    pub fn get(&self, id: &str) -> Option<&MutantVerdict> {
        self.entries.get(id)
    }

    /// Applies a matching verdict to one mutant row when its status is
    /// `survived` or `no_coverage`. Returns `true` when the row changed.
    pub fn apply_to_row(&self, row: &mut MutantRow) -> bool {
        if !matches!(row.status, Status::Survived | Status::NoCoverage) {
            return false;
        }
        let Some(entry) = self.entries.get(&row.id) else {
            return false;
        };
        row.status = Status::Excluded;
        row.reason = Some(verdict_reason(entry.verdict, &entry.reason));
        row.verdict = Some(AppliedVerdict {
            kind: entry.verdict,
            reason: entry.reason.clone(),
        });
        row.accepted = false;
        row.actions.clear();
        true
    }

    /// Applies matching verdicts to all rows and returns the count of dismissed
    /// mutants.
    pub fn apply_to_rows(&self, rows: &mut [MutantRow]) -> usize {
        let mut count = 0;
        for row in rows {
            if self.apply_to_row(row) {
                count += 1;
            }
        }
        count
    }
}

/// Formats the human-readable reason stored on a verdict-dismissed mutant.
pub fn verdict_reason(kind: VerdictKind, reason: &str) -> String {
    format!("verdict ({}): {reason}", kind.as_str())
}

fn normalize_id(raw: &str, path: &Path, index: usize) -> Result<String, CliError> {
    if raw.len() == ID_LEN && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(raw.to_ascii_lowercase())
    } else {
        Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "verdicts[{index}].id `{raw}` in `{}` is not a valid mutant id: expected {ID_LEN} hexadecimal digits",
                path.display()
            ),
        ))
    }
}

/// Resolves the anchor directory of an optional `--manifest-path`, handling bare
/// filenames such as `Cargo.toml` whose `.parent()` is empty.
pub fn manifest_anchor(manifest_path: Option<&Path>) -> Option<PathBuf> {
    let parent = manifest_path?.parent()?;
    if parent.as_os_str().is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(parent.to_path_buf())
    }
}

/// Refuses a verdict path that traverses or ends at a symlink pointing outside
/// the workspace root (or current directory when no workspace root is given),
/// and returns the validated canonical path to read from.
fn validate_verdict_path(path: &Path, workspace_root: Option<&Path>) -> Result<PathBuf, CliError> {
    let cwd = std::env::current_dir().map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot resolve current directory: {err}"),
        )
    })?;
    let anchor = workspace_root.map_or_else(|| cwd.clone(), Path::to_path_buf);
    let canonical_anchor = fsio::canonical(&anchor).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "cannot resolve workspace root `{}`: {err}",
                anchor.display()
            ),
        )
    })?;
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    check_components_within(&full, &canonical_anchor, path)?;
    check_symlink_within(&full, &canonical_anchor, path)?;
    fsio::canonical(&full).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read verdict file `{}`: {err}", path.display()),
        )
    })
}

fn check_components_within(
    full: &Path,
    canonical_anchor: &Path,
    display: &Path,
) -> Result<(), CliError> {
    let mut cursor = PathBuf::new();
    let mut inside_anchor = false;
    for component in full.components() {
        match component {
            Component::Prefix(prefix) => cursor.push(prefix.as_os_str()),
            Component::RootDir => cursor.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                cursor.push("..");
                if inside_anchor {
                    check_symlink_within(&cursor, canonical_anchor, display)?;
                }
            }
            Component::Normal(part) => {
                cursor.push(part);
                if inside_anchor {
                    check_symlink_within(&cursor, canonical_anchor, display)?;
                } else if fsio::canonical(&cursor).is_ok_and(|real| real == canonical_anchor) {
                    inside_anchor = true;
                }
            }
        }
    }
    Ok(())
}

fn check_symlink_within(
    candidate: &Path,
    canonical_anchor: &Path,
    display: &Path,
) -> Result<(), CliError> {
    if !fs::symlink_metadata(candidate).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Ok(());
    }
    let stays_inside =
        fsio::canonical(candidate).is_ok_and(|target| target.starts_with(canonical_anchor));
    if stays_inside {
        Ok(())
    } else {
        Err(symlink_escape_error(display))
    }
}

fn symlink_escape_error(path: &Path) -> CliError {
    CliError::new(
        ErrorCode::InvalidArgument,
        format!(
            "verdict file `{}` is a symlink that escapes the workspace root",
            path.display()
        ),
    )
    .with_help("Use a regular file or a symlink whose target stays inside the workspace.")
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::mutation::status::Tier;

    fn sample_row(id: &str, status: Status) -> MutantRow {
        MutantRow {
            id: id.to_owned(),
            tier: Tier::Schema,
            operator: "relational-operator",
            file: "src/lib.rs".to_owned(),
            item: "fn check".to_owned(),
            line: 3,
            column: 5,
            original: "a == 1".to_owned(),
            replacement: "!=".to_owned(),
            status,
            reason: None,
            killed_by: None,
            killers: Vec::new(),
            retried: false,
            removed_from_schema: false,
            under_cfg: false,
            duration_ms: 0,
            tests_run: 1,
            doctests_run: 0,
            no_line_data: false,
            accepted: false,
            covering: None,
            covering_tests: Vec::new(),
            verdict: None,
            actions: Vec::new(),
        }
    }

    #[test]
    fn parses_valid_verdicts_and_dismisses_survived_and_no_coverage() {
        let json = r#"{
            "schema_version": 1,
            "verdicts": [
                {
                    "id": "0123456789ABCDEF",
                    "verdict": "equivalent",
                    "reason": "  fast path produces the same result  "
                },
                {
                    "id": "fedcba9876543210",
                    "verdict": "ignore",
                    "reason": "defensive check for unreachable branch"
                }
            ]
        }"#;
        let map = VerdictMap::parse(json, Path::new("verdicts.json")).expect("valid verdicts");
        let mut rows = vec![
            sample_row("0123456789abcdef", Status::Survived),
            sample_row("fedcba9876543210", Status::NoCoverage),
            sample_row("0123456789abcdef", Status::Killed),
        ];
        let dismissed = map.apply_to_rows(&mut rows);
        assert_eq!(dismissed, 2);
        assert_eq!(rows[0].status, Status::Excluded);
        assert_eq!(
            rows[0].reason.as_deref(),
            Some("verdict (equivalent): fast path produces the same result")
        );
        assert_eq!(
            rows[0].verdict,
            Some(AppliedVerdict {
                kind: VerdictKind::Equivalent,
                reason: "fast path produces the same result".to_owned(),
            })
        );
        assert_eq!(rows[1].status, Status::Excluded);
        assert_eq!(
            rows[1].reason.as_deref(),
            Some("verdict (ignore): defensive check for unreachable branch")
        );
        // Killed mutants stay killed.
        assert_eq!(rows[2].status, Status::Killed);
        assert!(rows[2].verdict.is_none());
    }

    #[test]
    fn rejects_invalid_verdict_documents() {
        let cases = [
            (
                r#"{"schema_version": 2, "verdicts": []}"#,
                "unsupported verdict schema_version",
            ),
            (
                r#"{"schema_version": 1, "verdicts": [], "extra": true}"#,
                "unknown field",
            ),
            (
                r#"{"schema_version": 1, "verdicts": [{"id": "0123456789abcdef", "verdict": "equivalent", "reason": "ok", "extra": 1}]}"#,
                "unknown field",
            ),
            (
                r#"{"schema_version": 1, "verdicts": [{"id": "short", "verdict": "equivalent", "reason": "ok"}]}"#,
                "not a valid mutant id",
            ),
            (
                r#"{"schema_version": 1, "verdicts": [{"id": "0123456789abcdef", "verdict": "equivalent", "reason": "   "}]}"#,
                "blank reason",
            ),
            (
                r#"{"schema_version": 1, "verdicts": [{"id": "0123456789abcdef", "verdict": "equivalent", "reason": "one"}, {"id": "0123456789ABCDEF", "verdict": "ignore", "reason": "two"}]}"#,
                "duplicate verdict id",
            ),
        ];
        for (input, expected) in cases {
            let err =
                VerdictMap::parse(input, Path::new("v.json")).expect_err("must reject invalid");
            assert!(
                err.message.contains(expected),
                "expected `{expected}` in `{}`",
                err.message
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escaping_workspace_root() {
        let outside = tempfile::tempdir().expect("outside tempdir");
        let secret = outside.path().join("verdicts.json");
        fs::write(&secret, r#"{"schema_version": 1, "verdicts": []}"#).expect("write secret");

        let ws = tempfile::tempdir().expect("ws tempdir");
        let link = ws.path().join("verdicts.json");
        std::os::unix::fs::symlink(&secret, &link).expect("create symlink");

        let err = VerdictMap::load(&link, Some(ws.path())).expect_err("must reject escape");
        assert!(err.message.contains("escapes"), "{}", err.message);
    }
}
