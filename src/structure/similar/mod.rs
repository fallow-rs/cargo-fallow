//! `similar-code`: pairs of functions that do the same work in other words.
//!
//! The search runs in this process on the syntax trees. It starts no other
//! program, reads no network and sends no source. Each function of the
//! production code gets a [`profile`], and [`search`] compares the profiles.
//! The result is a list of candidates for a person to read. It is no finding: it
//! has no rule, no severity and no gate.
//!
//! These pairs are left out, because the similar text has another reason:
//!
//! - The two functions are copies that the `loose` mode of `duplication` finds.
//! - The two functions implement the same method of the same trait.
//! - The names differ only in a suffix such as `_mut`, for one operation with
//!   two kinds of access.
//! - One function holds the other one.
//! - A `// fallow-ignore-next-line code-duplication` comment is above one of the
//!   functions.

pub mod inspect;
mod profile;
mod search;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use fallow_report_protocol::exit_code::EXIT_OK;
use ra_ap_syntax::AstNode as _;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::{Xxh3, xxh3_64};

use crate::console::{self, Progress, printable};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::macro_modules::folder_files;
use crate::modules::{Packages, TargetRoot, matches_prefix};
use crate::parse::{Edition, ParseOutcome, with_parsed};
use crate::report::{PROTOCOL_VERSION, TOOL_VERSION};
use crate::scope::{Scope, ScopeArgs};
use crate::source_set::{SourceSet, has_generated_marker, is_generated};
use crate::structure::config::{self, Duplication, Mode};
use crate::structure::dupes;
use crate::structure::report::plural;
use crate::structure::source::{
    self, File, Heavy, LineIndex, Loaded, Needs, Skipped, SourceFacts, SourceFileData,
};
use crate::workspace::{self, Workspace};
use profile::Profile;
use search::Pair;

/// The version of the document shape. A change that removes a member or
/// changes its type increments it.
const SCHEMA_VERSION: u32 = 1;
/// The smallest score of a candidate without `--min-score`.
pub const DEFAULT_MIN_SCORE: f64 = 0.8;
/// The smallest body of a function without `--min-tokens`, in tokens.
pub const DEFAULT_MIN_TOKENS: u32 = 60;
/// The most candidates without `--top`.
pub const DEFAULT_TOP: usize = 20;
/// The most shared names of a candidate in the report.
const SHARED_NAMES: usize = 8;
/// The suffixes that tell the kind of access, and not another operation.
const ACCESS_SUFFIXES: [&str; 6] = ["_mut", "_ref", "_async", "_sync", "_blocking", "_unchecked"];

/// The options of a run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format: human text or JSON.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// The flags for `cargo metadata`.
    pub cargo_flags: Vec<String>,
    /// Keep a pair with one function in a changed file, when set.
    pub changed_since: Option<String>,
    /// Keep a pair with one function in these packages, when not empty.
    pub packages: Vec<String>,
    /// The smallest score of a candidate.
    pub min_score: f64,
    /// The smallest body of a function, in tokens.
    pub min_tokens: u32,
    /// The most candidates of the report.
    pub top: usize,
    /// Keep only pairs with functions of two packages.
    pub cross_crate: bool,
}

/// Snapshot metadata binding candidate pairs to the exact source bytes on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeSnapshot")]
pub struct Snapshot {
    /// The version of the snapshot shape.
    pub schema_version: u32,
    /// Deterministic digest of the snapshot files and candidate entries.
    pub digest: String,
    /// Workspace-relative file paths referenced by candidates mapped to their `xxh3` content hash.
    pub files: BTreeMap<String, String>,
}

/// The document of `similar-code`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeReport")]
pub struct Report {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the document shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `similar-code`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Snapshot digest and file hashes for fail-closed `similar-code inspect`.
    pub snapshot: Snapshot,
    /// The counts and the settings of the run.
    pub summary: Summary,
    /// The candidates, the highest score first.
    pub candidates: Vec<Candidate>,
}

