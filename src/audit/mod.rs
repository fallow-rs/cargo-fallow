//! The `audit` command: a verdict on the findings that a change introduces.
//!
//! The command runs the static checks on the working tree and on the merge
//! base of `HEAD` and a base ref. A finding that both runs have is inherited,
//! and each other finding is introduced. By default only an introduced finding
//! counts for the verdict.
//!
//! The report has the findings of the changed files. It also has each
//! introduced dead-code finding of another file, because a change can remove
//! the last use of an item that the diff does not show.
//!
//! - [`base`] finds the base ref and runs the checks on the base commit.
//! - [`changes`] reads the lines and the renames of the diff.
//! - [`report`] holds the verdict and the JSON report.
//! - [`output`] writes the report in each format.
//! - [`review`] writes the pull request comments and the reviews.
//! - [`brief`] holds `--brief` and `--decisions`, and [`structure`] the facts
//!   that they read.

mod base;
pub mod brief;
pub mod cache;
mod changes;
pub mod complexity;
mod output;
pub mod report;
pub mod review;
mod staged;
mod structure;
pub mod weakening;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use fallow_report_protocol::{GateOutcome, GateStatus};

use crate::baseline;
use crate::check::{self, report::CheckReport};
use crate::console::Progress;
use crate::diff::ChangedFiles;
use crate::error::{CliError, ErrorCode};
use crate::finding::Finding;
use crate::format::Format;
use crate::hooks::base::Export;
use crate::policy::GatePolicy;
use crate::render::output::Output;
use crate::report::RustGateName;
use crate::runner::AnalysisKind;
use crate::scope::{Packages, ScopeArgs};
use crate::workspace::{self, Workspace};

use base::{BaseRef, Clones, MatchResult, Side};
use changes::Diff;
use report::{AuditFinding, AuditReport, Kept, WorsenedPolicy};
use staged::StagedTree;
use weakening::WeakeningKind;

/// The check of the files that do not parse.
const PARSE: &str = "parse";

/// The findings that count for the verdict.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "AuditGate")]
pub enum Gate {
    /// Only the findings that the change introduces.
    NewOnly,
    /// Each finding in a changed file. The run does not read the base commit.
    All,
}

/// The document that a run writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// The verdict and the findings.
    Verdict,
    /// `--brief` with at most this number of decisions.
    Brief(usize),
    /// `--decisions` with at most this number of decisions.
    Decisions(usize),
}

/// The options of an `audit` run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// The flags for `cargo metadata` calls.
    pub cargo_flags: Vec<String>,
    /// The ref of `--base`. Without it, the run finds the default base.
    pub base: Option<String>,
    /// The members of `--package`.
    pub packages: Vec<String>,
    /// True when the run ignores the configured baseline.
    pub no_baseline: bool,
    /// True when the JSON report gets `_meta`.
    pub explain: bool,
    /// The findings that count.
    pub gate: Gate,
    /// Gate enforcement policy.
    pub gate_policy: GatePolicy,
    /// True when a finding with the `warn` severity fails the verdict.
    pub fail_on_findings: bool,
    /// True when a file that does not parse fails the verdict.
    pub fail_on_parse_error: bool,
    /// The analyses to run.
    pub analyses: Vec<AnalysisKind>,
    /// Optional `--production` / `--no-production` override for duplication.
    pub production: Option<bool>,
    /// True when the run bypasses the base-commit cache.
    pub no_cache: bool,
    /// Weakening kinds that fail the audit gate when detected.
    pub fail_on_weakening: Vec<WeakeningKind>,
    /// How to handle inherited findings whose measured metric became worse.
    pub worsened: WorsenedPolicy,
    /// True when auditing the staged git index instead of the working tree.
    pub staged: bool,
    /// The document to write.
    pub view: View,
}

impl Options {
    /// The analyses of an audit, in report order.
    pub const ANALYSES: [AnalysisKind; 4] = [
        AnalysisKind::DeadCode,
        AnalysisKind::Architecture,
        AnalysisKind::Duplication,
        AnalysisKind::Health,
    ];

    /// The options of the checks. `saved` gets the clone groups of the run.
    fn check_options(&self, saved: PathBuf) -> check::Options {
        check::Options {
            kind: "audit",
            quiet: self.quiet,
            only_analyses: self.analyses.clone(),
            gate_policy: GatePolicy::ReportOnly,
            scope: ScopeArgs {
                save_baseline: Some(saved),
                ..ScopeArgs::default()
            },
            production: self.production,
            ..check::Options::combined()
        }
    }
}

