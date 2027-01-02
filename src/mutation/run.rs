//! The `mutants` command: one package, one report.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::fsio;
use crate::mutation::coverage::{CoverageMap, LineTests};
use crate::mutation::diff::Changed;
use crate::mutation::engine::{Coverage, Engine, Stages};
use crate::mutation::equivalent::{self, SkippedMutant};
use crate::mutation::files::{Collected, CrateFile, TargetRoot, collect, copy_tree};
use crate::mutation::guard::{Guard, Limits};
use crate::mutation::plan::{
    Planned, keep_rebuild_only, lines_of, move_into_schema, rebuild_mutants, rewrites_of,
    schema_mutants,
};
use crate::mutation::report::{
    CoverageState, DiffInfo, FileSkip, Gaps, GateFlags, GuardInfo, INSPECT_KIND, InspectCoverage,
    InspectReport, InspectedMutant, KIND, LANGUAGE, MapSource, MutantRow, Report, Summary,
    actions_for,
};
use crate::mutation::target_cache::{TargetState, WorkspaceTarget};
use crate::mutation::workdir::{WorkDirs, prepare_copies};
use crate::report::{PROTOCOL_VERSION, SCHEMA_VERSION, TOOL_VERSION};
use crate::workspace::parse_edition;
use crate::workspace::{self, Member, Workspace};

/// The target kinds that the engine mutates. A proc-macro runs in the compiler,
/// so a test run does not select a mutant in it.
const MUTATED_KINDS: [&str; 6] = ["lib", "rlib", "dylib", "cdylib", "staticlib", "bin"];

/// The length of a mutant id.
const ID_DIGITS: usize = 16;

/// The tiers that a run selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierChoice {
    /// Only the schema tier.
    Schema,
    /// Only the rebuild tier.
    Rebuild,
    /// Both tiers.
    All,
}

/// The schema mutants that `--typecheck` compiles alone.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum TypecheckMode {
    /// Each mutant that survived.
    Survivors,
    /// Each mutant that a test executes, before its tests.
    All,
}

impl TierChoice {
    pub const fn has_schema(self) -> bool {
        matches!(self, Self::Schema | Self::All)
    }

    pub const fn has_rebuild(self) -> bool {
        matches!(self, Self::Rebuild | Self::All)
    }

    /// True when `site` belongs to a tier that this selection runs.
    pub const fn includes_site(self, site: &crate::mutation::sites::Site) -> bool {
        if site.form.in_schema() {
            self.has_schema()
        } else {
            self.has_rebuild()
        }
    }
}

impl Options {
    /// True when the schema also holds the operators that are not type-safe by
    /// construction. Such a mutant needs the rebuild tier when it breaks the
    /// schema, so only a run of both tiers moves it. `--tier schema` keeps the
    /// type-safe operators only, and `--no-schema` runs each mutant as a rebuild.
    pub fn schema_takes_rebuild_operators(&self) -> bool {
        self.tier == TierChoice::All && !self.no_schema
    }
}

