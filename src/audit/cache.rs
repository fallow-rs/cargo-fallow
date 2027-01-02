//! Content-addressed cache for the base-commit check of `audit`.
//!
//! Each entry stores the base findings, clone baseline entries, source lines
//! needed for finding pairing, base manifest package names, and base
//! complexity metrics under `<target_dir>/fallow/audit/<key>.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::xxh3_64;

use super::Head;
use crate::baseline;
use crate::diff::git;
use crate::finding::{Call, Category, Finding, Impact, Location, Owner, Severity};
use crate::fsio::{self, Mode};
use crate::report::TOOL_VERSION;
use crate::runner::AnalysisKind;

/// Cache format version. Increment when the cached payload or key inputs change.
pub const AUDIT_CACHE_VERSION: u32 = 2;

/// Maximum number of cached base entries kept per workspace target folder.
pub const MAX_CACHE_ENTRIES: usize = 16;

/// Maximum size of one cache file on disk, in bytes.
pub const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Environment variable that disables cache reads and writes.
const NO_CACHE_ENV: &str = "FALLOW_NO_CACHE";

/// True when the run must bypass the base-commit cache.
pub(super) fn disabled(no_cache_flag: bool) -> bool {
    no_cache_flag
        || std::env::var(NO_CACHE_ENV)
            .is_ok_and(|value| matches!(value.trim(), "1" | "true" | "TRUE"))
}

/// One base-commit complexity finding used to detect cleared complexity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct BaseComplexity {
    /// Workspace-relative file path.
    pub path: String,
    /// Function or method name.
    pub name: String,
    /// One-based line of the function name.
    pub line: u32,
    /// Cognitive complexity in the base commit.
    pub cognitive: u32,
}

/// Everything the head audit needs from the base commit.
#[derive(Debug, Clone)]
pub(super) struct BaseData {
    /// True when the base commit has a root `Cargo.toml`.
    pub has_workspace: bool,
    /// Findings from the base commit, including internal pairing fields.
    pub findings: Vec<Finding>,
    /// Saved baseline entries from the base commit (for clone matching).
    pub baseline_entries: Vec<baseline::Entry>,
    /// Source line text for `(path, line)` pairs referenced by base findings.
    pub finding_lines: BTreeMap<(String, u32), String>,
    /// Package name in each manifest file of the base commit.
    pub manifest_packages: BTreeMap<String, String>,
    /// Complexity findings from the base commit.
    pub complexity: Vec<BaseComplexity>,
}

/// Computes the deterministic 16-hex-character cache key for the base commit.
pub(super) fn cache_key(head: &Head<'_>) -> String {
    let root = head.git_root();
    let base_sha = &head.changed.base;
    let mut payload = Vec::new();
    push_str(&mut payload, TOOL_VERSION);
    payload.extend_from_slice(&AUDIT_CACHE_VERSION.to_le_bytes());
    push_str(&mut payload, base_sha);
    push_str(&mut payload, &root.to_string_lossy());

    let mut analyses: Vec<&str> = head
        .options
        .analyses
        .iter()
        .map(|kind| analysis_tag(*kind))
        .collect();
    analyses.sort_unstable();
    for tag in analyses {
        push_str(&mut payload, tag);
    }

    let mut packages = head.options.packages.clone();
    packages.sort();
    packages.dedup();
    payload.extend_from_slice(&(packages.len() as u64).to_le_bytes());
    for package in &packages {
        push_str(&mut payload, package);
    }

    payload.push(match head.options.production {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    });
    payload.push(u8::from(head.options.no_baseline));

    let base_manifest = git_file(root, base_sha, "Cargo.toml");
    push_bytes(&mut payload, base_manifest.as_deref().unwrap_or(&[]));

    // `cargo_flags` copies the working tree's `Cargo.lock` when the base lacks one.
    let base_lock =
        git_file(root, base_sha, "Cargo.lock").or_else(|| fs::read(root.join("Cargo.lock")).ok());
    push_bytes(&mut payload, base_lock.as_deref().unwrap_or(&[]));

    format!("{:016x}", xxh3_64(&payload))
}

