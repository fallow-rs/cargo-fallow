//! The `flags` command: the Cargo features and the environment toggles of the
//! workspace, and the flags that have no effect.
//!
//! The check runs only as its own command. It reads the `[features]` tables,
//! each `cfg` condition with a feature, and each read of an environment
//! variable with a literal name that the code uses as a switch.
//!
//! - `undeclared-flag`: a `cfg` names a feature that no package of the file
//!   declares, or no text of the repository names an environment toggle.
//! - `unused-flag`: a feature turns on nothing and no code checks it, or the
//!   code reads a toggle and drops the value.
//! - `always-on-flag`: each build of the workspace turns the feature on, or
//!   each build that reaches a guard meets it.
//! - `dead-flag-guard`: no build meets the guard.
//!
//! The syntax of a macro call does not show who compiles its tokens, so a
//! guard inside macro tokens gives credit to a feature and is never a finding.

mod repository;
pub mod retirement;
mod scan;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use cargo_metadata::{Metadata, Package};
use rustc_hash::FxHashSet;
use serde::Serialize;

use crate::console::{Progress, printable};
use crate::deps::features::feature_lines;
use crate::error::CliError;
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::flags::repository::{Mentions, Wanted};
use crate::flags::scan::{EnvRead, FileFlags, Guard};
use crate::report::RustGateName as Gate;
use crate::rules::RuleSurface;
use crate::scope::Scope;
use crate::section::Checked;
use crate::structure::cfg::{Condition, Features, Verdict, closure, feature_table, judge};
use crate::structure::report::{Action, Report, plural, shared_actions};
use crate::structure::source::Skipped;
use crate::structure::{standalone, visit};
use crate::workspace::Workspace;

/// The check name.
pub const CHECK: &str = "flags";

/// Arguments of `cargo fallow flags`.
#[derive(Debug, clap::Args)]
pub struct FlagsArgs {
    #[command(flatten)]
    pub rules: crate::structure::RuleFilterArgs,
    /// Attach a structured flag retirement plan grouped by flag and package.
    #[arg(long)]
    pub retirement: bool,
}

/// One rule of the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    /// The code uses a flag that nothing declares.
    Undeclared,
    /// A flag that changes nothing.
    Unused,
    /// A flag, or a guard, that is on in each build.
    AlwaysOn,
    /// A guard that no build meets.
    DeadGuard,
}

impl Rule {
    /// Each rule, in report order.
    pub const ALL: [Self; 4] = [
        Self::Undeclared,
        Self::Unused,
        Self::AlwaysOn,
        Self::DeadGuard,
    ];

    /// The kebab-case rule name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Undeclared => "undeclared-flag",
            Self::Unused => "unused-flag",
            Self::AlwaysOn => "always-on-flag",
            Self::DeadGuard => "dead-flag-guard",
        }
    }

    /// Short description for SARIF rule metadata.
    const fn sarif_description(self) -> &'static str {
        match self {
            Self::Undeclared => "The code checks a flag that nothing declares.",
            Self::Unused => "A flag changes nothing.",
            Self::AlwaysOn => "A flag is on in each build of the workspace.",
            Self::DeadGuard => "No build meets the condition of a flag guard.",
        }
    }
}

/// The kind of a flag.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "FlagKind")]
pub enum Kind {
    /// A feature of a `[features]` table.
    CargoFeature,
    /// An environment variable that the code uses as a switch.
    EnvironmentVariable,
}

impl Kind {
    /// The name in the JSON report.
    const fn as_str(self) -> &'static str {
        match self {
            Self::CargoFeature => "cargo_feature",
            Self::EnvironmentVariable => "environment_variable",
        }
    }
}

/// One flag of the workspace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[schemars(rename = "Flag")]
pub struct Entry {
    /// The name.
    pub flag_name: String,
    /// The kind.
    pub kind: Kind,
    /// The package that declares the feature, or `null` for an environment
    /// variable.
    pub package: Option<String>,
    /// The file of the declaration, or of the first read.
    pub path: String,
    /// The one-based line number.
    pub line: u32,
    /// The number of guards or reads in the source files.
    pub uses: usize,
}

