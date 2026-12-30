//! The `unused-feature` rule: a Cargo feature that turns on nothing and that
//! nothing names.
//!
//! The rule judges only the features that no user outside the workspace can
//! turn on: the features of a package that a registry cannot publish
//! (`publish = false`), and that `exclude-crates` of
//! `[workspace.metadata.fallow.visibility]` does not name. A feature with a
//! value, for example `["dep:serde"]` or `["log/std"]`, has an effect, so it
//! is not a finding. A feature gets credit when one of these names it:
//!
//! - `default`, or another feature of the package,
//! - a dependency entry of a member, in `features = [..]`, or a feature of a
//!   member as `key/feature` or `key?/feature`,
//! - `required-features` of a target,
//! - the name as a whole word in any file under the repository root, also in
//!   a comment or a string: `cfg`, a build script, a CI workflow, a script, a
//!   manifest outside the workspace. The `[features]` tables of the members
//!   and the ignore lists of the manifests do not count,
//! - `CARGO_FEATURE_<NAME>` in a file. When a file reads `CARGO_FEATURE` with
//!   no name, no package with a build script gets a finding.
//!
//! The scan is lexical, so an extra word only gives more credit. When the scan
//! cannot read a file or a folder, the rule reports nothing. The scan runs
//! only when a candidate exists.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use cargo_metadata::{Metadata, Package, TargetKind};
use rustc_hash::{FxHashMap, FxHashSet};

/// The start of the variable that Cargo sets for each feature in the
/// environment of a build script.
const FEATURE_VARIABLE: &str = "CARGO_FEATURE";
/// The folder names that hold no source of the repository. Cargo target
/// folders are found by their `CACHEDIR.TAG` file, not by their name.
const SKIPPED_FOLDERS: [&str; 2] = [".git", "node_modules"];
/// The file that Cargo writes in each target folder.
const CACHE_TAG: &str = "CACHEDIR.TAG";
/// The size of one read of a file, in bytes.
const CHUNK_BYTES: usize = 64 * 1024;
/// The most worker threads that scan files in parallel.
const MAX_WORKERS: usize = 8;
/// Above this number of open candidates, scan words in one pass instead of
/// running one substring search per candidate.
const WORD_SCAN_THRESHOLD: usize = 16;
/// The minimum consecutive UTF-16 ASCII code units needed to classify a chunk
/// as UTF-16 text without a BOM.
const UTF16_RUN_MIN: usize = 3;
/// Trailing bytes kept from the prior chunk when it contains NUL bytes, so a
/// UTF-16 word that starts at the end of a non-ASCII chunk is not lost.
const UTF16_TAIL_BYTES: usize = 128;
/// The tables of a manifest whose words give no credit: the ignore lists,
/// which a finding names.
const SKIPPED_TABLES: [&str; 6] = [
    "package.metadata.fallow.deps",
    "workspace.metadata.fallow.deps",
    "package.metadata.cargo-shear",
    "workspace.metadata.cargo-shear",
    "package.metadata.cargo-machete",
    "workspace.metadata.cargo-machete",
];
/// The table that defines the features. In a member manifest, its words give
/// no credit.
const FEATURES_TABLE: &str = "features";

/// The facts of the workspace that the rule reads once.
#[derive(Debug, Default)]
pub struct FeatureRule {
    /// The candidate features of each package, keyed by package id.
    candidates: BTreeMap<String, Vec<String>>,
    /// The candidate names that a file names.
    credited: BTreeSet<String>,
    /// True when a file reads `CARGO_FEATURE` with no name.
    generic_read: bool,
    /// True when the scan could not read a file or a folder.
    incomplete: bool,
}