/// The cache folder under Cargo's target directory.
pub fn cache_dir(target_dir: &Path) -> PathBuf {
    target_dir.join("fallow").join("audit")
}

/// Validation state of one hex-named cache file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryValidity {
    /// Entry matches the current cache version, tool version, and key.
    Valid,
    /// Entry is valid JSON from a different cache or tool version.
    Stale,
    /// Entry is unreadable, malformed, mismatched in key, or invalid.
    Corrupt,
}

/// Inspects one regular, non-symlink cache file and classifies it as valid,
/// stale (version mismatch), or corrupt.
pub fn inspect_entry(path: &Path, expected_key: &str) -> EntryValidity {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return EntryValidity::Corrupt;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_CACHE_BYTES {
        return EntryValidity::Corrupt;
    }
    let Ok(text) = fsio::read_bounded(path, MAX_CACHE_BYTES) else {
        return EntryValidity::Corrupt;
    };
    let Ok(entry) = serde_json::from_str::<CachedEntry>(&text) else {
        return EntryValidity::Corrupt;
    };
    if entry.cache_version != AUDIT_CACHE_VERSION || entry.tool_version != TOOL_VERSION {
        return EntryValidity::Stale;
    }
    if entry.key == expected_key && entry.into_base_data().is_some() {
        EntryValidity::Valid
    } else {
        EntryValidity::Corrupt
    }
}

/// Reads a cached base entry if it exists, is valid, and matches `key` and `base_sha`.
pub(super) fn read(target_dir: &Path, key: &str, base_sha: &str) -> Option<BaseData> {
    let dir = cache_dir(target_dir);
    if is_symlink(&dir) {
        return None;
    }
    let path = dir.join(format!("{key}.json"));
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let text = fsio::read_bounded(&path, MAX_CACHE_BYTES).ok()?;
    let entry: CachedEntry = serde_json::from_str(&text).ok()?;
    if entry.cache_version != AUDIT_CACHE_VERSION
        || entry.tool_version != TOOL_VERSION
        || entry.key != key
        || entry.base_sha != base_sha
    {
        return None;
    }
    touch(&path);
    entry.into_base_data()
}

/// Writes `data` atomically to `<target_dir>/fallow/audit/<key>.json` and prunes old entries.
pub(super) fn write(target_dir: &Path, key: &str, base_sha: &str, data: &BaseData) {
    let dir = cache_dir(target_dir);
    if is_symlink(&dir) {
        return;
    }
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        let _ = fsio::write_owned(&gitignore, b"*\n", Mode::Keep);
    }
    let entry = CachedEntry::from_base_data(key, base_sha, data);
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        return;
    };
    let path = dir.join(format!("{key}.json"));
    if fsio::write_owned(&path, &bytes, Mode::Keep).is_ok() {
        prune(&dir, MAX_CACHE_ENTRIES);
    }
}