/// One flag finding.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "FlagFinding")]
pub struct Finding {
    /// The rule.
    pub rule: &'static str,
    /// The name of the flag.
    pub flag_name: String,
    /// The kind of the flag.
    pub kind: Kind,
    /// The severity of the rule.
    pub severity: Severity,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The one-based line number.
    pub line: u32,
    /// The one-based column number.
    pub column: u32,
    /// What is wrong.
    pub message: String,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// The summary of a `flags` run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "FlagSummary")]
pub struct Summary {
    /// The number of flags.
    pub total_flags: usize,
    /// The number of Cargo features.
    pub cargo_features: usize,
    /// The number of environment toggles.
    pub environment_variables: usize,
    /// The flags, sorted by name.
    pub flags: Vec<Entry>,
    /// The files that the check could not read. A run with such a file reports
    /// no unused feature.
    pub skipped: Vec<Skipped>,
    /// Structured retirement plan when `--retirement` is passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retirement: Option<retirement::FlagRetirementPlan>,
}

/// Runs `flags` and gives its report, with the scope for the policy pass.
pub fn run(
    options: &standalone::Options,
    include_retirement: bool,
) -> Result<(Scope, Checked<Report<Summary, Finding>>), CliError> {
    let progress = Progress::new(options.quiet);
    let (workspace, metadata, scope) = options.load(RuleSurface::Flags, progress)?;
    let phase = progress.phase("Reading the source files");
    let files = visit::files(&workspace, scan::scan);
    drop(phase);
    // A comment or a baseline entry of a file that the check could not read
    // matches nothing, so the run cannot call it stale.
    let scope = scope.narrowed(!files.skipped.is_empty());
    let parse_gate = options.parse_gate(&workspace, &files, &scope);
    let packages = packages(&workspace, &metadata, &files.files);
    let used = Used::of(&files.files);
    let phase = progress.phase("Reading the texts of the repository");
    let mentions = repository::scan(
        workspace.root.as_std_path(),
        &wanted(&workspace, &packages, &files.files, &used),
    );
    drop(phase);
    let mut check = Check {
        scope: &scope,
        packages: &packages,
        used: &used,
        mentions: &mentions,
        rows: Vec::new(),
    };
    for file in &files.files {
        if let Some(flags) = file.value()
            && !file.generated
        {
            check.guards(file, &flags.guards);
            check.reads(file, &flags.reads);
        }
    }
    check.features(files.skipped.is_empty());
    let flags = inventory(&packages, &files.files, &used, &scope);
    let features = flags
        .iter()
        .filter(|flag| flag.kind == Kind::CargoFeature)
        .count();
    let summary = Summary {
        total_flags: flags.len(),
        cargo_features: features,
        environment_variables: flags.len() - features,
        flags,
        skipped: files.skipped,
        retirement: None,
    };
    let (findings, shared) = check.finish();
    let mut document = Report::new(CHECK, summary, findings);
    document.gate_outcomes = parse_gate;
    let mut checked = standalone::checked(
        document,
        shared,
        Gate::FlagFindings,
        &scope,
        options.gate_policy,
    );
    if include_retirement {
        checked.report.summary.retirement = Some(retirement::build(
            &checked.report.findings,
            &packages,
            &files.files,
            &used,
        ));
    }
    Ok((scope, checked))
}

/// The features of one member.
struct Declared<'a> {
    package: &'a Package,
    /// The `[features]` table with the features that Cargo turns on.
    table: Features,
    manifest: String,
    /// The lines of the manifest.
    text: Vec<String>,
    /// The line of each feature in the manifest. An optional dependency has a
    /// feature with no line of its own.
    lines: BTreeMap<String, u32>,
    /// The features that another feature or a target names.
    named: BTreeSet<&'a str>,
    /// True when a build script or the Cargo configuration can set a feature.
    /// Cargo then does not turn on the features that it implies.
    sets_features: bool,
    /// True when a build script sets a `cfg` whose name is not in its text.
    declares_all: bool,
    /// The texts that declare a value of `cfg(feature)` outside `[features]`:
    /// the `check-cfg` lists, the Cargo configuration and the texts of the
    /// build scripts.
    extra: Vec<String>,
}