/// The inputs of the command.
#[derive(Debug, Clone)]
pub struct Options {
    /// The manifest of the workspace or the package.
    pub manifest_path: Option<PathBuf>,
    /// The flags for each cargo call, also in the copies, for example `--offline`.
    pub cargo_flags: Vec<String>,
    /// The package to mutate. A workspace with one package needs no value.
    pub package: Option<String>,
    /// A new folder for the copies and the build output. Without a value the run
    /// uses a temporary folder and removes it at the end.
    pub work_dir: Option<PathBuf>,
    /// A shared Cargo target folder for reusing dependency builds across runs.
    pub target_cache: Option<PathBuf>,
    /// The selected tiers.
    pub tier: TierChoice,
    /// The test processes that run at the same time.
    pub jobs: usize,
    /// The parallel build jobs for cargo builds.
    pub build_jobs: usize,
    /// The limit for one test process.
    pub memory_limit_mib: u64,
    /// The floor of the free memory.
    pub low_memory_percent: u32,
    /// False only with `--no-memory-guard`.
    pub memory_guard: bool,
    /// The limit of each mutant run. Without a value it comes from the baseline.
    pub timeout: Option<Duration>,
    /// The time after which no new mutant starts.
    pub time_budget: Option<Duration>,
    /// The largest number of mutants to run.
    pub max_mutants: Option<usize>,
    /// False when a survivor and a timeout get no second run.
    pub retry: bool,
    /// True when each selected test of a mutant runs to its end, and the report has
    /// the kill matrix.
    pub kill_matrix: bool,
    /// With `kill_matrix`: the tests that the removal proposal keeps, by a part of
    /// their name.
    pub keep: Vec<String>,
    /// With `kill_matrix` or `from_report`: what the removal proposal weighs. A run
    /// weighs by `count` without it, a replay by the saved proposal's weight.
    pub weight: Option<crate::mutation::kill_matrix::proposal::Weight>,
    /// The saved report of `--from-report`: its proposal again, with no run.
    pub from_report: Option<PathBuf>,
    /// False when the doctests stay out.
    pub doctests: bool,
    /// True when the schema operators run through rebuilds, with no schema build.
    pub no_schema: bool,
    /// False when each mutant runs each test, with no coverage build.
    pub selection: bool,
    /// False when the run does not read or write its cache folder.
    pub cache: bool,
    /// True when the command compiles and runs the baselines, and runs no mutant.
    pub no_run: bool,
    /// True when the temporary work folder stays after the run.
    pub keep_work_dir: bool,
    /// True when each mutant that the tests of the package do not detect also runs
    /// the tests of each workspace member.
    pub test_workspace: bool,
    /// The files with mutants. An empty list means each file of the package.
    pub files: Vec<String>,
    /// The ids of `--exclude`: no test runs with these mutants, and they get `excluded`.
    pub exclude: Vec<String>,
    /// Optional allowlist of 16-hex-digit mutant IDs to execute (used by `mutation recheck`).
    pub only_ids: Vec<String>,
    /// Optional verdict document to dismiss equivalent or ignored mutants.
    pub verdicts: Option<PathBuf>,
    /// The ref of `--in-diff`.
    pub in_diff: Option<String>,
    /// The survivor gate, and the gates of `--fail-on-timeout` and
    /// `--fail-on-no-coverage`.
    pub gates: GateFlags,
    /// The id of `--inspect`.
    pub inspect: Option<String>,
    /// True when `--inspect` reads the map only from the cache.
    pub no_build: bool,
    /// True when the command only lists the mutants.
    pub list: bool,
    /// With `list`: true when the report also has the mutants that cannot change a
    /// result.
    pub show_skipped: bool,
    /// The mutants that `cargo check` compiles alone.
    pub typecheck: Option<TypecheckMode>,
    /// The output format.
    pub format: Format,
    /// True when the progress lines stay hidden.
    pub quiet: bool,
}

/// A safe default for the parallel jobs: a mutant can allocate without limit,
/// so a low number limits the damage, and the machine stays usable.
pub fn safe_jobs(cores: usize) -> usize {
    (cores / 4).clamp(1, 2)
}

/// The default parallel build jobs for cargo builds: bounded so compilation
/// uses the host without exhausting memory or starving other work.
pub fn safe_build_jobs(cores: usize) -> usize {
    cores.clamp(1, 8)
}

fn failure(action: &str, err: &io::Error) -> CliError {
    CliError::new(ErrorCode::MutationFailed, format!("cannot {action}: {err}"))
}

fn workdir_failure(err: &io::Error) -> CliError {
    let message = err.to_string();
    let action = if message.contains("target cache") {
        "open the target cache"
    } else {
        "create the work folder"
    };
    if err.kind() == io::ErrorKind::InvalidInput {
        return CliError::new(ErrorCode::InvalidArgument, message);
    }
    let error = failure(action, err);
    if err.kind() == io::ErrorKind::WouldBlock {
        error.with_help(
            "Wait for the other run to finish, or pass a different `--target-cache` path.",
        )
    } else {
        error
    }
}

/// Resolves `path` as the system does, also for a folder that the run must still make.
/// A `..` goes to the parent of the resolved folder. A missing folder holds no link, so
/// a `..` after it removes only its name.
fn normalize_path(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut resolved = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            // On Windows, `C:` without a root is the current folder of the drive.
            Component::Prefix(_) => resolved.push(part),
            _ => {
                resolved.push(part);
                if let Ok(real) = resolved.canonicalize() {
                    resolved = real;
                }
            }
        }
    }
    resolved
}

