//! The `security` command: places in the Rust code that can be a security
//! defect. A finding is a candidate to verify, and not a proven defect.
//!
//! The check runs only as its own command. No bare run and no other command
//! includes it. It reads the production code of the workspace: test items,
//! test targets, benches, examples, build scripts, generated files and folders
//! with test data have no finding.
//!
//! Each candidate has a confidence. A run reports the `high` candidates of the
//! categories whose measured precision on held-out projects is 90 percent or
//! more. `tests/corpus/security-precision.json` records the measurement.
//! `--candidates` adds the rest, and also each password hash that only its use
//! shows. That evidence is `high` and has too few measured findings.
//!
//! The analysis stays in one function and one file. It resolves a name through
//! the imports of the file, so a local type with the name of a weak hash is no
//! candidate.

mod accounts;
mod commands;
mod crypto;
mod flow;
mod names;
mod places;
mod randomness;
mod scan;
mod secrets;
mod select;
mod transport;
mod value;
mod walk;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use cargo_metadata::Metadata;
use rustc_hash::FxHashSet;
use serde::Serialize;

use crate::console::{Progress, printable};
use crate::error::CliError;
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::report::RustGateName as Gate;
use crate::rules::RuleSurface;
use crate::scope::Scope;
use crate::section::Checked;
use crate::security::scan::{Hit, Proof};
use crate::structure::cfg::{Condition, Features, feature_table, is_in_production};
use crate::structure::report::{Action, Report, plural, shared_actions};
use crate::structure::source::Skipped;
use crate::structure::{standalone, visit};
use crate::workspace::Workspace;

/// The check name.
pub const CHECK: &str = "security";

/// One category of candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    /// Outside data inside the script text of a shell.
    CommandInjection,
    /// A credential in a string literal.
    HardcodedSecret,
    /// A predictable generator makes a secret.
    InsecureRandomness,
    /// A broken hash on a secret, or a broken cipher.
    WeakCrypto,
    /// A request to a public host over `http://`.
    CleartextTransport,
    /// A C function with no bounds check, or a library from an outside path.
    UnsafeFfi,
}

impl Rule {
    /// Each category, in report order.
    pub const ALL: [Self; 6] = [
        Self::CommandInjection,
        Self::HardcodedSecret,
        Self::InsecureRandomness,
        Self::WeakCrypto,
        Self::CleartextTransport,
        Self::UnsafeFfi,
    ];

    /// The kebab-case rule name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CommandInjection => "command-injection",
            Self::HardcodedSecret => "hardcoded-secret",
            Self::InsecureRandomness => "insecure-randomness",
            Self::WeakCrypto => "weak-crypto",
            Self::CleartextTransport => "cleartext-transport",
            Self::UnsafeFfi => "unsafe-ffi",
        }
    }

    /// The number of the weakness in the CWE list.
    const fn cwe(self) -> u32 {
        match self {
            Self::CommandInjection => 78,
            Self::HardcodedSecret => 798,
            Self::InsecureRandomness => 338,
            Self::WeakCrypto => 327,
            Self::CleartextTransport => 319,
            Self::UnsafeFfi => 676,
        }
    }

    /// True when the measured precision lets a run without `--candidates`
    /// report the category.
    pub const fn on_by_default(self) -> bool {
        match self {
            Self::WeakCrypto => true,
            Self::CommandInjection
            | Self::HardcodedSecret
            | Self::InsecureRandomness
            | Self::CleartextTransport
            | Self::UnsafeFfi => false,
        }
    }

    /// Short description for SARIF rule metadata.
    const fn sarif_description(self) -> &'static str {
        match self {
            Self::CommandInjection => "Outside data is part of the script text of a shell.",
            Self::HardcodedSecret => "The source contains a credential.",
            Self::InsecureRandomness => "A predictable random generator makes a secret.",
            Self::WeakCrypto => {
                "A broken hash protects a secret, or the code uses a broken cipher."
            }
            Self::CleartextTransport => "The code sends a request to a public host over HTTP.",
            Self::UnsafeFfi => "The code calls a C function that has no bounds check.",
        }
    }

    /// The next step for a person.
    fn action(self) -> Action {
        let (kind, text) = match self {
            Self::CommandInjection => (
                "pass-an-argument",
                "Give the data to the program as its own argument, with no shell",
            ),
            Self::HardcodedSecret => (
                "rotate-secret",
                "Revoke the credential and read the new one from the environment or a secret store",
            ),
            Self::InsecureRandomness => (
                "use-a-secure-generator",
                "Get the value from `OsRng`, `getrandom` or `rand::rng()`",
            ),
            Self::WeakCrypto => (
                "replace-the-algorithm",
                "Use Argon2 or scrypt for a password, SHA-256 for a hash, or an AEAD cipher",
            ),
            Self::CleartextTransport => ("use-https", "Use an `https://` URL"),
            Self::UnsafeFfi => (
                "use-a-bounded-call",
                "Use a function that takes the size of the buffer, or a safe Rust type",
            ),
        };
        Action::manual(kind, text)
    }
}