/// The counts and the settings of a run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeSummary")]
pub struct Summary {
    /// The functions with enough code to compare.
    pub functions: usize,
    /// The pairs at or over `min_score`. The report can show fewer, see `top`.
    pub total_candidates: usize,
    /// The smallest score of a candidate, from 0 to 1.
    pub min_score: f64,
    /// The smallest body of a function, in tokens.
    pub min_tokens: u32,
    /// The most candidates that the report shows.
    pub top: usize,
    /// True when only pairs with functions of two packages count.
    pub cross_crate: bool,
    /// The files that the search did not read.
    pub skipped_files: Vec<Skipped>,
}

/// Two functions that can do the same work.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeCandidate")]
pub struct Candidate {
    /// A stable id: `sc_` and a hash of the paths and the names.
    pub id: String,
    /// The mean of `shape` and `names`, from 0 to 1.
    pub score: f64,
    /// The similarity of the control flow and the operations, from 0 to 1.
    pub shape: f64,
    /// The similarity of the names that the functions use from other code, from
    /// 0 to 1.
    pub names: f64,
    /// The rarest names that both functions use.
    pub shared_names: Vec<String>,
    /// The two functions, sorted by file and line.
    pub functions: [Place; 2],
}

/// One function of a candidate.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "SimilarCodeFunction")]
pub struct Place {
    /// The package.
    pub package: String,
    /// The name, with the type or the trait of its block.
    pub name: String,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The one-based line of the name.
    pub line: u32,
    /// The one-based last line.
    pub end_line: u32,
}

/// Runs the search and writes the document. The exit code is 0 for each result.
pub fn run(options: &Options) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let workspace = {
        let _phase = progress.phase("Reading cargo metadata");
        workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?
    };
    let report = report(options, &workspace, progress)?;
    let text = match options.format {
        Format::Json => crate::section::report_text(&report)?,
        _ => human(&report),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// One function with its file.
struct Unit<'a> {
    path: &'a str,
    package: &'a str,
    profile: &'a Profile,
}

fn report(
    options: &Options,
    workspace: &Workspace,
    progress: Progress,
) -> Result<Report, CliError> {
    let settings = Duplication {
        mode: Mode::Loose,
        min_occurrences: 2,
        skip_local: false,
        ..config::duplication_section(workspace)?
    };
    let scope = Scope::load(
        workspace,
        &ScopeArgs {
            changed_since: options.changed_since.clone(),
            packages: options.packages.clone(),
            ..ScopeArgs::default()
        },
        false,
    )?;
    let (loaded, profiles) = {
        let _phase = progress.phase("Reading the source files");
        read(workspace, options.min_tokens)
    };
    let files: Vec<&File> = loaded
        .files
        .iter()
        .filter(|file| {
            !file.skip_metrics
                && !file.test_only
                && !is_support_code(&file.path)
                && !matches_prefix(&file.path, &settings.exclude)
        })
        .collect();
    let packages = Packages::new(workspace);
    let units: Vec<Unit<'_>> = files
        .iter()
        .flat_map(|file| {
            let own = profiles.get(&file.path).map_or(&[][..], Vec::as_slice);
            own.iter().map(|profile| Unit {
                path: &file.path,
                package: packages.of(&file.path).unwrap_or_default(),
                profile,
            })
        })
        .collect();
    let copies = {
        let _phase = progress.phase("Finding clones");
        Copies::find(&files, &settings)?
    };
    let _phase = progress.phase("Comparing the functions");
    let list: Vec<&Profile> = units.iter().map(|unit| unit.profile).collect();
    let mut pairs = search::pairs(&list, options.min_score, &|first, second| {
        let (first, second) = (&units[first], &units[second]);
        (options.cross_crate && first.package == second.package)
            || !(scope.keeps(first.path) || scope.keeps(second.path))
            || is_expected(first, second)
            || copies.hold(first, second)
            || hidden(&scope, first)
            || hidden(&scope, second)
    });
    pairs.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.functions.cmp(&b.functions))
    });
    let rarity = word_users(&list);
    let total_candidates = pairs.len();
    pairs.truncate(options.top);
    let candidates: Vec<Candidate> = pairs
        .iter()
        .map(|pair| candidate(pair, &units, &rarity))
        .collect();
    let snapshot = build_snapshot(workspace.root.as_std_path(), &candidates);
    Ok(Report {
        protocol_version: PROTOCOL_VERSION,
        schema_version: SCHEMA_VERSION,
        version: TOOL_VERSION,
        kind: "similar-code",
        language: "rust",
        snapshot,
        summary: Summary {
            functions: units.len(),
            total_candidates,
            min_score: options.min_score,
            min_tokens: options.min_tokens,
            top: options.top,
            cross_crate: options.cross_crate,
            skipped_files: loaded.skipped_files(),
        },
        candidates,
    })
}