/// Rejects a `--target-cache` path that equals, sits inside, or contains the
/// workspace's own `target` directory.
fn check_target_cache_target_overlap(
    target_cache: Option<&Path>,
    workspace_target: &Path,
) -> Result<(), CliError> {
    let Some(cache) = target_cache else {
        return Ok(());
    };
    let norm_cache = normalize_path(cache);
    let norm_ws_target = normalize_path(workspace_target);
    if norm_cache.starts_with(&norm_ws_target) || norm_ws_target.starts_with(&norm_cache) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "the target cache `{}` overlaps with the workspace target folder `{}`",
                cache.display(),
                workspace_target.display()
            ),
        )
        .with_help(
            "Give a dedicated folder outside the workspace `target/` directory, for example \
             `~/.cache/cargo-fallow/target`.",
        ));
    }
    Ok(())
}

/// Rejects a work folder inside the workspace, because the copy of the workspace then
/// holds itself. The copy leaves out the target folder, so a path below it is valid.
/// With no `--work-dir`, the temporary folder of the system gets the same check.
fn check_work_folder(work_dir: Option<&Path>, root: &Path, target: &Path) -> Result<(), CliError> {
    let temporary = match std::env::temp_dir() {
        path if path.as_os_str().is_empty() => PathBuf::from("."),
        path => path,
    };
    let (folder, name, help) = match work_dir {
        Some(path) => (
            path,
            "work folder",
            "Give a path outside the workspace or under its target folder.",
        ),
        None => (
            temporary.as_path(),
            "temporary folder",
            "Set the temporary folder of the system, for example with `TMPDIR`, to a folder \
             outside the workspace, or give such a path with `--work-dir`.",
        ),
    };
    let path = normalize_path(folder);
    let real_root = normalize_path(root);
    let real_target = normalize_path(target);
    let target_inside = real_target != real_root && real_target.starts_with(&real_root);
    let in_default_target = path.starts_with(real_root.join("target"));
    let in_custom_target = target_inside && path.starts_with(&real_target);
    if !path.starts_with(&real_root) || in_default_target || in_custom_target {
        return Ok(());
    }
    Err(CliError::new(
        ErrorCode::InvalidArgument,
        format!(
            "the {name} `{}` is inside the workspace `{}`",
            folder.display(),
            root.display()
        ),
    )
    .with_help(help))
}

/// Runs the command.
pub fn run(options: &Options) -> Result<Report, CliError> {
    let start = Instant::now();
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    let verdicts = options
        .verdicts
        .as_deref()
        .map(|path| {
            crate::mutation::verdicts::VerdictMap::load(path, Some(workspace.root.as_std_path()))
        })
        .transpose()?;
    let member = find_member(&workspace, options.package.as_deref())?;
    let changed = options
        .in_diff
        .as_deref()
        .map(|reference| Changed::load(workspace.root.as_std_path(), reference))
        .transpose()?;
    check_target_cache_target_overlap(
        options.target_cache.as_deref(),
        workspace.target_dir.as_std_path(),
    )?;
    check_work_folder(
        options.work_dir.as_deref(),
        workspace.root.as_std_path(),
        workspace.target_dir.as_std_path(),
    )?;
    let dirs = WorkDirs::create(
        options.work_dir.as_deref(),
        options.target_cache.as_deref(),
        options.keep_work_dir,
        workspace.root.as_std_path(),
    )
    .map_err(|err| workdir_failure(&err))?;
    let run = Run {
        options,
        workspace: &workspace,
        member,
        changed: changed.as_ref(),
        verdicts: verdicts.as_ref(),
        start,
    };
    if options.list {
        run.list(&dirs)
    } else {
        run.run_in(&dirs)
    }
}

/// The inputs of one run of the command on one package.
struct Run<'a> {
    options: &'a Options,
    workspace: &'a Workspace,
    member: &'a Member,
    changed: Option<&'a Changed>,
    verdicts: Option<&'a crate::mutation::verdicts::VerdictMap>,
    start: Instant,
}

impl<'a> Run<'a> {
    /// The source files of the package with the mutants of this run.
    fn files(&self, root: &Path) -> Result<Sources, CliError> {
        let mut collected = collect(root, &target_roots(self.member));
        if self.options.schema_takes_rebuild_operators() {
            move_into_schema(&mut collected.files);
        }
        retain_selected_files(self.options, &mut collected.files)?;
        let sites_outside = self.changed.map_or(0, |changed| {
            let removed = changed.retain_sites(&mut collected.files);
            if self.options.tier.has_schema() {
                removed
            } else {
                0
            }
        });
        let mut skipped = equivalent::take_from_sites(&mut collected.files);
        if !self.options.tier.has_schema() {
            skipped.clear();
        }
        Ok(Sources {
            collected,
            sites_outside,
            skipped,
        })
    }