impl Declared<'_> {
    fn declares(&self, name: &str) -> bool {
        self.declares_all
            || self.package.features.contains_key(name)
            || self.extra.iter().any(|text| {
                (text.contains("feature") && text.contains("any()"))
                    || text.contains(&format!("\"{name}\""))
                    || text.contains(&format!("\\\"{name}\\\""))
            })
    }
}

/// The features of the members, in the order of `Workspace::members`.
fn packages<'a>(
    workspace: &Workspace,
    metadata: &'a Metadata,
    files: &[visit::Visited<FileFlags>],
) -> Vec<Option<Declared<'a>>> {
    let root = workspace.root.as_std_path();
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let root_manifest = read(root.join("Cargo.toml"));
    let mut shared = check_cfg(&root_manifest);
    let setters = standalone::Setters::of(workspace, files);
    shared.extend(setters.configs.iter().cloned());
    for file in files {
        shared.extend(file.cargo_cfgs().iter().cloned());
    }
    let shared: Vec<String> = shared
        .into_iter()
        .filter(|text| text.contains("feature"))
        .collect();
    workspace
        .members
        .iter()
        .enumerate()
        .zip(standalone::packages(workspace, metadata))
        .map(|((index, member), package)| {
            let package = package?;
            let text = read(package.manifest_path.clone().into_std_path_buf());
            let mut extra = check_cfg(&text);
            extra.extend(shared.iter().cloned());
            Some(Declared {
                named: named_features(package),
                table: feature_table(package),
                sets_features: setters.sets_features(index),
                declares_all: setters.unknown.contains(&index),
                lines: feature_lines(&text),
                manifest: member.manifest_path.clone(),
                package,
                text: text.lines().map(str::to_owned).collect(),
                extra,
            })
        })
        .collect()
}

/// The features that another feature or a target of the package names.
fn named_features(package: &Package) -> BTreeSet<&str> {
    let required = package
        .targets
        .iter()
        .flat_map(|target| &target.required_features);
    package
        .features
        .values()
        .flatten()
        .chain(required)
        .map(String::as_str)
        .collect()
}

/// The entries of the `check-cfg` lists of a manifest.
fn check_cfg(manifest: &str) -> Vec<String> {
    let Ok(document) = toml_edit::Document::parse(manifest) else {
        return Vec::new();
    };
    let lists = [
        document.get("lints"),
        document
            .get("workspace")
            .and_then(|workspace| workspace.get("lints")),
    ];
    lists
        .into_iter()
        .flatten()
        .filter_map(|lints| {
            lints
                .get("rust")?
                .get("unexpected_cfgs")?
                .get("check-cfg")?
                .as_array()
        })
        .flat_map(|list| list.iter())
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect()
}

/// The names that the source files use.
#[derive(Default)]
struct Used {
    /// The string literals that can name a feature, and the texts in quotes
    /// inside them.
    strings: FxHashSet<String>,
    /// The names of the `CARGO_FEATURE_` variables in the literals.
    variables: FxHashSet<String>,
    /// True when a file builds a `CARGO_FEATURE_` name at run time.
    reads_each_feature: bool,
    /// The number of guards with each feature in each member, by index.
    guards: BTreeMap<(usize, String), usize>,
    /// The number of reads of each environment name.
    reads: BTreeMap<String, usize>,
    /// The number of reads whose source has the name with no escape.
    plain: BTreeMap<String, usize>,
    /// The macros that the workspace defines. A call of such a macro is no
    /// guard and no read.
    macros: FxHashSet<String>,
}

