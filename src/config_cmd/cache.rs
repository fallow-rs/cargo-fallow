//! `cargo fallow config cache <status | prune | clear>`: inspect and manage
//! the base-commit cache of `audit`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;

use crate::audit::cache::{
    EntryValidity, MAX_CACHE_BYTES, MAX_CACHE_ENTRIES, cache_dir, inspect_entry, is_cache_file_name,
};
use crate::console::{self, Progress, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::report::TOOL_VERSION;
use crate::section::report_text;
use crate::workspace::{self, Workspace};

use super::Options;

/// The cache operation requested under `cargo fallow config cache`.
#[derive(Debug, Clone)]
pub enum CacheAction {
    /// Inspect cache status without modifying files.
    Status,
    /// Remove corrupt, stale, expired, or excess cache entries.
    Prune {
        /// Preview removals without modifying disk.
        dry_run: bool,
        /// Delete selected entries from disk.
        yes: bool,
        /// Maximum valid entries to keep (defaults to `MAX_CACHE_ENTRIES`).
        max_entries: Option<usize>,
        /// Optional age limit in days.
        max_age_days: Option<u64>,
    },
    /// Remove all cache files.
    Clear {
        /// Preview removals without modifying disk.
        dry_run: bool,
        /// Delete all cache files from disk.
        yes: bool,
    },
}

/// Output document for `cargo fallow config cache <status | prune | clear>`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigCacheReport {
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `config-cache`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Subcommand executed: `status`, `prune`, or `clear`.
    pub action: &'static str,
    /// Cache directory path, relative to the workspace root when inside it.
    pub cache_dir: String,
    /// True when the cache directory exists on disk.
    pub exists: bool,
    /// True when no files were modified (`status`, `--dry-run`, or missing `--yes`).
    pub dry_run: bool,
    /// Maximum number of valid entries retained.
    pub max_entries: usize,
    /// Optional age limit in days when `--max-age-days` was passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u64>,
    /// Number of cache entries found before this action.
    pub entry_count: usize,
    /// Total bytes of cache entries found before this action.
    pub total_bytes: u64,
    /// Oldest entry modification time (Unix epoch seconds), if any entries exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_modified_unix_secs: Option<u64>,
    /// Newest entry modification time (Unix epoch seconds), if any entries exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_modified_unix_secs: Option<u64>,
    /// Number of entries kept after this action.
    pub kept: usize,
    /// Number of entries removed (or planned for removal in dry-run).
    pub removed: usize,
    /// Bytes reclaimed (or planned to reclaim in dry-run).
    pub reclaimed_bytes: u64,
    /// Details of each cache entry in deterministic order.
    pub entries: Vec<CacheEntryInfo>,
}

/// Metadata and decision for one file in the audit cache directory.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct CacheEntryInfo {
    /// Cache key (16 lowercase hex characters) or file name for non-hex files.
    pub key: String,
    /// File size in bytes.
    pub bytes: u64,
    /// Last modification time in Unix epoch seconds.
    pub modified_unix_secs: u64,
    /// Entry status: `valid`, `corrupt`, `oversized`, `stale`, or `symlink`.
    pub status: &'static str,
    /// Disposition: `kept`, `removed`, or `would-remove`.
    pub disposition: &'static str,
    /// Reason for removal when `disposition` is `removed` or `would-remove`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

struct ScannedEntry {
    path: PathBuf,
    key: String,
    bytes: u64,
    modified: SystemTime,
    modified_unix_secs: u64,
    status: EntryStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryStatus {
    Valid,
    Corrupt,
    Oversized,
    Stale,
    Symlink,
}

impl EntryStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Corrupt => "corrupt",
            Self::Oversized => "oversized",
            Self::Stale => "stale",
            Self::Symlink => "symlink",
        }
    }
}

