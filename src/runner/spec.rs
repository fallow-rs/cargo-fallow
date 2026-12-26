//! What one static command wants from the runner.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::deps;
use crate::error::{CliError, ErrorCode};
use crate::files::FilesArgs;
use crate::report::RustGateName;
use crate::runner::CheckName;
use crate::scope::ScopeArgs;
use crate::structure::config::Mode;
use crate::structure::crap::CoverageArgs;
use crate::structure::{BoundariesArgs, CommonArgs, ComplexityArgs, DupesArgs, SizeArgs};
use crate::visibility::config::VisibilityOptions;

/// What one static command wants from the runner. Each intended difference
/// between `check` and a single command is a field.
pub struct RunSpec {
    /// The command. It is the `kind` of a saved baseline file.
    pub command: &'static str,
    /// The checks that run, in report order.
    pub checks: Vec<CheckName>,
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The flags for each `cargo metadata` call.
    pub cargo_flags: Vec<String>,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// The scope flags: `--changed-since` and the baseline flags.
    pub scope: ScopeArgs,
    /// True when `cargo metadata` also resolves the dependencies.
    pub resolves: bool,
    /// False only for `fix`. A baseline does not hide an edit, because `fix`
    /// must change the old findings too.
    pub reads_baseline: bool,
    /// Tells if the run judges stale suppression comments and stale baseline
    /// entries.
    pub staleness: Staleness,
    /// The gates that a flag enforces.
    pub enforced: BTreeSet<RustGateName>,
    /// The old version for the file-growth gate of `size`.
    pub growth: Growth,
    /// The LCOV flags of the CRAP score.
    pub coverage: CoverageArgs,
    /// The limit flags of `complexity`.
    pub limits: Limits,
    /// The search flags of `dupes`.
    pub clones: CloneSearch,
    /// The flags of `visibility`.
    pub visibility: VisibilityOptions,
    /// The counts for the health score.
    pub health: HealthCounts,
    /// True when preview rules (such as test-integrity) are enabled at `warn`
    /// unless overridden in `[workspace.metadata.fallow.rules]`.
    pub preview: bool,
}

impl RunSpec {
    /// A run of `checks` with no gate, no flag and no health counts.
    pub fn new(command: &'static str, checks: Vec<CheckName>) -> Self {
        Self {
            command,
            resolves: checks.contains(&CheckName::Deps),
            checks,
            manifest_path: None,
            cargo_flags: Vec::new(),
            quiet: false,
            scope: ScopeArgs::default(),
            reads_baseline: true,
            staleness: Staleness::Judged,
            enforced: BTreeSet::new(),
            growth: Growth::default(),
            coverage: CoverageArgs::default(),
            limits: Limits::default(),
            clones: CloneSearch::default(),
            visibility: VisibilityOptions::table_only(),
            health: HealthCounts::Off,
            preview: false,
        }
    }

    /// A run of one check with the flags that each structure command has.
    fn common(command: &'static str, check: CheckName, args: &CommonArgs) -> Self {
        Self {
            manifest_path: args.manifest_path.clone(),
            cargo_flags: args.cargo.flags(),
            quiet: args.quiet,
            scope: args.scope.clone(),
            ..Self::new(command, vec![check])
        }
    }

    /// The run of `files`.
    pub fn files(args: &FilesArgs) -> Self {
        Self {
            enforced: gates([(args.fail_on_issues, RustGateName::UnusedFiles)]),
            ..Self::common("files", CheckName::Files, &args.common)
        }
    }

    /// The run of `deps`.
    pub fn deps(options: &deps::Options) -> Self {
        Self {
            manifest_path: options.manifest_path.clone(),
            cargo_flags: options.cargo_flags.clone(),
            quiet: options.quiet,
            scope: options.scope.clone(),
            enforced: gates([(options.fail_on_issues, RustGateName::ErrorSeverityFindings)]),
            ..Self::new("deps", vec![CheckName::Deps])
        }
    }

    /// The run of `visibility`.
    pub fn visibility(options: &VisibilityOptions) -> Self {
        Self {
            manifest_path: options.manifest_path.clone(),
            cargo_flags: options.cargo_flags.clone(),
            quiet: options.quiet,
            scope: options.scope.clone(),
            enforced: gates([(options.fail_on_issues, RustGateName::VisibilityFindings)]),
            visibility: options.clone(),
            ..Self::new("visibility", vec![CheckName::Visibility])
        }
    }

    /// The run of `boundaries`.
    pub fn boundaries(args: &BoundariesArgs) -> Self {
        Self {
            enforced: gates([(args.fail_on_violations, RustGateName::BoundaryViolations)]),
            ..Self::common("boundaries", CheckName::Boundaries, &args.common)
        }
    }