    fn engine(&self, guard: &'a Guard, dirs: &'a WorkDirs, files: &'a [CrateFile]) -> Engine<'a> {
        let members = self
            .workspace
            .members
            .iter()
            .map(|member| member.name.clone())
            .collect();
        Engine {
            options: self.options,
            guard,
            dirs,
            package_dir: package_folder(self.member),
            files,
            start: self.start,
            target_dir: self.workspace.target_dir.as_std_path().to_path_buf(),
            package: self.member.name.clone(),
            changed: self.changed,
            select: package_selection(self.workspace, self.member),
            target_state: TargetState::new(
                dirs,
                &self.options.cargo_flags,
                guard,
                WorkspaceTarget {
                    root: self.workspace.root.as_std_path().to_path_buf(),
                    members,
                    dependents: dependents_of(self.workspace, self.member),
                    package: self.member.name.clone(),
                },
            ),
        }
    }

    fn run_in(&self, dirs: &WorkDirs) -> Result<Report, CliError> {
        let guard = start_guard(self.options, dirs)?;
        let target_dir = self.workspace.target_dir.as_std_path();
        prepare_copies(
            self.workspace.root.as_std_path(),
            target_dir,
            dirs,
            &guard,
            &self.options.cargo_flags,
        )
        .map_err(|err| failure("copy the source tree", &err))?;
        let sources = self.files(&dirs.scratch)?;
        let (rows, stages) = self.engine(&guard, dirs, &sources.collected.files).run()?;
        Ok(self.report(rows, stages, sources, guard.kills()))
    }

    /// The report of `--list`. Nothing compiles and no test runs. The command copies
    /// the source tree only to find the map of this source in the cache.
    fn list(&self, dirs: &WorkDirs) -> Result<Report, CliError> {
        let guard = Guard::disabled();
        if self.options.cache && self.options.selection {
            copy_scratch(self.workspace, dirs)?;
        }
        let sources = self.files(self.workspace.root.as_std_path())?;
        let (rows, stages) = self.engine(&guard, dirs, &sources.collected.files).list()?;
        Ok(self.report(rows, stages, sources, 0))
    }

    fn report(
        &self,
        mut rows: Vec<MutantRow>,
        stages: Stages,
        sources: Sources,
        kills: u32,
    ) -> Report {
        let Sources {
            collected,
            sites_outside,
            mut skipped,
        } = sources;
        skipped.extend(stages.skipped);
        equivalent::sort(&mut skipped);
        let (options, member, changed) = (self.options, self.member, self.changed);
        finalize_rows(&mut rows, self.verdicts, options, &member.name);
        let summary = Summary {
            skipped_by_reason: options
                .show_skipped
                .then(|| equivalent::count_by_reason(&skipped)),
            ..Summary::of(&rows)
        };
        let no_run = options.no_run || options.list;
        let gates = options.gates.outcomes(&rows, no_run);
        let kill_matrix = options.kill_matrix.then(|| {
            let scope = crate::mutation::kill_matrix::Scope {
                files: !options.files.is_empty(),
                in_diff: options.in_diff.is_some(),
                tier: options.tier,
                stopped_by: stages.stopped_by,
                retry: options.retry,
                test_workspace: options.test_workspace,
            };
            // The run with no mutant of the unmodified copy, else of the schema build.
            let baseline = stages
                .baseline
                .clean
                .as_ref()
                .or(stages.baseline.schema.as_ref());
            let no_times = BTreeMap::new();
            let matrix = crate::mutation::kill_matrix::KillMatrix {
                own_lines: stages.selection.own_lines.clone(),
                ..crate::mutation::kill_matrix::of(&rows, &stages.selection.mapped_tests, scope)
            }
            .with_times(baseline.map_or(&no_times, |run| &run.nextest.times));
            // The run is done and its journal goes, so a refused weight keeps the
            // report: its replay with a pin, or by count, gives the proposal.
            matrix
                .clone()
                .with_proposal(&options.keep, options.weight.unwrap_or_default())
                .unwrap_or_else(|err| {
                    crate::console::warn(&format!(
                        "no removal proposal: {err}. The report keeps the kill matrix. \
                         Run `--from-report` with `--weight time` and `--keep`, or with \
                         `--weight count`."
                    ));
                    matrix
                })
        });
        Report {
            protocol_version: PROTOCOL_VERSION,
            schema_version: SCHEMA_VERSION,
            version: TOOL_VERSION,
            kind: KIND,
            language: LANGUAGE,
            package: member.name.clone(),
            package_version: member.version.clone(),
            total_issues: summary.survived,
            summary,
            gate_outcomes: gates,
            in_diff: changed.map(|changed| DiffInfo {
                reference: changed.reference.clone(),
                base: changed.base.clone(),
                changed_files: changed.file_count(),
                mutants_outside: sites_outside + stages.rewrites_outside_diff,
            }),
            stopped_by: stages.stopped_by,
            elapsed_ms: millis(self.start.elapsed()),
            baseline: stages.baseline,
            schema: stages.schema,
            rebuild: stages.rebuild,
            gaps: Gaps {
                untested_dependents: if options.test_workspace {
                    Vec::new()
                } else {
                    dependents_of(self.workspace, member)
                },
                equivalent: equivalent::count_left_out(&skipped),
                ..gaps_of(&collected, stages.doctests)
            },
            selection: stages.selection,
            workspace_tests: stages.workspace,
            typecheck: stages.typecheck,
            kill_matrix,
            skipped: options.show_skipped.then_some(skipped),
            guard: GuardInfo {
                enabled: options.memory_guard && !options.list,
                memory_limit_mib: options.memory_limit_mib,
                low_memory_percent: options.low_memory_percent,
                kills,
                jobs: options.jobs,
            },
            mutants: rows,
        }
    }
}

/// The source files of a run.
struct Sources {
    /// The files with the mutants of the run.
    collected: Collected,
    /// The schema sites that `--in-diff` left out.
    sites_outside: usize,
    /// The schema mutants that cannot change a result.
    skipped: Vec<SkippedMutant>,
}

/// Copies the source tree into the scratch folder, with no new lockfile. The key of
/// the map in the cache comes from this copy.
fn copy_scratch(workspace: &Workspace, dirs: &WorkDirs) -> Result<(), CliError> {
    let root = workspace.root.as_std_path();
    let canonical_root = fsio::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    let target_dir = workspace.target_dir.as_std_path();
    let canonical_target = fsio::canonical(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    let mut skip = vec![canonical_target.as_path()];
    if let Some(cache) = dirs.shared_target() {
        skip.push(cache);
    }
    copy_tree(&canonical_root, &dirs.scratch, &skip)
        .map_err(|err| failure("copy the source tree", &err))
}

/// Applies verdicts, acceptance flags, and inspect actions to each mutant row.
fn finalize_rows(
    rows: &mut [MutantRow],
    verdicts: Option<&crate::mutation::verdicts::VerdictMap>,
    options: &Options,
    package: &str,
) {
    let inspect = inspect_command(options, package);
    if let Some(map) = verdicts {
        map.apply_to_rows(rows);
    }
    for row in rows {
        options.gates.accept(row);
        row.actions = actions_for(row, &inspect);
    }
}

/// The command that inspects one mutant of this package, without the id.
fn inspect_command(options: &Options, package: &str) -> String {
    let manifest = options
        .manifest_path
        .as_ref()
        .map_or_else(String::new, |path| {
            format!(" --manifest-path {}", shell_word(&path.to_string_lossy()))
        });
    format!("cargo fallow mutation --package {package}{manifest} --inspect")
}

/// One word for a POSIX shell.
pub fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_./=:".contains(&byte));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// Shows one mutant and the tests that execute it. No mutated code runs: the
/// walk only reads the source, and a new coverage map runs the plain tests in a copy
/// under the guard.
pub fn inspect(options: &Options, id: &str) -> Result<InspectReport, CliError> {
    let start = Instant::now();
    if id.len() != ID_DIGITS
        || !id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{id}` is not a mutant id: an id has {ID_DIGITS} hexadecimal digits"),
        )
        .with_help("The `id` field of a `cargo fallow mutation` report has the value."));
    }
    let workspace = workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
    let (member, files, planned) = locate(&workspace, options.package.as_deref(), id)?;
    check_target_cache_target_overlap(
        options.target_cache.as_deref(),
        workspace.target_dir.as_std_path(),
    )?;
    check_work_folder(
        options.work_dir.as_deref(),
        workspace.root.as_std_path(),
        workspace.target_dir.as_std_path(),
    )?;
    let dirs = WorkDirs::create(
        options.work_dir.as_deref(),
        options.target_cache.as_deref(),
        options.keep_work_dir,
        workspace.root.as_std_path(),
    )
    .map_err(|err| workdir_failure(&err))?;
    let run = Run {
        options,
        workspace: &workspace,
        member,
        changed: None,
        verdicts: None,
        start,
    };
    let result = if options.no_build {
        run.cached_coverage(&dirs, &files, id)
    } else {
        (|| {
            let guard = start_guard(options, &dirs)?;
            let target_dir = workspace.target_dir.as_std_path();
            prepare_copies(
                workspace.root.as_std_path(),
                target_dir,
                &dirs,
                &guard,
                &options.cargo_flags,
            )
            .map_err(|err| failure("copy the source tree", &err))?;
            run.engine(&guard, &dirs, &files).map_only()
        })()
    };
    drop(dirs);
    let coverage = result?;
    let file = &files[planned.file];
    let map = coverage.map.unwrap_or_default();
    let (state, tests) = coverage_of(&map, file, &planned);
    let mut tests_without_data = map.unmapped;
    tests_without_data.sort_unstable();
    Ok(InspectReport {
        protocol_version: PROTOCOL_VERSION,
        schema_version: SCHEMA_VERSION,
        version: TOOL_VERSION,
        kind: INSPECT_KIND,
        language: LANGUAGE,
        package: member.name.clone(),
        mutant: inspected(file, &planned),
        coverage: InspectCoverage {
            map: coverage.source,
            state,
            tests,
            tests_without_data,
        },
    })
}

impl Run<'_> {
    /// The map of `--inspect --no-build`: only from the cache. Nothing compiles and
    /// no test runs, so a missing map is an error.
    fn cached_coverage(
        &self,
        dirs: &WorkDirs,
        files: &[CrateFile],
        id: &str,
    ) -> Result<Coverage, CliError> {
        copy_scratch(self.workspace, dirs)?;
        let guard = Guard::disabled();
        match self.engine(&guard, dirs, files).cached_map()? {
            Some(map) => Ok(Coverage {
                map: Some(map),
                source: MapSource::Cached,
                map_ms: 0,
            }),
            None => Err(self.no_cached_map(id)),
        }
    }

    fn no_cached_map(&self, id: &str) -> CliError {
        let command = format!("{} {id}", inspect_command(self.options, &self.member.name));
        let mut help =
            format!("Run `{command}` once to build the map. Then run this command again.");
        if !self.workspace.root.join("Cargo.lock").exists() {
            help.push_str(
                " The workspace has no Cargo.lock, so the key of the map comes from a new \
                 lockfile, and `--no-build` cannot make one. Run `cargo generate-lockfile` \
                 first.",
            );
        }
        CliError::new(
            ErrorCode::NoCachedMap,
            format!(
                "the cache has no coverage map for this source of package `{}`",
                self.member.name
            ),
        )
        .with_help(help)
    }
}

/// Finds the member and the mutant of an id in the source tree.
fn locate<'a>(
    workspace: &'a Workspace,
    package: Option<&str>,
    id: &str,
) -> Result<(&'a Member, Vec<CrateFile>, Planned), CliError> {
    let members: Vec<&Member> = match package {
        Some(_) => vec![find_member(workspace, package)?],
        None => workspace.members.iter().collect(),
    };
    for member in members {
        let mut collected = collect(workspace.root.as_std_path(), &target_roots(member));
        move_into_schema(&mut collected.files);
        let mut rewrites = rewrites_of(&collected.files);
        keep_rebuild_only(&mut rewrites);
        let found = schema_mutants(&collected.files)
            .into_iter()
            .chain(rebuild_mutants(&collected.files, &rewrites))
            .find(|planned| planned.row.id == id);
        if let Some(planned) = found {
            return Ok((member, collected.files, planned));
        }
    }
    Err(CliError::new(
        ErrorCode::InvalidArgument,
        format!("the source has no mutant `{id}`"),
    )
    .with_help(
        "An id changes when the text of its code changes. Run `cargo fallow mutation` again.",
    ))
}

fn coverage_of(
    map: &CoverageMap,
    file: &CrateFile,
    planned: &Planned,
) -> (CoverageState, Vec<String>) {
    if planned.constant {
        return (CoverageState::ConstantContext, Vec::new());
    }
    match map.tests_on(&file.path, lines_of(&file.original, &planned.report_range)) {
        LineTests::NoData => (CoverageState::NoLineData, Vec::new()),
        LineTests::Tests(found) => {
            let mut tests: Vec<String> = found
                .iter()
                .filter_map(|index| map.tests.get(*index as usize).cloned())
                .collect();
            tests.sort_unstable();
            let state = if tests.is_empty() {
                CoverageState::NotCovered
            } else {
                CoverageState::Covered
            };
            (state, tests)
        }
    }
}

fn inspected(file: &CrateFile, planned: &Planned) -> InspectedMutant {
    let row: &MutantRow = &planned.row;
    let text = &file.original;
    let start = text[..planned.range.start]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let end = text[planned.range.end..]
        .find('\n')
        .map_or(text.len(), |at| planned.range.end + at);
    let before = &text[start..end];
    let after = format!(
        "{}{}{}",
        &text[start..planned.range.start],
        planned.text,
        &text[planned.range.end..end]
    );
    InspectedMutant {
        id: row.id.clone(),
        tier: row.tier,
        operator: row.operator,
        file: row.file.clone(),
        line: row.line,
        column: row.column,
        replacement: row.replacement.clone(),
        before: before.to_owned(),
        after,
        under_cfg: row.under_cfg,
    }
}

/// A duration in whole milliseconds.
pub fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn start_guard(options: &Options, dirs: &WorkDirs) -> Result<Guard, CliError> {
    let help = "Pass `--no-memory-guard` only when another limit protects the machine.";
    let mut guard = if options.memory_guard {
        let limits = Limits::new(options.memory_limit_mib, options.low_memory_percent);
        Guard::start(limits)
            .map_err(|err| failure("start the memory guard", &err).with_help(help))?
    } else {
        Guard::disabled()
    };
    guard.set_run_folder(&dirs.root);
    if let Some(cache) = dirs.shared_target() {
        guard.add_run_folder(cache);
    }
    if cfg!(unix) {
        let exe = std::env::current_exe().map_err(|err| failure("find this program", &err))?;
        guard
            .start_watchdog(
                &exe,
                dirs.root.join("watchdog-roots"),
                &dirs.root,
                dirs.shared_target(),
                dirs.removes_folder(),
            )
            .map_err(|err| failure("start the watchdog", &err))?;
    }
    Ok(guard)
}

fn find_member<'a>(
    workspace: &'a Workspace,
    package: Option<&str>,
) -> Result<&'a Member, CliError> {
    let found = match package {
        Some(name) => workspace.members.iter().find(|member| member.name == name),
        None => match workspace.members.as_slice() {
            [member] => Some(member),
            _ => {
                return Err(CliError::new(
                    ErrorCode::InvalidArgument,
                    "the workspace has more than one package, so `--package` is required",
                ));
            }
        },
    };
    found.ok_or_else(|| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "the workspace has no package `{}`",
                package.unwrap_or_default()
            ),
        )
    })
}

/// True when `--file` selects this path. An empty list selects each path.
pub fn file_selected(selected: &[String], path: &str) -> bool {
    selected.is_empty()
        || selected.iter().any(|value| {
            let value = value.trim_start_matches("./").trim_end_matches('/');
            path == value
                || path
                    .strip_prefix(value)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

/// Removes the sites of each file that `--file` leaves out. The file stays in the
/// list: a target root holds the helper of the schema. A value that matches no file
/// is an error, because a run with the wrong scope looks like a clean result.
fn retain_selected_files(options: &Options, files: &mut [CrateFile]) -> Result<(), CliError> {
    for value in &options.files {
        let one = std::slice::from_ref(value);
        if !files.iter().any(|file| file_selected(one, &file.path)) {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--file {value}` matches no source file of the package"),
            )
            .with_help("Pass a path from the workspace root, for example `src/lib.rs`."));
        }
    }
    for file in files {
        if !file_selected(&options.files, &file.path) {
            file.found.sites.clear();
        }
    }
    Ok(())
}