/// The working tree (or staged tree) side of a run.
struct Head<'a> {
    options: &'a Options,
    /// Original git workspace root for git commands and base exports.
    git_root: PathBuf,
    /// Original workspace target directory for the base-commit cache.
    cache_target_dir: PathBuf,
    /// Workspace being audited (the materialized staged tree when `--staged`).
    workspace: Workspace,
    /// Materialized staged index directory, kept alive until drop.
    staged: Option<StagedTree>,
    base: BaseRef,
    changed: ChangedFiles,
    diff: Diff,
    /// The packages of `--package`.
    packages: Option<Packages>,
}

/// Runs `audit`, writes the document and returns the exit code.
pub fn run(options: &Options, output: &Output) -> Result<u8, CliError> {
    let progress = Progress::new(options.quiet);
    let head = Head::load(options)?;
    let judged = head.judge(progress)?;
    let report = &judged.report;
    let fails = match options.view {
        View::Verdict => {
            output.write(options.format, &|format| {
                output::text(report, &head.diff, format)
            })?;
            report.fails_run()
        }
        View::Brief(max) | View::Decisions(max) => {
            let export = match judged.export {
                Some(export) => export,
                None => head.export()?,
            };
            progress.step("Reading the structure of the change");
            let facts = structure::facts(&head, report, &export)?;
            let full = matches!(options.view, View::Brief(_));
            output.write(options.format, &|format| {
                brief::text(report, &facts, max, full, format)
            })?;
            false
        }
    };
    Ok(if fails { EXIT_GATE_FAILED } else { EXIT_OK })
}

/// The report, and the base tree when the run made one.
struct Judged {
    report: AuditReport,
    export: Option<Export>,
}

/// The result of comparing head findings and complexity against the base commit.
struct BaseComparison {
    marks: Vec<MatchResult>,
    export: Option<Export>,
    cleared_complexity: Vec<complexity::ClearedComplexity>,
}

impl BaseComparison {
    fn skipped(finding_count: usize) -> Self {
        Self {
            marks: vec![MatchResult::SKIPPED; finding_count],
            export: None,
            cleared_complexity: Vec::new(),
        }
    }
}

impl<'a> Head<'a> {
    fn load(options: &'a Options) -> Result<Self, CliError> {
        let (git_root, cache_target_dir, workspace, staged, base, mut changed, mut diff) =
            if options.staged {
                let (git_root, cache_target_dir) =
                    StagedTree::locate_git_workspace(options.manifest_path.as_deref())?;
                let staged_tree = StagedTree::materialize(&git_root)?;
                let base = match options.base.as_deref() {
                    Some(reference) => BaseRef::resolve(&git_root, Some(reference))?,
                    None => BaseRef {
                        reference: "HEAD".to_owned(),
                        description: Some("staged index against HEAD".to_owned()),
                        flag: "--staged",
                    },
                };
                let base_sha = crate::diff::fork_point(&git_root, base.flag, &base.reference)?;
                let diff = Diff::load_staged(
                    &git_root,
                    &base_sha,
                    staged_tree.tree_oid(),
                    staged_tree.workspace(),
                )?;
                let staged_manifest = staged_tree.manifest();
                let staged_workspace =
                    workspace::load(Some(&staged_manifest), &options.cargo_flags)?;
                let changed = ChangedFiles::new(
                    &staged_workspace,
                    &base.reference,
                    base_sha,
                    BTreeSet::new(),
                );
                (
                    git_root,
                    cache_target_dir,
                    staged_workspace,
                    Some(staged_tree),
                    base,
                    changed,
                    diff,
                )
            } else {
                let orig_workspace =
                    workspace::load(options.manifest_path.as_deref(), &options.cargo_flags)?;
                let git_root = orig_workspace.root.as_std_path().to_path_buf();
                let cache_target_dir = orig_workspace.target_dir.as_std_path().to_path_buf();
                let base = BaseRef::resolve(&git_root, options.base.as_deref())?;
                let changed = ChangedFiles::load(&orig_workspace, base.flag, &base.reference)?;
                let diff = Diff::load(&git_root, &changed)?;
                (
                    git_root,
                    cache_target_dir,
                    orig_workspace,
                    None,
                    base,
                    changed,
                    diff,
                )
            };
        // This list does not depend on the files that are staged.
        changed.files = std::mem::take(&mut diff.files);
        let packages = (!options.packages.is_empty())
            .then(|| Packages::new(&workspace, &options.packages))
            .transpose()?;
        Ok(Self {
            options,
            git_root,
            cache_target_dir,
            workspace,
            staged,
            base,
            changed,
            diff,
            packages,
        })
    }