/// Computes the snapshot file hash map and digest for `candidates`.
fn build_snapshot(root: &std::path::Path, candidates: &[Candidate]) -> Snapshot {
    let mut files = BTreeMap::new();
    for pair in candidates {
        for place in &pair.functions {
            if !files.contains_key(&place.path)
                && let Ok(bytes) = fs::read(root.join(&place.path))
            {
                files.insert(place.path.clone(), hash_bytes(&bytes));
            }
        }
    }
    let digest = compute_snapshot_digest(SCHEMA_VERSION, &files, candidates);
    Snapshot {
        schema_version: SCHEMA_VERSION,
        digest,
        files,
    }
}

/// Formats the `xxh3` content hash of raw file bytes.
fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:016x}", xxh3_64(bytes))
}

/// Computes the deterministic length-prefixed digest over all snapshot fields
/// and candidate records.
fn compute_snapshot_digest(
    schema_version: u32,
    files: &BTreeMap<String, String>,
    candidates: &[Candidate],
) -> String {
    let write_str = |hasher: &mut Xxh3, text: &str| {
        hasher.update(&(text.len() as u64).to_le_bytes());
        hasher.update(text.as_bytes());
    };
    let mut hasher = Xxh3::new();
    hasher.update(&schema_version.to_le_bytes());
    hasher.update(&(files.len() as u64).to_le_bytes());
    for (path, hash) in files {
        write_str(&mut hasher, path);
        write_str(&mut hasher, hash);
    }
    hasher.update(&(candidates.len() as u64).to_le_bytes());
    for pair in candidates {
        write_str(&mut hasher, &pair.id);
        hasher.update(&pair.score.to_bits().to_le_bytes());
        hasher.update(&pair.shape.to_bits().to_le_bytes());
        hasher.update(&pair.names.to_bits().to_le_bytes());
        hasher.update(&(pair.shared_names.len() as u64).to_le_bytes());
        for shared in &pair.shared_names {
            write_str(&mut hasher, shared);
        }
        for place in &pair.functions {
            write_str(&mut hasher, &place.package);
            write_str(&mut hasher, &place.path);
            write_str(&mut hasher, &place.name);
            hasher.update(&place.line.to_le_bytes());
            hasher.update(&place.end_line.to_le_bytes());
        }
    }
    format!("snap_{:016x}", hasher.digest())
}

/// What one parse of a file gives.
struct FileData {
    lines: u32,
    generated: bool,
    facts: SourceFacts,
    heavy: Mutex<Option<Heavy>>,
    profiles: Mutex<Vec<Profile>>,
}

/// Reads each file of the workspace one time: the tokens for the clone search
/// and the profiles by path.
fn read(workspace: &Workspace, min_tokens: u32) -> (Loaded, FxHashMap<String, Vec<Profile>>) {
    let root = workspace.root.as_std_path();
    let needs = Needs {
        functions: false,
        tokens: Some((Mode::Loose, true, false)),
    };
    let files = SourceSet::new(
        root,
        Box::new(move |_: &str, edition: Edition, text: &str| {
            load(edition, text, needs, min_tokens)
        }),
    );
    let roots = production_roots(workspace);
    files.warm(&roots, |visit, data| {
        let mut modules = data.facts.modules.clone();
        for folder in &data.facts.module_folders {
            modules.extend(folder_files(root, visit, folder, &mut Vec::new()));
        }
        modules
    });
    let loaded = source::load_roots(root, &roots, needs, &|path, edition, take| {
        files.get(path, edition).as_ref().as_ref().map_or_else(
            |failure| Err(failure.clone()),
            |data| {
                Ok(SourceFileData {
                    lines: data.lines,
                    generated: data.generated,
                    facts: data.facts.clone(),
                    heavy: take.then(|| take_from(&data.heavy)).flatten(),
                })
            },
        )
    });
    let profiles = loaded
        .files
        .iter()
        .filter_map(|file| {
            let entry = files.loaded(&file.path)?;
            let data = entry.as_ref().as_ref().ok()?;
            Some((file.path.clone(), take_from(&data.profiles)))
        })
        .collect();
    (loaded, profiles)
}