/// The flags that select the packages of each build and each doctest run.
///
/// cargo runs in the package folder, and that selects the package, with one
/// exception: in the workspace root cargo selects the default members, and those can
/// leave out the root package. `--package` there needs the version: the same name
/// can be a dependency.
fn package_selection(workspace: &Workspace, member: &Member) -> Vec<String> {
    if workspace.members.len() > 1 && package_folder(member).as_os_str().is_empty() {
        return vec![
            "--package".to_owned(),
            format!("{}@{}", member.name, member.version),
        ];
    }
    Vec::new()
}

/// The members that depend on the package, directly or through other members. Their
/// tests can see a mutant, and they do not run without `--test-workspace`.
fn dependents_of(workspace: &Workspace, member: &Member) -> Vec<String> {
    let mut found: BTreeSet<&str> = BTreeSet::new();
    let mut frontier = vec![member.name.as_str()];
    while let Some(name) = frontier.pop() {
        for other in &workspace.members {
            if other.name != member.name
                && other
                    .links
                    .iter()
                    .any(|link| link.workspace && link.package == name)
                && found.insert(&other.name)
            {
                frontier.push(&other.name);
            }
        }
    }
    found.into_iter().map(str::to_owned).collect()
}

/// The folder of the package, relative to the workspace root.
fn package_folder(member: &Member) -> PathBuf {
    Path::new(&member.manifest_path)
        .parent()
        .map_or_default(Path::to_path_buf)
}