/// How strong the evidence of a candidate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "SecurityConfidence")]
pub enum Confidence {
    /// The code shows the weakness itself. A run without `--candidates` reports
    /// it when the category also has the precision for it, and when a name says
    /// that a weak hash is a password hash.
    High,
    /// The code has a pattern that is often harmless. Only a run with
    /// `--candidates` reports it.
    Low,
}

/// One step from the source of the data to the place that uses it.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SecurityTraceStep")]
pub struct TraceStep {
    /// `source` or `sink`.
    pub role: &'static str,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The one-based line number.
    pub line: u32,
    /// The one-based column number.
    pub column: u32,
    /// What happens at the place.
    pub label: String,
}

/// One security candidate.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SecurityFinding")]
pub struct Finding {
    /// The category.
    pub rule: &'static str,
    /// The number of the weakness in the CWE list.
    pub cwe: u32,
    /// The severity of the rule.
    pub severity: Severity,
    /// How strong the evidence is.
    pub confidence: Confidence,
    /// True when `trace` shows a way from an outside source to the sink.
    pub source_backed: bool,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The one-based line number.
    pub line: u32,
    /// The one-based column number.
    pub column: u32,
    /// What is wrong. The text never holds a secret value.
    pub message: String,
    /// The way from the outside source to the sink, or an empty list.
    pub trace: Vec<TraceStep>,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// The summary of a `security` run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SecuritySummary")]
pub struct Summary {
    /// The number of files that the check read.
    pub files: usize,
    /// True when the run has `--candidates`.
    pub candidates: bool,
    /// The number of findings of each category.
    pub by_rule: BTreeMap<&'static str, usize>,
    /// The number of candidates that the report leaves out: the low-confidence
    /// ones, each one of a category that is not on by default, and each password
    /// hash that only its use shows. `--candidates` reports them.
    pub omitted_candidates: usize,
    /// The files that the check could not read.
    pub skipped: Vec<Skipped>,
}

/// The flags of `security`.
#[derive(Debug, Clone, clap::Args)]
pub struct SecurityArgs {
    /// Report also the patterns that are often harmless.
    #[arg(long)]
    pub candidates: bool,
    /// The rule filter.
    #[command(flatten)]
    pub rules: crate::structure::RuleFilterArgs,
}

/// Path parts of test data, samples and tools that no user runs.
const SUPPORT_FOLDERS: [&str; 22] = [
    "test",
    "tests",
    "testing",
    "testsuite",
    "test-suite",
    "test_utils",
    "test-utils",
    "testutils",
    "fixtures",
    "mock",
    "mocks",
    "bench",
    "benches",
    "benchmarks",
    "example",
    "examples",
    "demo",
    "demos",
    "fuzz",
    "e2e",
    "xtask",
    "testdata",
];

/// Runs `security` and gives its report, with the scope for the policy pass.
pub fn run(
    options: &standalone::Options,
    candidates: bool,
) -> Result<(Scope, Checked<Report<Summary, Finding>>), CliError> {
    let progress = Progress::new(options.quiet);
    let (workspace, metadata, scope) = options.load(RuleSurface::Security, progress)?;
    let phase = progress.phase("Reading the source files");
    let files = visit::files(&workspace, scan::scan);
    drop(phase);
    // Without `--candidates` a comment or a baseline entry of a low-confidence
    // candidate matches nothing, and a file that the check could not read has
    // no candidate, so the run cannot call either stale.
    let scope = scope.narrowed(!candidates || !files.skipped.is_empty());
    let parse_gate = options.parse_gate(&workspace, &files, &scope);
    let packages = members(&workspace, &metadata, &files.files);
    let mut report = Collected {
        keeps_accounts: crypto::keeps_accounts(&metadata),
        ..Collected::default()
    };
    for file in &files.files {
        if file.support || file.generated || is_support_path(&file.path) {
            continue;
        }
        report.files += 1;
        if let Some(hits) = file.value() {
            let hits: Vec<Hit> = hits
                .iter()
                .filter_map(|hit| {
                    let members = || {
                        let members = file.members.iter();
                        members.filter_map(|&index| packages.get(index)?.as_ref())
                    };
                    if !members().any(|member| member.can_build(&file.around, hit)) {
                        return None;
                    }
                    let mut hit = hit.clone();
                    hit.proofs = members()
                        .flat_map(|member| member.proofs(&file.around, &hit))
                        .cloned()
                        .collect();
                    for Proof { proven, .. } in &hit.proofs {
                        hit.candidate.high |= proven.is_high;
                        hit.candidate.digest.proof.is_account |= proven.is_account;
                        hit.candidate.digest.proof.is_named |= proven.is_named;
                        hit.candidate.digest.proof.is_named_and_high |= proven.is_named_and_high;
                    }
                    Some(hit)
                })
                .collect();
            report.add(&file.path, &hits, candidates, &scope);
        }
    }
    let summary = Summary {
        files: report.files,
        candidates,
        by_rule: BTreeMap::new(),
        omitted_candidates: report.omitted,
        skipped: files.skipped,
    };
    let mut document = Report::new(CHECK, summary, report.findings);
    document.gate_outcomes = parse_gate;
    let mut checked = standalone::checked(
        document,
        report.shared,
        Gate::SecurityFindings,
        &scope,
        options.gate_policy,
    );
    for finding in &checked.report.findings {
        *checked
            .report
            .summary
            .by_rule
            .entry(finding.rule)
            .or_default() += 1;
    }
    Ok((scope, checked))
}

/// What the manifest of a member says about its code.
struct Declared {
    /// The `[features]` table, or `None` when a build can turn on a feature
    /// without the features that it implies.
    features: Option<Features>,
    libraries: FxHashSet<String>,
}

impl Declared {
    /// True when a production build of the member can have the candidate: its
    /// conditions can hold, and the package has the library that it names.
    fn can_build(&self, around: &Condition, hit: &Hit) -> bool {
        let library = hit.candidate.library.as_deref();
        if library.is_some_and(|name| !self.libraries.contains(&crypto::plain_library(name))) {
            return false;
        }
        let conditions: Vec<Condition> = hit.conditions.iter().chain([around]).cloned().collect();
        is_in_production(&conditions, self.features.as_ref())
    }