impl Used {
    fn of(files: &[visit::Visited<FileFlags>]) -> Self {
        let mut used = Self::default();
        let files = || files.iter().filter_map(|file| Some((file, file.value()?)));
        for (_, flags) in files() {
            used.macros.extend(flags.macros.iter().cloned());
        }
        for (file, flags) in files() {
            used.add_file(&file.members, flags);
        }
        used
    }

    fn add_file(&mut self, members: &[usize], flags: &FileFlags) {
        for text in &flags.strings {
            self.add_text(text);
        }
        // One attribute can name a feature in two conditions.
        let seen: BTreeSet<((u32, u32), &str)> = self
            .known(&flags.guards, |guard| guard.by_macro)
            .into_iter()
            .flat_map(|guard| {
                guard
                    .own
                    .features()
                    .into_iter()
                    .map(|name| (guard.place, name))
            })
            .collect();
        for (_, name) in seen {
            for &member in members {
                *self.guards.entry((member, name.to_owned())).or_default() += 1;
            }
        }
        for read in self.known(&flags.reads, |read| read.by_macro) {
            *self.reads.entry(read.name.clone()).or_default() += 1;
            *self.plain.entry(read.name.clone()).or_default() += usize::from(read.is_plain);
        }
    }

    /// The rows that no macro of the workspace gives.
    fn known<'a, T>(&self, rows: &'a [T], by: fn(&T) -> Option<&'static str>) -> Vec<&'a T> {
        rows.iter()
            .filter(|row| by(row).is_none_or(|name| !self.macros.contains(name)))
            .collect()
    }

    fn add_text(&mut self, text: &str) {
        for rest in text.split("CARGO_FEATURE").skip(1) {
            let name: String = rest
                .strip_prefix('_')
                .unwrap_or_default()
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '+' | '.'))
                .collect();
            if name.is_empty() {
                self.reads_each_feature = true;
            } else {
                self.variables.insert(name);
            }
        }
        if text.contains('"') {
            self.strings.extend(text.split('"').map(str::to_owned));
        }
        self.strings.insert(text.to_owned());
    }

    /// True when a source file names the feature.
    fn names(&self, feature: &str) -> bool {
        self.reads_each_feature
            || self.strings.contains(feature)
            || self
                .variables
                .contains(&feature.to_uppercase().replace('-', "_"))
    }
}

fn wanted<'a>(
    workspace: &Workspace,
    packages: &'a [Option<Declared<'a>>],
    files: &[visit::Visited<FileFlags>],
    used: &'a Used,
) -> Wanted<'a> {
    let root = workspace.root.as_std_path();
    Wanted {
        words: used.reads.keys().map(String::as_str).collect(),
        quoted: packages
            .iter()
            .flatten()
            .flat_map(|declared| declared.package.features.keys().map(String::as_str))
            .collect(),
        compiled: files.iter().map(|file| root.join(&file.path)).collect(),
        members: workspace
            .members
            .iter()
            .map(|member| root.join(&member.manifest_path))
            .collect(),
    }
}

/// The findings of one run.
struct Check<'a> {
    scope: &'a Scope,
    packages: &'a [Option<Declared<'a>>],
    used: &'a Used,
    mentions: &'a Mentions,
    rows: Vec<Row>,
}

/// The place and the name of a finding.
struct Subject<'a> {
    name: &'a str,
    kind: Kind,
    path: &'a str,
    place: (u32, u32),
    /// The item and the text of the flag, for the id of the finding.
    item: &'a str,
}

/// A finding with the item around it. A finding that a comment or a rule level
/// hides stays in the list until each finding has its id, so the id of a
/// finding does not depend on the others that show.
struct Row {
    finding: Finding,
    item: String,
    is_hidden: bool,
}