fn target_roots(member: &Member) -> Vec<TargetRoot> {
    member
        .targets
        .iter()
        .filter(|target| {
            target
                .kind
                .iter()
                .any(|kind| MUTATED_KINDS.contains(&kind.as_str()))
        })
        .filter(|target| !Path::new(&target.src_path).is_absolute())
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: parse_edition(&target.edition),
            test_only: false,
        })
        .collect()
}

fn gaps_of(collected: &Collected, doctests: bool) -> Gaps {
    let mut gaps = Gaps {
        files: collected.files.len(),
        files_skipped: collected
            .skipped
            .iter()
            .map(|file| FileSkip {
                path: file.path.clone(),
                reason: file.reason.clone(),
            })
            .collect(),
        unreached_src_files: collected.unreached,
        features: "default",
        doctests,
        ..Gaps::default()
    };
    for file in &collected.files {
        gaps.macro_tokens += file.found.skipped.macro_tokens;
        gaps.const_context += file.found.skipped.const_context;
        gaps.let_chain += file.found.skipped.let_chain;
        gaps.test_code += file.found.skipped.test_code;
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_word_quotes_only_when_it_must() {
        assert_eq!(shell_word("a/b-c_d.toml"), "a/b-c_d.toml");
        assert_eq!(shell_word("a b"), "'a b'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word(""), "''");
    }

    #[test]
    fn jobs_default_to_a_safe_value() {
        assert_eq!(safe_jobs(1), 1);
        assert_eq!(safe_jobs(7), 1);
        assert_eq!(safe_jobs(8), 2);
        assert_eq!(safe_jobs(128), 2);
    }

    #[test]
    fn build_jobs_scale_up_to_the_cap() {
        assert_eq!(safe_build_jobs(0), 1);
        assert_eq!(safe_build_jobs(1), 1);
        assert_eq!(safe_build_jobs(4), 4);
        assert_eq!(safe_build_jobs(8), 8);
        assert_eq!(safe_build_jobs(32), 8);
    }

    #[test]
    fn a_work_folder_is_outside_the_workspace_or_under_the_target_folder() {
        let Ok(base) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let ws = base.path().join("ws");
        let build = ws.join("build");
        let Ok(()) = std::fs::create_dir_all(&build) else {
            panic!("create ws/build");
        };

        for rel in [
            "work",
            "crates/a/work",
            ".git/work",
            ".",
            "target/../work",
            "missing/../work",
        ] {
            let path = ws.join(rel);
            assert!(
                check_work_folder(Some(&path), &ws, &build).is_err(),
                "{rel}"
            );
        }

        for rel in ["target/work", "build/work", "../work", "../ws-work"] {
            let path = ws.join(rel);
            assert!(check_work_folder(Some(&path), &ws, &build).is_ok(), "{rel}");
        }

        // Unix only: a symlink on Windows needs a privilege.
        #[cfg(unix)]
        {
            let outside = base.path().join("outside");
            let Ok(()) = std::fs::create_dir_all(&outside) else {
                panic!("create outside");
            };
            let link = ws.join("link");
            let Ok(()) = std::os::unix::fs::symlink(&outside, &link) else {
                panic!("create symlink");
            };
            let path = ws.join("link/../work");
            assert!(
                check_work_folder(Some(&path), &ws, &build).is_ok(),
                "link/../work"
            );
        }

        let bad_cache = ws.join("missing/../build/cache");
        assert!(
            check_target_cache_target_overlap(Some(&bad_cache), &build).is_err(),
            "missing/../build/cache"
        );
        let good_cache = ws.join("cache");
        assert!(
            check_target_cache_target_overlap(Some(&good_cache), &build).is_ok(),
            "cache"
        );

        // A target folder that equals or contains the workspace does not exempt paths
        // inside the workspace, because copy_tree only skips entries below the root.
        let work = ws.join("work");
        assert!(
            check_work_folder(Some(&work), &ws, &ws).is_err(),
            "target equals workspace"
        );
        assert!(
            check_work_folder(Some(&work), &ws, base.path()).is_err(),
            "target contains workspace"
        );
    }
}
