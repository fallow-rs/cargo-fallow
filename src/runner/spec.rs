//! What one static command wants from the runner.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::report::RustGateName;
use crate::rules::RuleSurface;
use crate::runner::CheckName;
use crate::scope::ScopeArgs;
use crate::structure::config::Mode;
use crate::structure::crap::CoverageArgs;
use crate::visibility::config::VisibilityOptions;

pub use crate::policy::GatePolicy;

/// Unparsed `--only-rules` or `--skip-rules` request resolved against workspace
/// rules during `runner::resolve`.
#[derive(Debug, Clone)]
pub struct RuleFilter {
    /// The command surface owning the rules.
    pub surface: RuleSurface,
    /// Rules passed to `--only-rules`.
    pub only: Vec<String>,
    /// Rules passed to `--skip-rules`.
    pub skip: Vec<String>,
}

/// What one static command wants from the runner. Each intended difference
/// between combined runs and standalone commands is a field.
#[derive(Debug)]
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
    /// Optional `--only-rules` / `--skip-rules` filter.
    pub rule_filter: Option<RuleFilter>,
    /// Gate enforcement policy.
    pub gate_policy: GatePolicy,
    /// True when `cargo metadata` also resolves the dependencies.
    pub resolves: bool,
    /// False only for `fix`. A baseline does not hide an edit, because `fix`
    /// must change the old findings too.
    pub reads_baseline: bool,
    /// Tells if the run judges stale suppression comments and stale baseline
    /// entries.
    pub staleness: Staleness,
    /// The gates that are enforced.
    pub enforced: BTreeSet<RustGateName>,
    /// The old version for the file-growth gate of `size`.
    pub growth: Growth,
    /// The LCOV flags of the CRAP score.
    pub coverage: CoverageArgs,
    /// The limit flags of `health`.
    pub limits: Limits,
    /// The search flags of `duplication`.
    pub clones: CloneSearch,
    /// The flags of `visibility`.
    pub visibility: VisibilityOptions,
    /// The counts for the health score.
    pub health: HealthCounts,
    /// True when preview rules (such as test-integrity) are enabled at `warn`
    /// unless overridden in `[workspace.metadata.fallow.rules]`.
    pub preview: bool,
    /// Optional target for item and function details.
    pub inspect: Option<crate::visibility::trace::inspect::Target>,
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
            rule_filter: None,
            gate_policy: GatePolicy::Default,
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
            inspect: None,
        }
    }

    /// Computes enforced gates for `checks` under `gate_policy` and
    /// `fail_on_parse_error`.
    pub fn enforced_gates(
        checks: &[CheckName],
        gate_policy: GatePolicy,
        fail_on_parse_error: bool,
    ) -> BTreeSet<RustGateName> {
        let mut enforced = BTreeSet::new();
        if gate_policy.enforces_findings() {
            for &check in checks {
                if check == CheckName::Parse {
                    continue;
                }
                enforced.extend(check.gates().iter().copied());
            }
        } else if gate_policy.enforces_explicit() && checks.contains(&CheckName::Duplication) {
            enforced.insert(RustGateName::DuplicationThreshold);
        }
        if fail_on_parse_error
            && gate_policy.enforces_explicit()
            && checks.contains(&CheckName::Parse)
        {
            enforced.insert(RustGateName::ParseError);
        }
        enforced
    }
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
    /// The ref of `--changed-since` / `--base`.
    pub base: Option<String>,
    /// True with `--staged`: the gate compares the index with HEAD.
    pub staged: bool,
    /// True when `base` compares with the working tree and not with HEAD.
    pub work_tree: bool,
    /// Optional `(git_root, tree_oid)` when auditing a materialized staged tree.
    pub staged_tree: Option<(std::path::PathBuf, String)>,
}

impl Growth {
    /// True with `--base` or `--staged`.
    pub const fn compares(&self) -> bool {
        self.base.is_some() || self.staged
    }
}

/// The limits of `health` that a flag sets. They win over the table.
#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    /// The value of `--max-cyclomatic`.
    pub cyclomatic: Option<u32>,
    /// The value of `--max-cognitive`.
    pub cognitive: Option<u32>,
    /// The value of `--max-crap`.
    pub crap: Option<f64>,
    /// The value of `--max-file-lines`.
    pub file_lines: Option<u32>,
}

impl Limits {
    /// True when any threshold override flag is set.
    pub const fn has_override(self) -> bool {
        self.cyclomatic.is_some()
            || self.cognitive.is_some()
            || self.crap.is_some()
            || self.file_lines.is_some()
    }
}

/// The settings of `duplication` that a flag sets. They win over the table.
#[derive(Debug, Clone, Copy, Default)]
pub struct CloneSearch {
    /// The value of `--mode`.
    pub mode: Option<Mode>,
    /// The value of `--min-tokens`.
    pub min_tokens: Option<u32>,
    /// The value of `--min-lines`.
    pub min_lines: Option<u32>,
    /// The value of `--min-occurrences`.
    pub min_occurrences: Option<u32>,
    /// The value of `--skip-local`.
    pub skip_local: bool,
    /// True with `--ignore-imports`, false with `--no-ignore-imports`.
    pub ignore_imports: Option<bool>,
    /// The value of `--threshold`.
    pub threshold: Option<f64>,
    /// True with `--production`, and false with `--no-production`.
    pub production: Option<bool>,
}

impl CloneSearch {
    /// True when a flag changes the clone groups. A threshold changes only its
    /// gate.
    pub const fn narrows(&self) -> bool {
        self.mode.is_some()
            || self.min_tokens.is_some()
            || self.min_lines.is_some()
            || self.min_occurrences.is_some()
            || self.skip_local
            || self.ignore_imports.is_some()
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