impl<'a> Check<'a> {
    fn push(&mut self, rule: Rule, subject: &Subject<'_>, message: String, action: Action) {
        let line = subject.place.0;
        if !self.scope.keeps(subject.path) {
            return;
        }
        let shown = standalone::severity(self.scope, CHECK, rule.as_str(), (subject.path, line));
        self.rows.push(Row {
            item: subject.item.to_owned(),
            is_hidden: shown.is_none(),
            finding: Finding {
                rule: rule.as_str(),
                flag_name: subject.name.to_owned(),
                kind: subject.kind,
                severity: shown.unwrap_or(Severity::Warn),
                path: subject.path.to_owned(),
                line,
                column: subject.place.1,
                message,
                actions: vec![action],
            },
        });
    }

    /// The packages that compile a file.
    fn owners(&self, members: &[usize]) -> Vec<&'a Declared<'a>> {
        let packages = self.packages;
        members
            .iter()
            .filter_map(|&index| packages.get(index)?.as_ref())
            .collect()
    }

    /// Judges the guards of one file.
    fn guards(&mut self, file: &visit::Visited<FileFlags>, guards: &[Guard]) {
        let path = file.path.as_str();
        let owners = self.owners(&file.members);
        let table = self.shared_features(&owners);
        for guard in self.used.known(guards, |guard| guard.by_macro) {
            let features = guard.own.features();
            for (at, &name) in features.iter().enumerate() {
                let new = !features[..at].contains(&name);
                let declared = owners.iter().any(|owner| owner.declares(name))
                    || self.mentions.set_features.contains(name);
                if new && !owners.is_empty() && !declared {
                    self.undeclared_feature(path, guard, name);
                }
            }
            if guard.names_only {
                continue;
            }
            let Some(&name) = features.first() else {
                continue;
            };
            let subject = Subject {
                name,
                kind: Kind::CargoFeature,
                path,
                place: guard.place,
                item: &guard.item,
            };
            match judge(&all_around(file, &guard.around), &guard.own, table) {
                Verdict::Dead => self.push(
                    Rule::DeadGuard,
                    &subject,
                    format!("No build meets this condition on the feature `{name}`."),
                    Action::manual(
                        "remove-dead-code",
                        "Remove the code behind the guard, or correct the condition",
                    ),
                ),
                Verdict::Always if !guard.is_applied => self.push(
                    Rule::AlwaysOn,
                    &subject,
                    format!(
                        "Each build that reaches this condition on the feature `{name}` meets it."
                    ),
                    Action::manual("remove-guard", "Remove the condition and keep the code"),
                ),
                _ => {}
            }
        }
    }

    fn undeclared_feature(&mut self, path: &str, guard: &Guard, name: &str) {
        self.push(
            Rule::Undeclared,
            &Subject {
                name,
                kind: Kind::CargoFeature,
                path,
                place: guard.place,
                item: &guard.item,
            },
            format!("No `[features]` table of the package declares `{name}`."),
            Action::manual(
                "declare-feature",
                "Add the feature to `[features]`, or correct the name",
            ),
        );
    }

    /// Judges the environment toggles of one file.
    fn reads(&mut self, file: &visit::Visited<FileFlags>, reads: &[EnvRead]) {
        let path = file.path.as_str();
        let table = self.shared_features(&self.owners(&file.members));
        let mut reads = self.used.known(reads, |read| read.by_macro);
        reads.retain(|read| is_toggle(read));
        for read in reads {
            let name = read.name.as_str();
            let subject = Subject {
                name,
                kind: Kind::EnvironmentVariable,
                path,
                place: read.place,
                item: &read.item,
            };
            let on = Condition::Constant(true);
            if judge(&all_around(file, &read.around), &on, table) == Verdict::Unreached {
                self.push(
                    Rule::DeadGuard,
                    &subject,
                    message(DEAD_READ, name),
                    Action::manual(
                        "remove-dead-code",
                        "Remove the read, or correct the condition",
                    ),
                );
                continue;
            }
            if read.is_discarded {
                self.push(
                    Rule::Unused,
                    &subject,
                    message(DROPPED_READ, name),
                    Action::manual("remove-read", "Remove the read, or use the value"),
                );
                continue;
            }
            let reads = self.used.plain.get(name).copied().unwrap_or_default();
            let texts = self.mentions.words.get(name).copied().unwrap_or_default();
            if texts <= reads && self.is_own(name) {
                self.push(
                    Rule::Undeclared,
                    &subject,
                    message(UNNAMED_TOGGLE, name),
                    Action::manual(
                        "document-toggle",
                        "Describe the variable in the documentation, or remove the switch",
                    ),
                );
            }
        }
    }