/// Runs `cargo fallow config cache`.
pub fn run(options: &Options, action: &CacheAction) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let phase = progress.phase("Loading the workspace");
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    drop(phase);

    let report = execute(&workspace, action, SystemTime::now())?;
    let text = match options.format {
        Format::Json => report_text(&report)?,
        _ => cache_human(&report),
    };
    console::write_report(&text).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn execute(
    workspace: &Workspace,
    action: &CacheAction,
    now: SystemTime,
) -> Result<ConfigCacheReport, CliError> {
    let target_dir = workspace.target_dir.as_std_path();
    let dir = cache_dir(target_dir);
    let display_dir = display_cache_dir(workspace, &dir);
    ensure_cache_dir_safe(target_dir, &dir, &display_dir)?;

    let (action_name, write_changes, max_entries, max_age_days) = match action {
        CacheAction::Status => ("status", false, MAX_CACHE_ENTRIES, None),
        CacheAction::Prune {
            dry_run,
            yes,
            max_entries,
            max_age_days,
        } => (
            "prune",
            *yes && !*dry_run,
            max_entries.unwrap_or(MAX_CACHE_ENTRIES),
            *max_age_days,
        ),
        CacheAction::Clear { dry_run, yes } => {
            ("clear", *yes && !*dry_run, MAX_CACHE_ENTRIES, None)
        }
    };

    let exists = dir.is_dir();
    let scanned = if exists {
        scan_entries(&dir, &display_dir)?
    } else {
        Vec::new()
    };

    if matches!(
        action,
        CacheAction::Prune { .. } | CacheAction::Clear { .. }
    ) && let Some(link) = scanned
        .iter()
        .find(|entry| entry.status == EntryStatus::Symlink)
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "refusing to modify audit cache: `{}` is a symbolic link",
                link.key
            ),
        )
        .with_help("Remove the symbolic link manually before pruning or clearing the cache."));
    }

    let entry_count = scanned.len();
    let total_bytes: u64 = scanned.iter().map(|entry| entry.bytes).sum();
    let oldest_modified_unix_secs = scanned.iter().map(|entry| entry.modified_unix_secs).min();
    let newest_modified_unix_secs = scanned.iter().map(|entry| entry.modified_unix_secs).max();

    let removal_reasons = select_removals(&scanned, action, max_entries, max_age_days, now);

    let mut kept = 0usize;
    let mut removed = 0usize;
    let mut reclaimed_bytes = 0u64;
    let mut entries = Vec::with_capacity(scanned.len());

    for (entry, reason) in scanned.into_iter().zip(removal_reasons) {
        let (disposition, reason) = if let Some(why) = reason {
            removed += 1;
            reclaimed_bytes = reclaimed_bytes.saturating_add(entry.bytes);
            if write_changes {
                remove_cache_file(&entry.path, &display_dir)?;
                ("removed", Some(why))
            } else {
                ("would-remove", Some(why))
            }
        } else {
            kept += 1;
            ("kept", None)
        };
        entries.push(CacheEntryInfo {
            key: entry.key,
            bytes: entry.bytes,
            modified_unix_secs: entry.modified_unix_secs,
            status: entry.status.as_str(),
            disposition,
            reason,
        });
    }

    entries.sort_by(|a, b| a.key.cmp(&b.key));

    Ok(ConfigCacheReport {
        schema_version: 1,
        version: TOOL_VERSION,
        kind: "config-cache",
        language: "rust",
        action: action_name,
        cache_dir: display_dir,
        exists,
        dry_run: !write_changes,
        max_entries,
        max_age_days,
        entry_count,
        total_bytes,
        oldest_modified_unix_secs,
        newest_modified_unix_secs,
        kept,
        removed,
        reclaimed_bytes,
        entries,
    })
}

fn display_cache_dir(workspace: &Workspace, dir: &Path) -> String {
    let root = workspace.root.as_std_path();
    if let Ok(rel) = dir.strip_prefix(root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    "<target_dir>/fallow/audit".to_owned()
}

fn ensure_cache_dir_safe(target_dir: &Path, dir: &Path, display_dir: &str) -> Result<(), CliError> {
    let fallow_parent = target_dir.join("fallow");
    for candidate in [&fallow_parent, dir] {
        if let Ok(meta) = fs::symlink_metadata(candidate) {
            if meta.file_type().is_symlink() {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("refusing to access audit cache through symbolic link `{display_dir}`"),
                )
                .with_help("Replace the symbolic link with a regular cache directory."));
            }
            if !meta.is_dir() {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("audit cache path `{display_dir}` is not a directory"),
                )
                .with_help("Remove the conflicting file at the cache path."));
            }
        }
    }
    Ok(())
}

fn scan_entries(dir: &Path, display_dir: &str) -> Result<Vec<ScannedEntry>, CliError> {
    let read_dir = fs::read_dir(dir).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read audit cache `{display_dir}`: {err}"),
        )
    })?;
    let mut entries = Vec::new();
    for item in read_dir {
        let entry = item.map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot read audit cache entry in `{display_dir}`: {err}"),
            )
        })?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".gitignore" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot inspect audit cache entry `{name_str}`: {err}"),
            )
        })?;
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let modified_unix_secs = modified
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());

        if meta.file_type().is_symlink() {
            entries.push(ScannedEntry {
                path,
                key: name_str.into_owned(),
                bytes: 0,
                modified,
                modified_unix_secs,
                status: EntryStatus::Symlink,
            });
            continue;
        }
        if !meta.is_file() {
            continue;
        }

        let bytes = meta.len();
        let (key, status) = classify_file_entry(&path, &name_str, bytes);

        entries.push(ScannedEntry {
            path,
            key,
            bytes,
            modified,
            modified_unix_secs,
            status,
        });
    }
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(entries)
}