/// The root file of each target. A file that only a test, a benchmark or an example
/// compiles counts as test code, at each path.
fn production_roots(workspace: &Workspace) -> Vec<TargetRoot> {
    let targets = workspace.members.iter().flat_map(|member| &member.targets);
    let mut roots = source::target_roots(workspace);
    for (root, target) in roots.iter_mut().zip(targets) {
        root.test_only |= target
            .kind
            .iter()
            .any(|kind| matches!(kind.as_str(), "bench" | "example"));
    }
    roots
}

fn take_from<T: Default>(slot: &Mutex<T>) -> T {
    std::mem::take(&mut *slot.lock().unwrap_or_else(PoisonError::into_inner))
}

fn load(
    edition: Edition,
    text: &str,
    needs: Needs,
    min_tokens: u32,
) -> Result<FileData, ParseOutcome> {
    let generated = is_generated(text) || has_generated_marker(text);
    with_parsed(text, edition, |file, normalized| {
        let (facts, heavy) = source::source_facts_of(file, normalized, edition, needs, generated);
        let profiles = if generated {
            Vec::new()
        } else {
            profile::profiles_of(file.syntax(), &LineIndex::new(normalized), min_tokens)
        };
        FileData {
            lines: source::count_lines(text),
            generated,
            facts,
            heavy: Mutex::new(Some(heavy)),
            profiles: Mutex::new(profiles),
        }
    })
}

/// True for a file of a test, a benchmark or an example. Such code repeats
/// itself by design.
fn is_support_code(path: &str) -> bool {
    path.split('/')
        .any(|folder| matches!(folder, "tests" | "benches" | "examples"))
}

/// The copies that the clone search finds: for each file, the lines of each
/// place with the number of its group.
struct Copies(FxHashMap<String, Vec<(usize, u32, u32)>>);

impl Copies {
    fn find(files: &[&File], settings: &Duplication) -> Result<Self, CliError> {
        let limits = dupes::Limits::default();
        let found = dupes::detect(files, settings, &limits, &|_, _| false).map_err(
            |dupes::TimedOut| {
                CliError::new(
                    ErrorCode::TimedOut,
                    format!(
                        "the clone search did not finish in {} s",
                        limits.deadline.as_secs()
                    ),
                )
                .with_help("Add the large generated or data files to `exclude` in `[workspace.metadata.fallow.duplication]`.")
            },
        )?;
        let mut places: FxHashMap<String, Vec<(usize, u32, u32)>> = FxHashMap::default();
        for (group, clone) in found.groups.iter().enumerate() {
            for place in &clone.instances {
                places.entry(place.file.clone()).or_default().push((
                    group,
                    place.start_line,
                    place.end_line,
                ));
            }
        }
        Ok(Self(places))
    }

    /// True when copies of one or more groups cover at least half of the lines
    /// of each function.
    fn hold(&self, first: &Unit<'_>, second: &Unit<'_>) -> bool {
        let (first_lines, second_lines) = (self.lines(first), self.lines(second));
        let covered =
            |own: &FxHashMap<usize, u32>, other: &FxHashMap<usize, u32>, unit: &Unit<'_>| {
                let lines: u32 = own
                    .iter()
                    .filter(|(group, _)| other.contains_key(group))
                    .map(|(_, lines)| lines)
                    .sum();
                lines * 2 > unit.profile.end_line - unit.profile.start_line
            };
        covered(&first_lines, &second_lines, first) && covered(&second_lines, &first_lines, second)
    }

    /// The copied lines of a function, by group.
    fn lines(&self, unit: &Unit<'_>) -> FxHashMap<usize, u32> {
        let mut lines = FxHashMap::default();
        for &(group, start, end) in self.0.get(unit.path).into_iter().flatten() {
            let start = start.max(unit.profile.start_line);
            let end = end.min(unit.profile.end_line);
            if start <= end {
                *lines.entry(group).or_default() += end - start + 1;
            }
        }
        lines
    }
}