impl FeatureRule {
    /// Finds the candidates and scans the repository for their names. An
    /// invalid visibility table gives no candidate.
    pub fn new(workspace: &crate::workspace::Workspace, metadata: &Metadata) -> Self {
        let Some((exclude, public)) = crate::visibility::config::api_crates(workspace) else {
            return Self::default();
        };
        let excluded = Excluded { exclude, public };
        let packages = metadata.workspace_packages();
        let has_eligible = packages.iter().any(|package| {
            is_eligible(package, &excluded)
                && package
                    .features
                    .iter()
                    .any(|(name, values)| values.is_empty() && name.as_str() != "default")
        });
        if !has_eligible {
            return Self::default();
        }
        let enabled = EnabledFeatures::from_metadata(workspace, &packages);
        let candidates: BTreeMap<String, Vec<String>> = packages
            .iter()
            .map(|package| {
                (
                    package.id.repr.clone(),
                    candidates_of(package, &excluded, &enabled),
                )
            })
            .filter(|(_, names)| !names.is_empty())
            .collect();
        if candidates.is_empty() {
            return Self::default();
        }
        let names: BTreeSet<&str> = candidates.values().flatten().map(String::as_str).collect();
        let members: FxHashSet<PathBuf> = packages
            .iter()
            .map(|package| real_path(package.manifest_path.as_std_path()))
            .collect();
        let root = repository_root(metadata.workspace_root.as_std_path());
        let mut roots = vec![real_path(&root)];
        roots.extend(
            packages
                .iter()
                .filter_map(|package| package.manifest_path.parent())
                .map(|folder| real_path(folder.as_std_path())),
        );
        let outcome = scan_roots(&names, &members, &roots);
        Self {
            credited: outcome.credited,
            generic_read: outcome.generic_read,
            incomplete: outcome.incomplete,
            candidates,
        }
    }

    /// The features of `package` that the rule reports, with the line of each
    /// key in `[features]`.
    pub fn unused(&self, package: &Package, manifest: &str) -> Vec<(String, Option<u32>)> {
        if self.incomplete || (self.generic_read && has_build_script(package)) {
            return Vec::new();
        }
        self.candidates
            .get(&package.id.repr)
            .into_iter()
            .flatten()
            .filter(|name| !self.credited.contains(*name))
            .map(|name| (name.clone(), feature_line(manifest, name)))
            .collect()
    }
}

/// True when `package` can produce `unused-feature` findings.
fn is_eligible(package: &Package, excluded: &Excluded) -> bool {
    // Users outside the workspace can turn on the features of a published
    // package, with a dependency entry or with `cargo install --features`.
    !crate::workspace::is_published(package) && !is_excluded(package, excluded)
}

/// The features of `package` that only the scan can still credit: an empty
/// list, not `default`, and no feature, member or target names it.
fn candidates_of(
    package: &Package,
    excluded: &Excluded,
    enabled: &EnabledFeatures<'_>,
) -> Vec<String> {
    if !is_eligible(package, excluded) {
        return Vec::new();
    }
    let required: FxHashSet<&str> = package
        .targets
        .iter()
        .flat_map(|target| target.required_features.iter().map(String::as_str))
        .collect();
    package
        .features
        .iter()
        .filter(|(name, values)| {
            values.is_empty()
                && name.as_str() != "default"
                && !enabled.contains(package, name.as_str())
                && !required.contains(name.as_str())
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// The root of the git work tree that holds the workspace, or the workspace
/// root when there is none.
fn repository_root(workspace_root: &Path) -> PathBuf {
    workspace_root
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .unwrap_or(workspace_root)
        .to_path_buf()
}

/// The path with each symlink resolved, or the path itself.
fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// One file queued for scanning, with its canonical path.
struct ScanFile {
    path: PathBuf,
    is_manifest: bool,
}

/// The result of scanning all files under the roots.
struct ScanOutcome {
    credited: BTreeSet<String>,
    generic_read: bool,
    incomplete: bool,
}

/// Reusable per-worker byte buffers for chunked file reads.
struct WorkerBuf {
    chunk: Vec<u8>,
    buffer: Vec<u8>,
    nul_stripped: Vec<u8>,
    tail: Vec<u8>,
}

impl WorkerBuf {
    fn new() -> Self {
        Self {
            chunk: vec![0_u8; CHUNK_BYTES],
            buffer: Vec::with_capacity(CHUNK_BYTES),
            nul_stripped: Vec::new(),
            tail: Vec::new(),
        }
    }
}

/// Collects every readable file under `roots` and scans them in parallel.
fn scan_roots(
    names: &BTreeSet<&str>,
    members: &FxHashSet<PathBuf>,
    roots: &[PathBuf],
) -> ScanOutcome {
    let mut files = Vec::new();
    let mut walk_incomplete = false;
    collect_files(roots, &mut files, &mut walk_incomplete);

    let scan = Scan::new(names, members, walk_incomplete);
    if !files.is_empty() && !scan.done() {
        let workers = thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, MAX_WORKERS)
            .min(files.len());
        let next = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut buf = WorkerBuf::new();
                    while !scan.done() {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(file) = files.get(index) else {
                            break;
                        };
                        scan.file(file, &mut buf);
                    }
                });
            }
        });
    }
    scan.into_outcome()
}