fn classify_file_entry(path: &Path, name_str: &str, bytes: u64) -> (String, EntryStatus) {
    if !is_cache_file_name(name_str) {
        return (name_str.to_owned(), EntryStatus::Stale);
    }
    let stem = name_str.strip_suffix(".json").unwrap_or(name_str);
    let status = if bytes > MAX_CACHE_BYTES {
        EntryStatus::Oversized
    } else {
        match inspect_entry(path, stem) {
            EntryValidity::Valid => EntryStatus::Valid,
            EntryValidity::Stale => EntryStatus::Stale,
            EntryValidity::Corrupt => EntryStatus::Corrupt,
        }
    };
    (stem.to_owned(), status)
}

fn select_removals(
    entries: &[ScannedEntry],
    action: &CacheAction,
    max_entries: usize,
    max_age_days: Option<u64>,
    now: SystemTime,
) -> Vec<Option<&'static str>> {
    match action {
        CacheAction::Status => vec![None; entries.len()],
        CacheAction::Clear { .. } => vec![Some("clear"); entries.len()],
        CacheAction::Prune { .. } => select_prune_removals(entries, max_entries, max_age_days, now),
    }
}

fn select_prune_removals(
    entries: &[ScannedEntry],
    max_entries: usize,
    max_age_days: Option<u64>,
    now: SystemTime,
) -> Vec<Option<&'static str>> {
    let cutoff = max_age_days
        .and_then(|days| now.checked_sub(Duration::from_secs(days.saturating_mul(86_400))));
    let mut reasons = vec![None; entries.len()];
    let mut surviving_valid = Vec::new();

    for (index, entry) in entries.iter().enumerate() {
        if let Some(reason) = immediate_prune_reason(entry, cutoff) {
            reasons[index] = Some(reason);
        } else if entry.status == EntryStatus::Valid {
            surviving_valid.push((index, entry.modified, entry.key.as_str()));
        }
    }

    if surviving_valid.len() > max_entries {
        surviving_valid.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(b.2)));
        for (index, _, _) in surviving_valid.into_iter().skip(max_entries) {
            reasons[index] = Some("over-limit");
        }
    }
    reasons
}

fn immediate_prune_reason(
    entry: &ScannedEntry,
    cutoff: Option<SystemTime>,
) -> Option<&'static str> {
    match entry.status {
        EntryStatus::Corrupt => Some("corrupt"),
        EntryStatus::Oversized => Some("oversized"),
        EntryStatus::Stale => Some("stale-file"),
        EntryStatus::Valid if cutoff.is_some_and(|limit| entry.modified < limit) => Some("expired"),
        EntryStatus::Valid | EntryStatus::Symlink => None,
    }
}

fn remove_cache_file(path: &Path, display_dir: &str) -> Result<(), CliError> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        CliError::new(
            ErrorCode::OutputFailed,
            format!("cannot inspect cache file in `{display_dir}`: {err}"),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("refusing to remove non-regular file in `{display_dir}`"),
        ));
    }
    fs::remove_file(path).map_err(|err| {
        CliError::new(
            ErrorCode::OutputFailed,
            format!("cannot remove cache file in `{display_dir}`: {err}"),
        )
    })
}

fn cache_human(report: &ConfigCacheReport) -> String {
    let mode = match report.action {
        "status" => "status",
        _ if report.dry_run => "dry-run",
        _ => "applied",
    };
    let entry_noun = if report.entry_count == 1 {
        "entry"
    } else {
        "entries"
    };
    let mut text = format!(
        "cargo fallow config cache {} ({}, {mode}): {} {entry_noun}, {} bytes (max {})\n",
        report.action,
        printable(&report.cache_dir),
        report.entry_count,
        report.total_bytes,
        report.max_entries,
    );
    if report.action != "status" {
        let _ = writeln!(
            text,
            "Kept: {}, removed: {}, reclaimed: {} bytes",
            report.kept, report.removed, report.reclaimed_bytes
        );
    }
    for entry in &report.entries {
        if let Some(reason) = entry.reason {
            let _ = writeln!(
                text,
                "  - {} ({}, {} bytes, {}): {}",
                printable(&entry.key),
                entry.status,
                entry.bytes,
                entry.disposition,
                reason
            );
        } else {
            let _ = writeln!(
                text,
                "  - {} ({}, {} bytes, {})",
                printable(&entry.key),
                entry.status,
                entry.bytes,
                entry.disposition
            );
        }
    }
    if report.action != "status" && report.dry_run && report.removed > 0 {
        let _ = writeln!(
            text,
            "\nRun again with `--yes` to delete the selected cache entries."
        );
    }
    text
}