    /// True for a variable that this workspace defines: its name starts with
    /// the name of a member, or it says that it is a toggle.
    fn is_own(&self, name: &str) -> bool {
        let own = self.packages.iter().flatten().any(|declared| {
            let package = declared.package.name.to_uppercase().replace('-', "_");
            name.starts_with(&format!("{package}_"))
        });
        own || (has_toggle_word(name)
            && !EXTERNAL_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix)))
    }

    /// True when a finding of the rule can show in this run.
    fn looks_for(&self, rule: Rule) -> bool {
        self.scope.keeps_rule(&[rule.as_str()]) || self.scope.judges_only_suppressions()
    }

    /// The features that turn on each other for a file. Two packages can turn
    /// on different features for one file, so only one owner gives a table.
    fn shared_features(&self, owners: &[&'a Declared<'a>]) -> Option<&'a Features> {
        match owners {
            [one] if !one.sets_features && self.mentions.set_features.is_empty() => {
                Some(&one.table)
            }
            _ => None,
        }
    }

    /// Judges the features of each member.
    fn features(&mut self, complete: bool) {
        let packages = self.packages;
        let judges_unused = complete && self.looks_for(Rule::Unused);
        let judges_always = !self.mentions.no_default_features && self.looks_for(Rule::AlwaysOn);
        for (index, declared) in packages.iter().enumerate() {
            let Some(declared) = declared else {
                continue;
            };
            let always = if judges_always {
                always_on(declared, packages)
            } else {
                BTreeSet::new()
            };
            let guards: BTreeSet<&str> = always
                .iter()
                .filter(|name| self.used.guards.contains_key(&(index, (*name).clone())))
                .map(String::as_str)
                .collect();
            self.member_features(declared, judges_unused, &guards);
        }
    }

    /// Judges the features of one member. `always` has the features that each
    /// build turns on and that a guard checks.
    fn member_features(
        &mut self,
        declared: &Declared<'_>,
        judges_unused: bool,
        always: &BTreeSet<&str>,
    ) {
        for (name, &line) in declared.lines.iter().filter(|(name, _)| *name != "default") {
            if judges_unused && self.is_unused(declared, name, line) {
                self.unused_feature(&declared.manifest, line, name);
            } else if always.contains(name.as_str()) {
                self.always_on_feature(&declared.manifest, line, name);
            }
        }
    }

    /// True for a feature that turns on nothing, that nothing names and that no
    /// comment keeps.
    fn is_unused(&self, declared: &Declared<'_>, name: &str, line: u32) -> bool {
        declared
            .package
            .features
            .get(name)
            .is_some_and(Vec::is_empty)
            && !declared.named.contains(name)
            && !self.used.names(name)
            && !self.mentions.quoted.contains(name)
            && !is_kept(&declared.text, line)
    }

    fn unused_feature(&mut self, manifest: &str, line: u32, name: &str) {
        self.push(
            Rule::Unused,
            &Subject {
                name,
                kind: Kind::CargoFeature,
                path: manifest,
                place: (line, 1),
                item: "",
            },
            format!("The feature `{name}` turns on nothing, and no code checks it."),
            Action::manual("remove-feature", "Remove the feature"),
        );
    }

    fn always_on_feature(&mut self, manifest: &str, line: u32, name: &str) {
        self.push(
            Rule::AlwaysOn,
            &Subject {
                name,
                kind: Kind::CargoFeature,
                path: manifest,
                place: (line, 1),
                item: "",
            },
            format!("Each package of the workspace builds with the feature `{name}`."),
            Action::manual(
                "remove-feature",
                "Remove the feature and keep the code that it guards",
            ),
        );
    }

    /// The findings in report order, in both shapes.
    fn finish(mut self) -> (Vec<Finding>, Vec<shared::Finding>) {
        self.rows.sort_by(|a, b| order(a).cmp(&order(b)));
        // One attribute can name a feature in two conditions.
        self.rows.dedup_by(|a, b| order(a) == order(b));
        let mut ids = shared::Ids::default();
        let mut findings = Vec::new();
        let mut shared = Vec::new();
        for row in self.rows {
            let finding = ids.unique(shared_finding(&row.finding, &row.item));
            if !row.is_hidden {
                shared.push(finding);
                findings.push(row.finding);
            }
        }
        (findings, shared)
    }
}