/// Walks each folder under `roots` once and appends its regular files.
/// Symlinks are resolved and skipped when their target lies outside `roots`.
fn collect_files(roots: &[PathBuf], files: &mut Vec<ScanFile>, incomplete: &mut bool) {
    let mut seen: FxHashSet<PathBuf> = FxHashSet::default();
    let mut queue: Vec<PathBuf> = roots.to_vec();
    while let Some(folder) = queue.pop() {
        if !seen.insert(folder.clone()) {
            continue;
        }
        if folder.join(CACHE_TAG).is_file() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            *incomplete = true;
            continue;
        };
        for entry in entries {
            match entry {
                Ok(entry) => collect_entry(&entry, &folder, roots, &mut queue, files, incomplete),
                Err(_) => *incomplete = true,
            }
        }
    }
}

/// Classifies one directory entry using `DirEntry::file_type` and only calls
/// `fs::canonicalize` when the entry is a symlink.
fn collect_entry(
    entry: &fs::DirEntry,
    parent: &Path,
    roots: &[PathBuf],
    queue: &mut Vec<PathBuf>,
    files: &mut Vec<ScanFile>,
    incomplete: &mut bool,
) {
    let Ok(file_type) = entry.file_type() else {
        *incomplete = true;
        return;
    };
    let name = entry.file_name();
    if file_type.is_symlink() {
        collect_symlink(&parent.join(&name), roots, queue, files);
        return;
    }
    if file_type.is_dir() {
        let skipped = name
            .to_str()
            .is_some_and(|text| SKIPPED_FOLDERS.contains(&text));
        if !skipped {
            queue.push(parent.join(name));
        }
        return;
    }
    #[expect(
        clippy::filetype_is_file,
        reason = "symlinks are handled in the branch above before checking regular files"
    )]
    if file_type.is_file() && name != "Cargo.lock" {
        files.push(ScanFile {
            is_manifest: name == "Cargo.toml",
            path: parent.join(name),
        });
    }
}

/// Follows a symlink only when its real target lies inside `roots`.
fn collect_symlink(
    path: &Path,
    roots: &[PathBuf],
    queue: &mut Vec<PathBuf>,
    files: &mut Vec<ScanFile>,
) {
    // A broken symlink holds no text, and `file_type` already proved the link exists.
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.is_dir() {
        let skipped = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| SKIPPED_FOLDERS.contains(&name));
        if !skipped {
            let real = real_path(path);
            if inside_roots(roots, &real) {
                queue.push(real);
            }
        }
    } else if meta.is_file() && path.file_name().is_some_and(|name| name != "Cargo.lock") {
        let real = real_path(path);
        if inside_roots(roots, &real) {
            files.push(ScanFile {
                is_manifest: path.file_name().is_some_and(|name| name == "Cargo.toml"),
                path: real,
            });
        }
    }
}

/// True when the canonical path `real` is under one of the roots.
fn inside_roots(roots: &[PathBuf], real: &Path) -> bool {
    roots.iter().any(|root| real.starts_with(root))
}

/// Shared scan state for parallel workers.
struct Scan<'a> {
    names: Vec<&'a str>,
    name_index: FxHashMap<&'a str, usize>,
    /// The real paths of the member manifests.
    members: &'a FxHashSet<PathBuf>,
    /// The variable name of each candidate, mapped to its index in `names`.
    variables: FxHashMap<String, usize>,
    credited: Vec<AtomicBool>,
    remaining: AtomicUsize,
    generic_read: AtomicBool,
    incomplete: AtomicBool,
}

impl<'a> Scan<'a> {
    fn new(names: &BTreeSet<&'a str>, members: &'a FxHashSet<PathBuf>, incomplete: bool) -> Self {
        let names: Vec<&'a str> = names.iter().copied().collect();
        let name_index: FxHashMap<&'a str, usize> = names
            .iter()
            .enumerate()
            .map(|(index, &name)| (name, index))
            .collect();
        let variables: FxHashMap<String, usize> = names
            .iter()
            .enumerate()
            .map(|(index, &name)| (variable_of(name), index))
            .collect();
        let credited = std::iter::repeat_with(|| AtomicBool::new(false))
            .take(names.len())
            .collect();
        let remaining = AtomicUsize::new(names.len());
        Self {
            names,
            name_index,
            members,
            variables,
            credited,
            remaining,
            generic_read: AtomicBool::new(false),
            incomplete: AtomicBool::new(incomplete),
        }
    }