/// True when the two functions are similar for a reason that the names tell.
fn is_expected(first: &Unit<'_>, second: &Unit<'_>) -> bool {
    let (a, b) = (first.profile, second.profile);
    let nested =
        first.path == second.path && a.start_line.max(b.start_line) <= a.end_line.min(b.end_line);
    let same_method = a.trait_method.is_some() && a.trait_method == b.trait_method;
    nested || same_method || (a.name != b.name && operation(&a.name) == operation(&b.name))
}

/// The name without the suffixes that tell the kind of access.
fn operation(name: &str) -> &str {
    ACCESS_SUFFIXES.iter().fold(name, |name, suffix| {
        name.strip_suffix(suffix).unwrap_or(name)
    })
}

fn hidden(scope: &Scope, unit: &Unit<'_>) -> bool {
    let line = unit.profile.start_line;
    scope.hides(
        "duplication",
        dupes::DUPES_RULE,
        unit.path,
        Some(&(line..=line)),
    )
}

/// The number of functions that use each word.
fn word_users<'a>(profiles: &[&'a Profile]) -> FxHashMap<&'a str, usize> {
    let mut users: FxHashMap<&str, usize> = FxHashMap::default();
    for word in profiles.iter().flat_map(|profile| profile.words.keys()) {
        *users.entry(word).or_default() += 1;
    }
    users
}

fn candidate(pair: &Pair, units: &[Unit<'_>], users: &FxHashMap<&str, usize>) -> Candidate {
    let (first, second) = (&units[pair.functions.0], &units[pair.functions.1]);
    let mut shared: Vec<&str> = first
        .profile
        .words
        .keys()
        .filter(|word| second.profile.words.contains_key(*word))
        .map(String::as_str)
        .collect();
    shared.sort_by_key(|word| (users.get(word).copied().unwrap_or(0), *word));
    shared.truncate(SHARED_NAMES);
    let mut hasher = Xxh3::new();
    for unit in [first, second] {
        for part in [unit.path, &unit.profile.name] {
            hasher.update(part.as_bytes());
            hasher.update(&[0]);
        }
        if unit.profile.copy > 0 {
            hasher.update(unit.profile.copy.to_string().as_bytes());
        }
    }
    Candidate {
        id: format!("sc_{:016x}", hasher.digest()),
        score: round(pair.score),
        shape: round(pair.shape),
        names: round(pair.words),
        shared_names: shared.into_iter().map(str::to_owned).collect(),
        functions: [place(first), place(second)],
    }
}

fn place(unit: &Unit<'_>) -> Place {
    Place {
        package: unit.package.to_owned(),
        name: unit.profile.name.clone(),
        path: unit.path.to_owned(),
        line: unit.profile.line,
        end_line: unit.profile.end_line,
    }
}

fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn human(report: &Report) -> String {
    let summary = &report.summary;
    let mut text = format!(
        "cargo fallow similar-code: {} {} compared, {} {} at or over a score of {:.2}\n",
        summary.functions,
        plural(summary.functions, "function", "functions"),
        summary.total_candidates,
        plural(summary.total_candidates, "similar pair", "similar pairs"),
        summary.min_score,
    );
    for candidate in &report.candidates {
        let _ = writeln!(
            text,
            "\n{} score {:.2} (shape {:.2}, names {:.2})",
            candidate.id, candidate.score, candidate.shape, candidate.names,
        );
        for place in &candidate.functions {
            let _ = writeln!(
                text,
                "  {}:{} {} [{}]",
                printable(&place.path),
                place.line,
                printable(&place.name),
                printable(&place.package),
            );
        }
        let names: Vec<_> = candidate
            .shared_names
            .iter()
            .map(|name| printable(name))
            .collect();
        let _ = writeln!(text, "  shared names: {}", names.join(", "));
    }
    let more = summary.total_candidates - report.candidates.len();
    if more > 0 {
        let _ = writeln!(
            text,
            "\nand {more} more {}. Use `--top` to show more.",
            plural(more, "pair", "pairs"),
        );
    }
    if summary.total_candidates > 0 {
        text.push_str(
            "\nA pair is a candidate for a person to read. It does not change the exit code.\n",
        );
    }
    let skipped = summary.skipped_files.len();
    if skipped > 0 {
        let _ = writeln!(
            text,
            "{skipped} {} not read. The JSON output has the reasons.",
            plural(skipped, "file was", "files were"),
        );
    }
    text
}