/// Evicts the oldest cache files when the directory holds more than `max_entries`.
fn prune(dir: &Path, max_entries: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !is_cache_file_name(name) {
                return None;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if files.len() <= max_entries {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path) in files.into_iter().skip(max_entries) {
        let _ = fs::remove_file(path);
    }
}

pub fn is_cache_file_name(name: &str) -> bool {
    name.strip_suffix(".json").is_some_and(|stem| {
        stem.len() == 16
            && stem
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn touch(path: &Path) {
    if let Ok(file) = fs::File::options().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn git_file(root: &Path, commit: &str, path: &str) -> Option<Vec<u8>> {
    let spec = format!("{commit}:{path}");
    git(root, &["show", &spec]).ok()
}

fn push_str(buf: &mut Vec<u8>, value: &str) {
    push_bytes(buf, value.as_bytes());
}

fn push_bytes(buf: &mut Vec<u8>, value: &[u8]) {
    buf.extend_from_slice(&(value.len() as u64).to_le_bytes());
    buf.extend_from_slice(value);
}

const fn analysis_tag(kind: AnalysisKind) -> &'static str {
    match kind {
        AnalysisKind::DeadCode => "dead-code",
        AnalysisKind::Duplication => "duplication",
        AnalysisKind::Health => "health",
        AnalysisKind::Architecture => "architecture",
        AnalysisKind::TestIntegrity => "test-integrity",
    }
}

#[derive(Serialize, Deserialize)]
struct CachedEntry {
    cache_version: u32,
    tool_version: String,
    key: String,
    base_sha: String,
    has_workspace: bool,
    findings: Vec<CachedFinding>,
    baseline_entries: Vec<baseline::Entry>,
    finding_lines: Vec<CachedLine>,
    manifest_packages: BTreeMap<String, String>,
    complexity: Vec<BaseComplexity>,
}

#[derive(Serialize, Deserialize)]
struct CachedLine {
    path: String,
    line: u32,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct CachedFinding {
    id: String,
    check: String,
    rule: String,
    severity: Severity,
    message: String,
    location: Location,
    related_locations: Vec<Location>,
    actions: Vec<fallow_report_protocol::Action>,
    category: Category,
    impact: Impact,
    identity: Vec<String>,
    owner: Option<CachedOwner>,
    copies: Vec<Self>,
    call: Option<CachedCall>,
}

#[derive(Serialize, Deserialize)]
struct CachedOwner {
    package: String,
    module: usize,
    path_in_file: String,
    twin: usize,
}

#[derive(Serialize, Deserialize)]
struct CachedCall {
    receiver: String,
    text: String,
    function: String,
    key: String,
    strings: String,
}

impl CachedEntry {
    fn from_base_data(key: &str, base_sha: &str, data: &BaseData) -> Self {
        Self {
            cache_version: AUDIT_CACHE_VERSION,
            tool_version: TOOL_VERSION.to_owned(),
            key: key.to_owned(),
            base_sha: base_sha.to_owned(),
            has_workspace: data.has_workspace,
            findings: data.findings.iter().map(CachedFinding::from).collect(),
            baseline_entries: data.baseline_entries.clone(),
            finding_lines: data
                .finding_lines
                .iter()
                .map(|((path, line), text)| CachedLine {
                    path: path.clone(),
                    line: *line,
                    text: text.clone(),
                })
                .collect(),
            manifest_packages: data.manifest_packages.clone(),
            complexity: data.complexity.clone(),
        }
    }

    fn into_base_data(self) -> Option<BaseData> {
        let findings = self
            .findings
            .into_iter()
            .map(CachedFinding::into_finding)
            .collect::<Option<Vec<_>>>()?;
        let finding_lines = self
            .finding_lines
            .into_iter()
            .map(|entry| ((entry.path, entry.line), entry.text))
            .collect();
        Some(BaseData {
            has_workspace: self.has_workspace,
            findings,
            baseline_entries: self.baseline_entries,
            finding_lines,
            manifest_packages: self.manifest_packages,
            complexity: self.complexity,
        })
    }
}

impl From<&Finding> for CachedFinding {
    fn from(finding: &Finding) -> Self {
        Self {
            id: finding.id.clone(),
            check: finding.check.to_owned(),
            rule: finding.rule.clone(),
            severity: finding.severity,
            message: finding.message.clone(),
            location: finding.location.clone(),
            related_locations: finding.related_locations.clone(),
            actions: finding.actions.clone(),
            category: finding.category,
            impact: finding.impact,
            identity: finding.identity.clone(),
            owner: finding.owner.as_ref().map(|owner| CachedOwner {
                package: owner.package.clone(),
                module: owner.module,
                path_in_file: owner.path_in_file.clone(),
                twin: owner.twin,
            }),
            copies: finding.copies.iter().map(Self::from).collect(),
            call: finding.call.as_ref().map(|call| CachedCall {
                receiver: call.receiver.clone(),
                text: call.text.clone(),
                function: call.function.clone(),
                key: call.key.clone(),
                strings: call.strings.clone(),
            }),
        }
    }
}

impl CachedFinding {
    fn into_finding(self) -> Option<Finding> {
        let check = static_check_name(&self.check)?;
        let copies = self
            .copies
            .into_iter()
            .map(Self::into_finding)
            .collect::<Option<Vec<_>>>()?;
        Some(Finding {
            id: self.id,
            check,
            rule: self.rule,
            severity: self.severity,
            message: self.message,
            location: self.location,
            related_locations: self.related_locations,
            actions: self.actions,
            category: self.category,
            impact: self.impact,
            identity: self.identity,
            owner: self.owner.map(|owner| Owner {
                package: owner.package,
                module: owner.module,
                path_in_file: owner.path_in_file,
                twin: owner.twin,
            }),
            copies,
            call: self.call.map(|call| Call {
                receiver: call.receiver,
                text: call.text,
                function: call.function,
                key: call.key,
                strings: call.strings,
            }),
        })
    }
}

fn static_check_name(name: &str) -> Option<&'static str> {
    crate::registry::RULES
        .iter()
        .map(|rule| rule.check)
        .find(|check| *check == name)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;

    fn sample_data() -> BaseData {
        BaseData {
            has_workspace: true,
            findings: vec![Finding {
                id: "0123456789abcdef".to_owned(),
                check: "visibility",
                rule: "dead-public".to_owned(),
                severity: Severity::Error,
                message: "dead item".to_owned(),
                location: Location::at("src/lib.rs", 3, 1),
                related_locations: Vec::new(),
                actions: Vec::new(),
                category: Category::Clarity,
                impact: Impact::Major,
                identity: vec!["app".to_owned(), "dead".to_owned(), "fn".to_owned()],
                owner: Some(Owner {
                    package: "app".to_owned(),
                    module: 0,
                    path_in_file: "dead".to_owned(),
                    twin: 0,
                }),
                copies: Vec::new(),
                call: None,
            }],
            baseline_entries: vec![baseline::Entry::new(
                "visibility",
                "dead-public",
                "0123456789abcdef",
            )],
            finding_lines: BTreeMap::from([(
                ("src/lib.rs".to_owned(), 3),
                "pub fn dead() {}".to_owned(),
            )]),
            manifest_packages: BTreeMap::from([("Cargo.toml".to_owned(), "app".to_owned())]),
            complexity: vec![BaseComplexity {
                path: "src/lib.rs".to_owned(),
                name: "big".to_owned(),
                line: 10,
                cognitive: 22,
            }],
        }
    }

    #[test]
    fn round_trip_preserves_internal_fields_and_rejects_mismatched_key_or_corrupt_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key = "0123456789abcdef";
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let data = sample_data();

        write(dir.path(), key, sha, &data);
        let loaded = read(dir.path(), key, sha).expect("cache hit");
        assert_eq!(loaded.findings, data.findings);
        assert_eq!(loaded.baseline_entries, data.baseline_entries);
        assert_eq!(loaded.finding_lines, data.finding_lines);
        assert_eq!(loaded.manifest_packages, data.manifest_packages);
        assert_eq!(loaded.complexity, data.complexity);

        assert!(read(dir.path(), key, "bbbb").is_none());
        assert!(read(dir.path(), "fedcba9876543210", sha).is_none());

        let path = cache_dir(dir.path()).join(format!("{key}.json"));
        fs::write(&path, "{not-valid-json").expect("corrupt cache");
        assert!(read(dir.path(), key, sha).is_none());
    }

    #[test]
    fn prune_keeps_at_most_max_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let data = sample_data();
        for index in 0..20_u64 {
            let key = format!("{index:016x}");
            write(dir.path(), &key, sha, &data);
        }
        let count = fs::read_dir(cache_dir(dir.path()))
            .expect("read cache dir")
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(is_cache_file_name))
            .count();
        assert_eq!(count, MAX_CACHE_ENTRIES);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_entry_is_never_read_and_is_replaced_on_write() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("outside.json");
        fs::write(&target, "keep").expect("seed outside file");
        let cache = cache_dir(dir.path());
        fs::create_dir_all(&cache).expect("create cache dir");
        let key = "0123456789abcdef";
        let link = cache.join(format!("{key}.json"));
        symlink(&target, &link).expect("create symlink");

        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(read(dir.path(), key, sha).is_none());

        write(dir.path(), key, sha, &sample_data());
        assert_eq!(fs::read_to_string(&target).expect("read target"), "keep");
        assert!(
            !fs::symlink_metadata(&link)
                .expect("meta")
                .file_type()
                .is_symlink()
        );
    }
}