/// The conditions around a place, with those of the module declarations on the
/// way to its file.
fn all_around(file: &visit::Visited<FileFlags>, around: &[Condition]) -> Vec<Condition> {
    std::iter::once(&file.around)
        .chain(around)
        .cloned()
        .collect()
}

/// The report order of a finding, which is also what tells two findings apart.
fn order(row: &Row) -> (&str, u32, u32, &str, &str) {
    let finding = &row.finding;
    (
        &finding.path,
        finding.line,
        finding.column,
        finding.rule,
        &finding.flag_name,
    )
}

fn shared_finding(finding: &Finding, item: &str) -> shared::Finding {
    shared::Finding::new(Draft {
        check: CHECK,
        rule: finding.rule,
        severity: finding.severity,
        message: finding.message.clone(),
        location: Location::at(finding.path.clone(), finding.line, finding.column),
        identity: &[
            &finding.path,
            finding.kind.as_str(),
            &finding.flag_name,
            item,
        ],
        category: Category::Clarity,
        impact: Impact::Minor,
    })
    .with_actions(shared_actions(&finding.actions))
}

/// The text before and after the name of a toggle in a message. A saved report
/// has these messages, and they do not document the toggle.
type Message = (&'static str, &'static str);
const DEAD_READ: Message = ("No build compiles this read of `", "`.");
const DROPPED_READ: Message = ("The code reads `", "` and drops the value.");
const UNNAMED_TOGGLE: Message = ("No other text of the repository names the toggle `", "`.");

fn message((before, after): Message, name: &str) -> String {
    format!("{before}{name}{after}")
}

/// The starts of the names that other programs define.
const EXTERNAL_PREFIXES: [&str; 26] = [
    "CARGO",
    "RUST",
    "CI",
    "GITHUB_",
    "GITLAB_",
    "RUNNER_",
    "XDG_",
    "LC_",
    "SSH_",
    "WAYLAND_",
    "DOCKER_",
    "NO_COLOR",
    "CLICOLOR",
    "FORCE_COLOR",
    "TERM",
    "COLORTERM",
    "WSL",
    "NIX_",
    "VSCODE_",
    "AWS_",
    "GIT_",
    "MSYS",
    "TMUX",
    "KUBERNETES_",
    "BUILDKITE",
    "DEBIAN_",
];

/// True when a word of the name says that the variable is a switch.
fn has_toggle_word(name: &str) -> bool {
    name.split('_').any(|word| {
        matches!(
            word,
            "ENABLE" | "ENABLED" | "DISABLE" | "DISABLED" | "FEATURE" | "FLAG" | "EXPERIMENTAL"
        )
    })
}

fn is_toggle(read: &EnvRead) -> bool {
    read.is_switch || has_toggle_word(&read.name)
}