    /// The original git workspace root.
    fn git_root(&self) -> &Path {
        &self.git_root
    }

    /// The target directory used for the base-commit cache.
    fn cache_target_dir(&self) -> &Path {
        &self.cache_target_dir
    }

    /// The root directory of the files being audited (working tree or staged tree).
    fn head_root(&self) -> &Path {
        self.workspace.root.as_std_path()
    }

    /// The tree of the base commit in a temporary folder.
    fn export(&self) -> Result<Export, CliError> {
        crate::hooks::base::export(&self.git_root, &self.changed.base).map_err(|detail| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "cannot read the base commit {}: {detail}",
                    self.changed.base
                ),
            )
            .with_help(base::HELP)
        })
    }

    /// Runs the checks and compares the findings with the base commit.
    fn judge(&self, progress: Progress) -> Result<Judged, CliError> {
        let side = self.check()?;
        let accepted = crate::scope::load_baseline(
            &self.workspace,
            &ScopeArgs {
                no_baseline: self.options.no_baseline,
                ..ScopeArgs::default()
            },
        )?;
        let mut findings = side.report.findings.clone();
        let baseline = accepted.map(|loaded| {
            let mut absorbed = side.clones.absorbed(&loaded, &findings).into_iter();
            findings.retain(|_| !absorbed.next().unwrap_or_default());
            baseline::Summary {
                path: loaded.path.clone(),
                matched: loaded.matched(),
                stale: Vec::new(),
            }
        });
        let compares = self.options.gate == Gate::NewOnly;
        findings.retain(|finding| {
            self.touches(finding) || (compares && self.can_break_elsewhere(finding))
        });
        let BaseComparison {
            marks,
            export,
            cleared_complexity,
        } = self.compare_against_base(progress, &side, &findings, compares)?;
        let security_suppressions_without_reason = self.security_suppressions_without_reason();
        let weakening_signals = if compares {
            let scoped_changed: BTreeSet<String> = self
                .diff
                .listed
                .iter()
                .filter(|path| {
                    self.selects(path)
                        || *path == "Cargo.toml"
                        || path.starts_with(".github/workflows/")
                        || *path == ".gitlab-ci.yml"
                })
                .cloned()
                .collect();
            weakening::detect(&weakening::Inputs {
                git_root: self.git_root(),
                head_root: self.head_root(),
                base_sha: &self.changed.base,
                changed: &scoped_changed,
                renames: &self.diff.renames,
            })?
        } else {
            Vec::new()
        };
        let mut demoted = BTreeSet::new();
        let mut kept = Vec::new();
        for (finding, mark) in findings.into_iter().zip(marks) {
            let group = side.clones.group(&finding).map(str::to_owned);
            let mut introduced = mark.introduced;
            if introduced == Some(true)
                && let Some(group) = &group
                && !self.adds_clone_line(&finding)
            {
                demoted.insert(group.clone());
                introduced = Some(false);
            }
            if self.touches(&finding) || introduced == Some(true) {
                kept.push((AuditFinding::new(finding, introduced, mark.worsened), group));
            }
        }
        let parse = self.parse_gate(&side.report, &kept);
        let mut report = AuditReport::new(self, kept, demoted.len(), parse, weakening_signals)?;
        report.baseline = baseline;
        report.cleared_complexity = cleared_complexity;
        report.security_suppressions_without_reason = security_suppressions_without_reason;
        Ok(Judged { report, export })
    }

    /// Loads the base commit when needed, compares findings against it, and
    /// computes cleared-complexity metrics.
    fn compare_against_base(
        &self,
        progress: Progress,
        side: &Side,
        findings: &[Finding],
        compares: bool,
    ) -> Result<BaseComparison, CliError> {
        let selected_changed: BTreeSet<String> = self
            .changed
            .files
            .iter()
            .filter(|path| self.selects(path))
            .cloned()
            .collect();
        let needs_for_findings = compares && !findings.is_empty();
        let needs_for_complexity = compares
            && self.options.analyses.contains(&AnalysisKind::Health)
            && !selected_changed.is_empty();
        if !needs_for_findings && !needs_for_complexity {
            return Ok(BaseComparison::skipped(findings.len()));
        }
        progress.step("Checking the base commit");
        let loaded = match base::load_base(self) {
            Ok(pair) => pair,
            Err(err) if needs_for_findings => return Err(err),
            Err(_) => return Ok(BaseComparison::skipped(findings.len())),
        };
        let (base_data, export) = loaded;
        let cleared_complexity = if needs_for_complexity {
            let head_complexity = complexity::extract_complexity(&side.report);
            let max_cognitive = crate::structure::config::health_section(&self.workspace)
                .map_or(15, |cfg| cfg.max_cognitive);
            complexity::analyze(
                &base_data.complexity,
                &head_complexity,
                self.workspace.root.as_std_path(),
                &self.diff.renames,
                &selected_changed,
                max_cognitive,
            )
        } else {
            Vec::new()
        };
        let marks = if findings.is_empty() {
            Vec::new()
        } else {
            base::compare(self, &base_data, &side.clones, findings)
        };
        Ok(BaseComparison {
            marks,
            export,
            cleared_complexity,
        })
    }

    /// Security suppression comments in changed files that lack a reason.
    fn security_suppressions_without_reason(&self) -> Vec<crate::suppress::SuppressionEntry> {
        crate::suppress::list_paths(
            self.workspace.root.as_std_path(),
            self.changed
                .files
                .iter()
                .filter(|path| self.selects(path))
                .map(String::as_str),
        )
        .into_iter()
        .filter(|entry| entry.security_without_reason)
        .collect()
    }

    /// Runs the checks on the working tree (or materialized staged tree).
    fn check(&self) -> Result<Side, CliError> {
        let temp = base::folder()?;
        let saved = temp.path().join("head.json");
        let mut options = self.options.check_options(saved.clone());
        if let Some(staged) = &self.staged {
            options.manifest_path = Some(staged.manifest());
            options.base = Some(self.changed.base.clone());
            options.staged_tree = Some((self.git_root.clone(), staged.tree_oid().to_owned()));
        } else {
            options
                .manifest_path
                .clone_from(&self.options.manifest_path);
            options.base = Some(self.changed.base.clone());
        }
        options.cargo_flags.clone_from(&self.options.cargo_flags);
        options.scope.packages.clone_from(&self.options.packages);
        let report = check::execute(&options)?;
        Ok(Side {
            clones: Clones::read(&saved)?,
            report,
        })
    }

    /// True when a place of the finding is in a changed file of the selected
    /// packages.
    fn touches(&self, finding: &Finding) -> bool {
        base::places(finding)
            .any(|place| self.changed.files.contains(&place.path) && self.selects(&place.path))
    }

    /// True when `--package` keeps the path.
    fn selects(&self, path: &str) -> bool {
        self.packages
            .as_ref()
            .is_none_or(|packages| packages.keeps(path))
    }

    /// True for a finding that a change of another file can cause.
    fn can_break_elsewhere(&self, finding: &Finding) -> bool {
        !self.changed.files.is_empty() && matches!(finding.check, "deps" | "files" | "visibility")
    }

    /// True when the change adds a line of a copy of the clone.
    fn adds_clone_line(&self, finding: &Finding) -> bool {
        base::places(finding).any(|place| {
            let start = place.line.unwrap_or(1);
            self.selects(&place.path)
                && self
                    .diff
                    .first_added(&place.path, start, place.end_line.unwrap_or(start))
                    .is_some()
        })
    }

    /// The parse gate for the changed files. Only this gate judges a file that
    /// does not parse: the verdict warns, and `--fail-on-parse-error` fails it.
    fn parse_gate(&self, report: &CheckReport, kept: &[Kept]) -> GateOutcome {
        let enforced = self.options.fail_on_parse_error
            && self.options.gate_policy.enforces_explicit()
            && self.options.view == View::Verdict;
        let broken: BTreeSet<&str> = kept
            .iter()
            .map(|(found, _)| found)
            .filter(|found| found.finding.check == PARSE && !found.inherited())
            .map(|found| found.finding.location.path.as_str())
            .collect();
        let mut files = report
            .gate_outcomes
            .get(&RustGateName::ParseError)
            .map_or_default(|outcome| outcome.files.clone());
        files.retain(|file| broken.contains(file.path.as_str()));
        let status = if files.is_empty() {
            GateStatus::Pass
        } else {
            GateStatus::Fail
        };
        GateOutcome::with_files(status, enforced, files)
    }
}