    /// The later calls that make the candidate sure in a production build.
    fn proofs<'a>(
        &'a self,
        around: &'a Condition,
        hit: &'a Hit,
    ) -> impl Iterator<Item = &'a Proof> {
        hit.proofs.iter().filter(move |proof| {
            let conditions = hit.conditions.iter().chain(&proof.conditions);
            let conditions = conditions.chain([around]);
            let conditions: Vec<Condition> = conditions.cloned().collect();
            is_in_production(&conditions, self.features.as_ref())
        })
    }
}

/// The manifests in the order of `Workspace::members`.
fn members(
    workspace: &Workspace,
    metadata: &Metadata,
    files: &[visit::Visited<Vec<Hit>>],
) -> Vec<Option<Declared>> {
    let setters = standalone::Setters::of(workspace, files);
    standalone::packages(workspace, metadata)
        .into_iter()
        .enumerate()
        .map(|(index, package)| {
            package.map(|package| Declared {
                features: (!setters.sets_features(index)).then(|| feature_table(package)),
                libraries: crypto::libraries(package),
            })
        })
        .collect()
}

fn is_support_path(path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('/').collect();
    let file = parts.pop().unwrap_or("");
    parts.iter().any(|part| SUPPORT_FOLDERS.contains(part))
        || matches!(
            file,
            "tests.rs" | "test.rs" | "test_utils.rs" | "testing.rs"
        )
        || file.ends_with("_test.rs")
        || file.ends_with("_tests.rs")
}

/// The findings of the run.
#[derive(Default)]
struct Collected {
    keeps_accounts: bool,
    files: usize,
    omitted: usize,
    findings: Vec<Finding>,
    shared: Vec<shared::Finding>,
}