/// True when a comment on the feature, or on the line above it, says that the
/// feature stays for older users.
fn is_kept(manifest: &[String], line: u32) -> bool {
    let line = usize::try_from(line).unwrap_or(1);
    manifest
        .iter()
        .skip(line.saturating_sub(2))
        .take(2)
        .filter_map(|text| text.split_once('#'))
        .any(|(_, comment)| {
            let comment = comment.to_lowercase();
            [
                "deprecated",
                "no-op",
                "noop",
                "compat",
                "legacy",
                "no longer",
                "reserved",
                "nothing",
            ]
            .iter()
            .any(|word| comment.contains(word))
        })
}

/// The features that each package of the workspace turns on. The result is
/// empty for a package that a registry can publish, and for a package that no
/// other member uses: a person can build it with any features.
fn always_on(declared: &Declared<'_>, packages: &[Option<Declared<'_>>]) -> BTreeSet<String> {
    let package = declared.package;
    if crate::workspace::is_published(package) {
        return BTreeSet::new();
    }
    let folder = package.manifest_path.parent();
    let entries: Vec<_> = packages
        .iter()
        .flatten()
        .flat_map(|other| &other.package.dependencies)
        .filter(|entry| entry.path.as_deref() == folder && entry.path.is_some())
        .collect();
    if entries.is_empty() {
        return BTreeSet::new();
    }
    let mut on = closure(&declared.table, ["default"]);
    for entry in entries {
        let default = entry.uses_default_features.then_some("default");
        let names = entry.features.iter().map(String::as_str).chain(default);
        let enabled = closure(&declared.table, names);
        on.retain(|name| enabled.contains(name));
    }
    on
}

/// The features and the environment toggles, sorted by name.
fn inventory(
    packages: &[Option<Declared<'_>>],
    files: &[visit::Visited<FileFlags>],
    used: &Used,
    scope: &Scope,
) -> Vec<Entry> {
    let mut flags = Vec::new();
    for (index, declared) in packages.iter().enumerate() {
        let Some(declared) = declared.as_ref().filter(|row| scope.keeps(&row.manifest)) else {
            continue;
        };
        for name in declared.package.features.keys() {
            if let Some(line) = declared.lines.get(name).filter(|_| name != "default") {
                flags.push(Entry {
                    flag_name: name.clone(),
                    kind: Kind::CargoFeature,
                    package: Some(declared.package.name.to_string()),
                    path: declared.manifest.clone(),
                    line: *line,
                    uses: used
                        .guards
                        .get(&(index, name.clone()))
                        .copied()
                        .unwrap_or_default(),
                });
            }
        }
    }
    let mut seen = BTreeSet::new();
    for file in files.iter().filter(|file| scope.keeps(&file.path)) {
        let reads = file.value().map_or(&[][..], |flags| flags.reads.as_slice());
        let reads = used.known(reads, |read| read.by_macro);
        for read in reads.into_iter().filter(|read| is_toggle(read)) {
            if seen.insert(read.name.as_str()) {
                flags.push(Entry {
                    flag_name: read.name.clone(),
                    kind: Kind::EnvironmentVariable,
                    package: None,
                    path: file.path.clone(),
                    line: read.place.0,
                    uses: used.reads.get(&read.name).copied().unwrap_or_default(),
                });
            }
        }
    }
    flags.sort();
    flags
}

/// The human report body without its gate block.
pub fn human_body(report: &Report<Summary, Finding>) -> String {
    let summary = &report.summary;
    let mut text = format!(
        "Flags: {} Cargo {}, {} environment {}, {} {}.\n",
        summary.cargo_features,
        plural(summary.cargo_features, "feature", "features"),
        summary.environment_variables,
        plural(summary.environment_variables, "toggle", "toggles"),
        report.total_issues,
        plural(report.total_issues, "finding", "findings"),
    );
    for finding in &report.findings {
        let _ = writeln!(
            text,
            "  {}: {}:{}:{} {}",
            finding.rule,
            printable(&finding.path),
            finding.line,
            finding.column,
            printable(&finding.message),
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
    if let Some(plan) = &summary.retirement {
        text.push_str(&retirement::human_section(plan));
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