    /// The run of `size`. `--fail-on-growth` without an old version is an
    /// input error.
    pub fn size(args: &SizeArgs) -> Result<Self, CliError> {
        let growth = Growth {
            base: args.base.clone(),
            staged: args.staged,
        };
        if args.fail_on_growth && !growth.compares() {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                "`--fail-on-growth` needs an old version to compare with",
            )
            .with_help("Add `--base <ref>` or `--staged`."));
        }
        Ok(Self {
            enforced: gates([(
                args.fail_on_growth || args.fail_on_issues,
                RustGateName::FileGrowth,
            )]),
            growth,
            // A growth finding depends on the old version of the run, so the
            // run does not judge stale baseline entries.
            staleness: Staleness::NotJudged,
            ..Self::common("size", CheckName::Size, &args.common)
        })
    }

    /// The run of `complexity`.
    pub fn complexity(args: &ComplexityArgs) -> Self {
        let limits = Limits {
            max_cyclomatic: args.max_cyclomatic,
            max_cognitive: args.max_cognitive,
        };
        Self {
            enforced: gates([(args.fail_on_complexity, RustGateName::HealthFindings)]),
            // A limit flag changes the findings, so a baseline entry can be
            // stale with no change of the code.
            staleness: Staleness::unless(
                limits.max_cyclomatic.is_some() || limits.max_cognitive.is_some(),
            ),
            limits,
            coverage: args.coverage.clone(),
            ..Self::common("complexity", CheckName::Complexity, &args.common)
        }
    }

    /// The run of `dupes`.
    pub fn dupes(args: &DupesArgs) -> Self {
        let clones = CloneSearch {
            mode: args.mode,
            min_tokens: args.min_tokens,
            min_lines: args.min_lines,
            threshold: args.threshold,
            production: (args.production || args.no_production).then_some(args.production),
        };
        Self {
            // `--threshold` is the flag of the threshold gate. A threshold from
            // the table only reports the gate, the same as each other gate
            // without its flag.
            enforced: gates([
                (args.fail_on_clones, RustGateName::DuplicationFindings),
                (args.threshold.is_some(), RustGateName::DuplicationThreshold),
            ]),
            staleness: Staleness::unless(clones.narrows()),
            clones,
            ..Self::common("dupes", CheckName::Dupes, &args.common)
        }
    }
}

/// The gates whose flag is true.
fn gates<const N: usize>(flags: [(bool, RustGateName); N]) -> BTreeSet<RustGateName> {
    flags
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, gate)| gate)
        .collect()
}

/// Tells if a run judges stale suppression comments and stale baseline
/// entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staleness {
    /// The run judges them.
    Judged,
    /// A flag of the run changes the findings, so an entry can be stale with
    /// no change of the code.
    NotJudged,
}

impl Staleness {
    /// `NotJudged` when a flag changes the findings of the run.
    pub const fn unless(changed: bool) -> Self {
        if changed {
            Self::NotJudged
        } else {
            Self::Judged
        }
    }
}

/// The old version for the file-growth gate of `size`.
#[derive(Debug, Clone, Default)]
pub struct Growth {
    /// The ref of `--base`.
    pub base: Option<String>,
    /// True with `--staged`: the gate compares the index with HEAD.
    pub staged: bool,
}

impl Growth {
    /// True with `--base` or `--staged`.
    pub const fn compares(&self) -> bool {
        self.base.is_some() || self.staged
    }
}

/// The limits of `complexity` that a flag sets. They win over the table.
#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    /// The value of `--max-cyclomatic`.
    pub max_cyclomatic: Option<u32>,
    /// The value of `--max-cognitive`.
    pub max_cognitive: Option<u32>,
}

/// The settings of `dupes` that a flag sets. They win over the table.
#[derive(Debug, Clone, Copy, Default)]
pub struct CloneSearch {
    /// The value of `--mode`.
    pub mode: Option<Mode>,
    /// The value of `--min-tokens`.
    pub min_tokens: Option<u32>,
    /// The value of `--min-lines`.
    pub min_lines: Option<u32>,
    /// The value of `--threshold`.
    pub threshold: Option<f64>,
    /// True with `--production`, and false with `--no-production`.
    pub production: Option<bool>,
}

impl CloneSearch {
    /// True when a flag changes the clone groups. A threshold changes only its
    /// gate.
    const fn narrows(&self) -> bool {
        self.mode.is_some()
            || self.min_tokens.is_some()
            || self.min_lines.is_some()
            || self.production.is_some()
    }
}

/// The counts for the health score that a run makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthCounts {
    /// No count. The run then makes only the work of its checks.
    Off,
    /// The counts of the workspace.
    Score,
    /// The counts of the workspace, and the scores of each file.
    Files,
    /// The counts of the workspace, the file scores, and the git churn since
    /// this `--since` value.
    Hotspots {
        /// The `--since` duration or ISO date.
        since: String,
    },
}

impl HealthCounts {
    /// True when the run makes the counts for the health score.
    pub const fn counts(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// True when the run computes per-file scores.
    pub const fn scores(&self) -> bool {
        matches!(self, Self::Files | Self::Hotspots { .. })
    }

    /// The `--since` value when the run preloads git churn for `--hotspots`.
    pub fn hotspots_since(&self) -> Option<&str> {
        match self {
            Self::Hotspots { since } => Some(since),
            _ => None,
        }
    }
}