impl Collected {
    /// True when the hit is sure, also with the name of its file and the
    /// purpose of the workspace.
    fn is_high(&self, path: &str, hit: &Hit) -> bool {
        hit.candidate.high
            && match hit.candidate.rule {
                Rule::WeakCrypto => {
                    let (function, role) = (&hit.function, &hit.candidate.digest.role);
                    self.keeps_accounts
                        && !crypto::follows_a_format(path, function, role)
                        && (hit.candidate.digest.proof.is_account || names_the_hash(path, hit))
                }
                Rule::HardcodedSecret => !secrets::is_sample_name(path),
                _ => true,
            }
    }

    /// True when the names alone say that the hit is sure. This selects the call of
    /// a line and the id of its finding. Evidence from the use of a digest does not
    /// change them, so a baseline keeps its entries.
    fn is_named(&self, path: &str, hit: &Hit) -> bool {
        if hit.candidate.rule != Rule::WeakCrypto {
            return self.is_high(path, hit);
        }
        let digest = &hit.candidate.digest;
        self.keeps_accounts
            && digest.proof.is_named
            && crypto::stores_a_password(path, &hit.function, &digest.role)
    }

    /// True when a run without `--candidates` reports the named hit. The precision
    /// of a password hash that only its use shows has too few judged findings in
    /// `tests/corpus/security-precision.json`.
    fn is_default(&self, path: &str, hit: &Hit) -> bool {
        let rule = hit.candidate.rule;
        rule.on_by_default()
            && self.is_high(path, hit)
            && (rule != Rule::WeakCrypto
                || (hit.candidate.digest.proof.is_named_and_high && names_the_hash(path, hit)))
    }

    fn add(&mut self, path: &str, hits: &[Hit], candidates: bool, scope: &Scope) {
        if !scope.keeps(path) {
            return;
        }
        // Two calls on one line with one subject are one finding: the named one,
        // the sure one or the first.
        let groups = hits.chunk_by(|a, b| {
            a.place.0 == b.place.0
                && a.candidate.rule == b.candidate.rule
                && a.candidate.subject == b.candidate.subject
        });
        let (mut ids, mut use_ids) = (shared::Ids::default(), shared::Ids::default());
        for group in groups {
            let named = group.iter().find(|hit| self.is_named(path, hit));
            let Some(first) = named.or_else(|| group.first()) else {
                continue;
            };
            let default = named.filter(|hit| self.is_default(path, hit));
            let sure = default.or_else(|| group.iter().find(|hit| self.is_high(path, hit)));
            let hit = sure.unwrap_or(first);
            let rule = hit.candidate.rule;
            let shown = standalone::severity(scope, CHECK, rule.as_str(), (path, hit.place.0));
            let finding = finding_of(path, hit, sure.is_some(), shown.unwrap_or(Severity::Warn));
            let evidence = if named.is_some() { "high" } else { "low" };
            let by_name = ids.unique(shared_finding(&finding, first, evidence));
            // The use of its digest can select another call of the line. That call
            // has its own id and takes no number from the other findings.
            let shared = if hit.place == first.place {
                by_name
            } else {
                use_ids.unique(shared_finding(&finding, hit, "use"))
            };
            if shown.is_none() {
                continue;
            }
            if !candidates && default.is_none() {
                self.omitted += usize::from(scope.keeps_rule(&[rule.as_str()]));
                continue;
            }
            self.shared.push(shared);
            self.findings.push(finding);
        }
    }
}

/// True when a name says that the hit is a password hash, and its use does not
/// refute the name.
fn names_the_hash(path: &str, hit: &Hit) -> bool {
    let digest = &hit.candidate.digest;
    !digest.evidence.refuted
        && crypto::stores_a_password(
            path,
            &hit.function,
            crypto::own_role(&hit.function, &digest.role),
        )
}

fn finding_of(path: &str, hit: &Hit, high: bool, severity: Severity) -> Finding {
    let candidate = &hit.candidate;
    let (line, column) = hit.place;
    let step = |role, place: (u32, u32), label: String| TraceStep {
        role,
        path: path.to_owned(),
        line: place.0,
        column: place.1,
        label,
    };
    let trace = match (&candidate.origin, hit.source) {
        (Some(origin), Some(place)) => vec![
            step(
                "source",
                place,
                format!("The value comes from {}.", origin.what),
            ),
            step("sink", hit.place, candidate.message.clone()),
        ],
        _ => Vec::new(),
    };
    Finding {
        rule: candidate.rule.as_str(),
        cwe: candidate.rule.cwe(),
        severity,
        confidence: if high {
            Confidence::High
        } else {
            Confidence::Low
        },
        source_backed: !trace.is_empty(),
        path: path.to_owned(),
        line,
        column,
        message: candidate.message.clone(),
        trace,
        actions: vec![candidate.rule.action()],
    }
}