    fn into_outcome(self) -> ScanOutcome {
        let credited = self
            .names
            .into_iter()
            .zip(self.credited)
            .filter_map(|(name, flag)| flag.into_inner().then(|| name.to_owned()))
            .collect();
        ScanOutcome {
            credited,
            generic_read: self.generic_read.into_inner(),
            incomplete: self.incomplete.into_inner(),
        }
    }

    /// True when each candidate has credit, so that no file can change the
    /// result.
    fn done(&self) -> bool {
        self.remaining.load(Ordering::Relaxed) == 0
    }

    fn is_credited(&self, index: usize) -> bool {
        self.credited
            .get(index)
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    fn credit(&self, index: usize) {
        if let Some(flag) = self.credited.get(index)
            && !flag.swap(true, Ordering::Relaxed)
        {
            self.remaining.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Scans one file. A manifest is read whole, so that its tables can be
    /// left out. Any other file is read in chunks using `buf`.
    fn file(&self, file: &ScanFile, buf: &mut WorkerBuf) {
        if file.is_manifest {
            self.manifest(&file.path);
        } else {
            self.stream(&file.path, buf);
        }
    }

    /// Scans one `Cargo.toml` file after stripping its skipped tables.
    fn manifest(&self, path: &Path) {
        let Ok(bytes) = fs::read(path) else {
            self.incomplete.store(true, Ordering::Relaxed);
            return;
        };
        let member = self.members.contains(path);
        self.text(&without_skipped_tables(
            &String::from_utf8_lossy(&bytes),
            member,
        ));
    }

    /// Scans a non-manifest file in 64 KiB chunks, reusing `buf`.
    fn stream(&self, path: &Path, buf: &mut WorkerBuf) {
        let Ok(mut handle) = fs::File::open(path) else {
            self.incomplete.store(true, Ordering::Relaxed);
            return;
        };
        buf.buffer.clear();
        buf.nul_stripped.clear();
        buf.tail.clear();
        let mut is_utf16 = false;
        let mut first_chunk = true;
        while !self.done() {
            let Ok(read) = handle.read(&mut buf.chunk) else {
                self.incomplete.store(true, Ordering::Relaxed);
                return;
            };
            if read == 0 {
                break;
            }
            if first_chunk {
                is_utf16 = has_utf16_bom(&buf.chunk[..read]);
                first_chunk = false;
            }
            self.feed_chunk(read, &mut is_utf16, buf);
        }
        if !self.done() {
            self.flush_buffers(buf);
        }
    }

    /// Appends `buf.chunk[..read]` into the UTF-8 and optional UTF-16 streaming
    /// buffers, scanning complete word-aligned prefixes.
    fn feed_chunk(&self, read: usize, is_utf16: &mut bool, buf: &mut WorkerBuf) {
        let raw = &buf.chunk[..read];
        buf.buffer.extend_from_slice(raw);
        self.scan_ready_prefix(&mut buf.buffer);
        if self.done() {
            return;
        }
        let has_nul = raw.contains(&0);
        if !*is_utf16 && has_nul && looks_like_utf16(raw) {
            *is_utf16 = true;
            buf.nul_stripped
                .extend(buf.tail.iter().copied().filter(|&byte| byte != 0));
        }
        if *is_utf16 {
            buf.nul_stripped
                .extend(raw.iter().copied().filter(|&byte| byte != 0));
            self.scan_ready_prefix(&mut buf.nul_stripped);
        } else {
            save_tail(&mut buf.tail, raw, has_nul);
        }
    }

    /// Scans the complete word-aligned prefix of `buffer` and retains the rest.
    fn scan_ready_prefix(&self, buffer: &mut Vec<u8>) {
        let cut = chunk_cut(buffer);
        if cut > 0 {
            self.utf8_chunks(&buffer[..cut]);
            buffer.copy_within(cut.., 0);
            buffer.truncate(buffer.len() - cut);
        }
    }

    /// Scans any trailing partial buffers at end of file.
    fn flush_buffers(&self, buf: &WorkerBuf) {
        if !buf.buffer.is_empty() {
            self.utf8_chunks(&buf.buffer);
        }
        if !self.done() && !buf.nul_stripped.is_empty() {
            self.utf8_chunks(&buf.nul_stripped);
        }
    }

    /// Scans each valid UTF-8 segment of `bytes`. Invalid UTF-8 sequences act
    /// as word separators, matching lossy UTF-8 decoding with no allocation.
    fn utf8_chunks(&self, bytes: &[u8]) {
        for chunk in bytes.utf8_chunks() {
            let valid = chunk.valid();
            if !valid.is_empty() {
                self.text(valid);
                if self.done() {
                    break;
                }
            }
        }
    }

    /// Credits each candidate that the text names as a word or as a variable.
    fn text(&self, text: &str) {
        let open_count = self.remaining.load(Ordering::Relaxed);
        if open_count == 0 {
            return;
        }
        let scan_words = if open_count <= WORD_SCAN_THRESHOLD {
            // A whole-word match needs a substring match, which is much faster.
            self.names
                .iter()
                .enumerate()
                .any(|(index, name)| !self.is_credited(index) && text.contains(name))
        } else {
            true
        };
        if scan_words {
            for word in words(text) {
                if let Some(&index) = self.name_index.get(word) {
                    self.credit(index);
                }
            }
        }
        if !self.done() {
            for (at, _) in text.match_indices(FEATURE_VARIABLE) {
                self.variable(&text[at + FEATURE_VARIABLE.len()..]);
            }
        }
    }

    /// Credits the feature of one `CARGO_FEATURE_` variable. The text starts
    /// after the prefix. A read without a name is a generic read.
    fn variable(&self, rest: &str) {
        let Some(rest) = rest.strip_prefix('_') else {
            self.generic_read.store(true, Ordering::Relaxed);
            return;
        };
        let name: String = rest
            .chars()
            .take_while(|ch| {
                !ch.is_lowercase() && (ch.is_alphanumeric() || matches!(ch, '_' | '.' | '+'))
            })
            .collect();
        if name.is_empty() {
            self.generic_read.store(true, Ordering::Relaxed);
            return;
        }
        // A `.` or `+` at the end can end a sentence, not the name.
        let mut name = name.as_str();
        loop {
            if let Some(&index) = self.variables.get(name) {
                self.credit(index);
                break;
            }
            match name.strip_suffix(['.', '+']) {
                Some(shorter) if !shorter.is_empty() => name = shorter,
                _ => break,
            }
        }
    }
}

/// Keeps the trailing bytes of `raw` when it contains NUL bytes, so a UTF-16
/// word that starts at the end of a non-ASCII chunk stays intact.
fn save_tail(tail: &mut Vec<u8>, raw: &[u8], has_nul: bool) {
    tail.clear();
    if has_nul {
        let start = raw.len().saturating_sub(UTF16_TAIL_BYTES);
        tail.extend_from_slice(&raw[start..]);
    }
}

/// Cuts `buffer` after the last separator so no word spans two parts.
/// A large buffer without any separator is scanned whole.
fn chunk_cut(buffer: &[u8]) -> usize {
    if let Some(at) = buffer.iter().rposition(|byte| !is_word_byte(*byte)) {
        return at + 1;
    }
    if buffer.len() > 2 * CHUNK_BYTES {
        buffer.len()
    } else {
        0
    }
}

/// True when `bytes` starts with a UTF-16LE or UTF-16BE byte order mark.
fn has_utf16_bom(bytes: &[u8]) -> bool {
    matches!(bytes, [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..])
}

/// True when a byte is printable ASCII or common whitespace in UTF-16 text.
const fn is_utf16_ascii(byte: u8) -> bool {
    byte.is_ascii_graphic() || matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// True when `bytes` contains a run of UTF-16LE or UTF-16BE ASCII code units.
fn looks_like_utf16(bytes: &[u8]) -> bool {
    let min_run = if bytes.len() <= 16 { 1 } else { UTF16_RUN_MIN };
    has_utf16_run(bytes, min_run) || (bytes.len() > 1 && has_utf16_run(&bytes[1..], min_run))
}

/// True when `bytes` has at least `min_run` consecutive `[ascii, 0]` or
/// `[0, ascii]` code units at two-byte boundaries.
fn has_utf16_run(bytes: &[u8], min_run: usize) -> bool {
    let mut le_run = 0_usize;
    let mut be_run = 0_usize;
    for &pair in bytes.as_chunks::<2>().0 {
        match pair {
            [a, 0] if is_utf16_ascii(a) => {
                le_run += 1;
                be_run = 0;
                if le_run >= min_run {
                    return true;
                }
            }
            [0, b] if is_utf16_ascii(b) => {
                be_run += 1;
                le_run = 0;
                if be_run >= min_run {
                    return true;
                }
            }
            _ => {
                le_run = 0;
                be_run = 0;
            }
        }
    }
    false
}

/// True for a byte that can be part of a word of [`words`]. A byte of a
/// multi-byte character counts as a word byte.
fn is_word_byte(byte: u8) -> bool {
    !byte.is_ascii() || byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'+')
}

/// Each word of a text, and the parts of a word with `.` or `+`. A word is a
/// run of letters, digits, `_`, `-`, `.` and `+`, as in a feature name. A
/// `-F` before a word, as in `-Ffast`, does not count.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+')))
        .filter(|word| !word.is_empty())
        .flat_map(|word| {
            let short = word.strip_prefix("-F").filter(|rest| !rest.is_empty());
            std::iter::once(word)
                .chain(short)
                .chain(word.split(['.', '+']).filter(|part| !part.is_empty()))
                .chain(word.split('.').map(|part| part.trim_matches('-')))
        })
}

/// The text of a manifest without the bodies of [`SKIPPED_TABLES`], and of a
/// member manifest also without the body of `[features]`.
fn without_skipped_tables(manifest: &str, member: bool) -> String {
    let mut kept = String::new();
    let mut skipping = false;
    for line in manifest.lines() {
        if let Some(table) = header_name(line) {
            skipping = SKIPPED_TABLES.contains(&table) || (member && table == FEATURES_TABLE);
        }
        if !skipping {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// The name of the table of a header line, for example `features` for
/// `[features] # note`.
fn header_name(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('[')?;
    let rest = rest.strip_prefix('[').unwrap_or(rest);
    rest.find(']').map(|end| rest[..end].trim())
}

/// The name of the variable of a feature: upper case, with `_` for `-`.
fn variable_of(feature: &str) -> String {
    feature.to_ascii_uppercase().replace('-', "_")
}

/// True when `exclude-crates` names the library of the package.
/// The libraries that the visibility table makes an external API.
struct Excluded {
    /// The `exclude-crates` crate names.
    exclude: Vec<String>,
    /// The `public-crates` patterns.
    public: Vec<String>,
}

/// True when the visibility table makes a library of the package an external
/// API: `exclude-crates` or `public-crates` names it.
fn is_excluded(package: &Package, excluded: &Excluded) -> bool {
    package.targets.iter().any(|target| {
        let name = crate::graph::crate_name(&target.name);
        crate::workspace::is_library(target)
            && (excluded.exclude.contains(&name)
                || excluded.public.iter().any(|pattern| {
                    crate::visibility::name_matches(pattern, &name)
                        || crate::visibility::name_matches(pattern, &package.name)
                }))
    })
}

fn has_build_script(package: &Package) -> bool {
    package
        .targets
        .iter()
        .any(|target| target.kind.contains(&TargetKind::CustomBuild))
}

/// Inverted index of features enabled by any workspace member.
struct EnabledFeatures<'a> {
    /// Features enabled by another feature of the same package, keyed by package id.
    own: FxHashMap<&'a str, FxHashSet<&'a str>>,
    /// Features enabled on a package name by dependency entries or `dep/feat` values.
    by_name: FxHashMap<&'a str, FxHashSet<&'a str>>,
}

impl<'a> EnabledFeatures<'a> {
    /// Builds the index in one pass over workspace members and their dependencies.
    fn from_metadata(workspace: &crate::workspace::Workspace, packages: &[&'a Package]) -> Self {
        let mut index = Self {
            own: FxHashMap::default(),
            by_name: FxHashMap::default(),
        };
        for package in packages {
            if let Some(member) = workspace
                .members
                .iter()
                .find(|member| member.name == package.name.as_str())
            {
                index.add_member(package, &member.links);
            }
        }
        index
    }

    /// Indexes features enabled by `member` through dependency entries and feature values.
    fn add_member(&mut self, member: &'a Package, links: &[crate::workspace::Link]) {
        let mut key_to_names: FxHashMap<&'a str, Vec<&'a str>> = FxHashMap::default();
        for (dependency, link) in member.dependencies.iter().zip(links) {
            if !link.workspace {
                continue;
            }
            if !dependency.features.is_empty() {
                self.by_name
                    .entry(dependency.name.as_str())
                    .or_default()
                    .extend(dependency.features.iter().map(String::as_str));
            }
            let key = dependency.rename.as_deref().unwrap_or(&dependency.name);
            key_to_names
                .entry(key)
                .or_default()
                .push(dependency.name.as_str());
        }
        let own_set = self.own.entry(member.id.repr.as_str()).or_default();
        for value in member.features.values().flatten() {
            if !value.contains(['/', ':']) {
                own_set.insert(value.as_str());
            } else if let Some((key, feature)) = value.split_once('/')
                && let Some(dep_names) = key_to_names.get(key.trim_end_matches('?'))
            {
                for &dep_name in dep_names {
                    self.by_name.entry(dep_name).or_default().insert(feature);
                }
            }
        }
    }

    /// True when any workspace member enables `name` on `package`.
    fn contains(&self, package: &Package, name: &str) -> bool {
        self.own
            .get(package.id.repr.as_str())
            .is_some_and(|set| set.contains(name))
            || self
                .by_name
                .get(package.name.as_str())
                .is_some_and(|set| set.contains(name))
    }
}

/// The one-based line of the key `name` in the `[features]` table.
pub fn feature_line(manifest: &str, name: &str) -> Option<u32> {
    feature_lines(manifest).remove(name)
}

/// The one-based line of each key in the `[features]` table.
pub fn feature_lines(manifest: &str) -> BTreeMap<String, u32> {
    let Ok(document) = toml_edit::Document::parse(manifest) else {
        return BTreeMap::new();
    };
    let Some(table) = document
        .get(FEATURES_TABLE)
        .and_then(toml_edit::Item::as_table_like)
    else {
        return BTreeMap::new();
    };
    let breaks: Vec<usize> = manifest.match_indices('\n').map(|(at, _)| at).collect();
    table
        .iter()
        .filter_map(|(name, _)| {
            let start = table.get_key_value(name)?.0.span()?.start;
            let line = breaks.partition_point(|&at| at < start) + 1;
            Some((name.to_owned(), u32::try_from(line).ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, names: &[&str]) -> (BTreeSet<String>, bool) {
        let names: BTreeSet<&str> = names.iter().copied().collect();
        let members = FxHashSet::default();
        let scan = Scan::new(&names, &members, false);
        scan.text(text);
        let outcome = scan.into_outcome();
        (outcome.credited, outcome.generic_read)
    }

    fn scan_stream_bytes(bytes: &[u8], names: &[&str]) -> BTreeSet<String> {
        let Ok(dir) = tempfile::tempdir() else {
            return BTreeSet::new();
        };
        let path = dir.path().join("sample.txt");
        if fs::write(&path, bytes).is_err() {
            return BTreeSet::new();
        }
        let names: BTreeSet<&str> = names.iter().copied().collect();
        let members = FxHashSet::default();
        let scan = Scan::new(&names, &members, false);
        let mut buf = WorkerBuf::new();
        scan.stream(&path, &mut buf);
        scan.into_outcome().credited
    }

    #[test]
    fn utf16_detection_matches_text_and_skips_binary() {
        let le: Vec<u8> = "cargo build --features fast\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let be: Vec<u8> = "cargo build --features fast\n"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        assert!(looks_like_utf16(&le));
        assert!(looks_like_utf16(&be));

        let binary: Vec<u8> = (0..512_usize)
            .map(|i| {
                if i % 5 == 0 {
                    0
                } else {
                    ((i * 31 + 7) % 256) as u8
                }
            })
            .collect();
        assert!(!looks_like_utf16(&binary));
        assert!(!looks_like_utf16(&[0; 64]));
    }

    #[test]
    fn utf16_words_across_chunk_boundary_and_after_non_ascii_are_credited() {
        // UTF-16LE word spanning byte 65536 without a BOM.
        let mut le_span: Vec<u8> = " "
            .repeat(CHUNK_BYTES / 2 - 2)
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        le_span.extend("fast ".encode_utf16().flat_map(u16::to_le_bytes));
        assert!(scan_stream_bytes(&le_span, &["fast"]).contains("fast"));

        // UTF-16BE word spanning byte 65536 without a BOM.
        let mut be_span: Vec<u8> = " "
            .repeat(CHUNK_BYTES / 2 - 2)
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        be_span.extend("fast ".encode_utf16().flat_map(u16::to_be_bytes));
        assert!(scan_stream_bytes(&be_span, &["fast"]).contains("fast"));

        // Non-ASCII UTF-16LE header without a BOM followed by an ASCII feature word.
        let non_ascii = format!("{} fast ", "Ж".repeat(600));
        let non_ascii_le: Vec<u8> = non_ascii
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(scan_stream_bytes(&non_ascii_le, &["fast"]).contains("fast"));
    }

    #[test]
    fn long_word_before_separator_does_not_split_a_later_word() {
        let mut data = vec![b'a'; 2 * CHUNK_BYTES + 16];
        let pad = (3 * CHUNK_BYTES) - data.len() - 2;
        data.extend(std::iter::repeat_n(b' ', pad));
        data.extend_from_slice(b"fast ");
        assert!(scan_stream_bytes(&data, &["fast"]).contains("fast"));
    }

    #[test]
    fn a_name_counts_in_each_spelling() {
        let text = "#[cfg(feature = \"a\")] writeln!(f, \"#[cfg(feature = \\\"b\\\")]\")\n\
                    cargo build --features c,d -Fe FEATURES ?= f\nrun: x --features=g.\n\
                    #[cfg(feature = r\"h\")]";
        let (credited, generic) = found(text, &["a", "b", "c", "d", "e", "f", "g", "h", "unused"]);
        assert_eq!(credited.len(), 8, "{credited:?}");
        assert!(!credited.contains("unused"));
        assert!(!generic);
    }

    #[test]
    fn a_name_inside_a_longer_word_does_not_count() {
        let (credited, _) = found("my_fast_path fasting", &["fast"]);
        assert!(credited.is_empty(), "{credited:?}");
    }

    #[test]
    fn variables_credit_their_feature_and_a_read_of_each_feature_is_found() {
        let (credited, generic) = found("env::var(\"CARGO_FEATURE_SERDE_JSON\")", &["serde-json"]);
        assert!(credited.contains("serde-json"));
        assert!(!generic);
        let (_, generic) = found("k.starts_with(\"CARGO_FEATURE_\")", &["x"]);
        assert!(generic);
        let (_, generic) = found("k.starts_with(\"CARGO_FEATURE\")", &["x"]);
        assert!(generic);
        let (credited, generic) = found(
            "CARGO_FEATURE_FOO.BAR CARGO_FEATURE_END.",
            &["foo.bar", "end"],
        );
        assert_eq!(credited.len(), 2, "{credited:?}");
        assert!(!generic);
    }

    #[test]
    fn the_features_table_and_the_ignore_lists_of_a_manifest_give_no_credit() {
        let manifest = "[package]\nname = \"a\"\n\n[features]\nfast = []\n\n[package.metadata.fallow.deps]\nignored = [\"fast\"]\n\n[dependencies]\nb = { path = \"b\", features = [\"slow\"] }\n";
        let kept = without_skipped_tables(manifest, true);
        assert!(!kept.contains("fast"), "{kept}");
        assert!(kept.contains("slow"), "{kept}");
        let outside = without_skipped_tables(manifest, false);
        assert_eq!(outside.matches("fast").count(), 1, "{outside}");
    }

    #[test]
    fn the_line_of_a_feature_key_is_found_only_in_its_table() {
        let manifest = "[package]\nname = \"a\"\n\n[features] # the features\ndefault = []\n\"quoted\" = []\nplain = []\n\n[dependencies]\nplain = \"1\"\n";
        assert_eq!(feature_line(manifest, "plain"), Some(7));
        assert_eq!(feature_line(manifest, "quoted"), Some(6));
        assert_eq!(feature_line(manifest, "missing"), None);
        let tricky = "[package]\nname = \"a\"\n\n[features] # \"the\" features\nlist = [\n  \"plain=x\",\n]\nplain = []\n";
        assert_eq!(feature_line(tricky, "plain"), Some(8));
        assert_eq!(
            feature_line(&tricky.replace('\n', "\r\n"), "plain"),
            Some(8)
        );
    }
}