/// The finding with the id of `hit`.
fn shared_finding(finding: &Finding, hit: &Hit, evidence: &str) -> shared::Finding {
    shared::Finding::new(Draft {
        check: CHECK,
        rule: finding.rule,
        severity: finding.severity,
        message: format!("{} Verify this candidate.", finding.message),
        location: Location::at(finding.path.clone(), finding.line, finding.column),
        identity: &[&finding.path, &hit.item, &hit.candidate.subject, evidence],
        category: Category::Security,
        impact: match finding.confidence {
            Confidence::High => Impact::Critical,
            Confidence::Low => Impact::Major,
        },
    })
    .with_anchor(&[&hit.call])
    .with_related(
        finding
            .trace
            .iter()
            .filter(|step| step.role == "source")
            .map(|step| Location::at(step.path.clone(), step.line, step.column))
            .collect(),
    )
    .with_actions(shared_actions(&finding.actions))
}

/// The human report body without its gate block.
pub fn human_body(report: &Report<Summary, Finding>) -> String {
    let summary = &report.summary;
    let mut text = format!(
        "Security: {} {} read, {} {} to verify.\n",
        summary.files,
        plural(summary.files, "file", "files"),
        report.total_issues,
        plural(report.total_issues, "candidate", "candidates"),
    );
    for finding in &report.findings {
        let low = match finding.confidence {
            Confidence::High => "",
            Confidence::Low => " (low confidence)",
        };
        let _ = writeln!(
            text,
            "  {}: {}:{}:{} {}{low}",
            finding.rule,
            printable(&finding.path),
            finding.line,
            finding.column,
            printable(&finding.message),
        );
        for step in finding.trace.iter().filter(|step| step.role == "source") {
            let _ = writeln!(
                text,
                "    source: {}:{}:{} {}",
                printable(&step.path),
                step.line,
                step.column,
                printable(&step.label),
            );
        }
    }
    let omitted = summary.omitted_candidates;
    if omitted > 0 {
        let _ = writeln!(
            text,
            "{omitted} more {} not shown. Run with `--candidates` to see {}.",
            plural(omitted, "candidate is", "candidates are"),
            plural(omitted, "it", "them"),
        );
    }
    for file in &summary.skipped {
        let _ = writeln!(
            text,
            "  not read: {} ({})",
            printable(&file.path),
            printable(&file.reason)
        );
    }
    text
}

/// The SARIF rule descriptions.
pub fn sarif_rules() -> BTreeMap<String, String> {
    crate::workspace::text_map(&mut Rule::ALL.iter().map(|rule| {
        (
            rule.as_str().to_owned(),
            rule.sarif_description().to_owned(),
        )
    }))
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test fails loudly when it cannot read the ledger"
)]
mod tests {
    use super::*;

    /// The precision floor of a category in a run without `--candidates`.
    const FLOOR_PERCENT: u64 = 90;
    /// The smallest number of judged findings that shows a precision.
    const JUDGED: u64 = 10;

    #[test]
    fn each_default_category_has_the_precision_in_the_ledger() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/corpus/security-precision.json"
        );
        let text = std::fs::read_to_string(path).expect("read the ledger");
        let ledger: serde_json::Value = serde_json::from_str(&text).expect("the ledger is JSON");
        for rule in Rule::ALL {
            let row = &ledger["rules"][rule.as_str()];
            assert!(row.is_object(), "{} has no row", rule.as_str());
            let count = |key: &str| row[key].as_u64().expect("a count");
            let (real, judged) = (count("real"), count("real") + count("noise"));
            assert_eq!(judged + count("unsure"), count("findings"));
            let held_out = row["sample"]
                .as_str()
                .is_some_and(|id| ledger["samples"][id]["role"] == "held_out");
            let passes = held_out && judged >= JUDGED && real * 100 >= judged * FLOOR_PERCENT;
            assert_eq!(rule.on_by_default(), passes, "{}: {row:#}", rule.as_str());
        }
    }
}
