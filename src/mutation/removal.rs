//! The removal loop: compile, remove the mutants that break the build, repeat.
//!
//! A compiler error span selects a mutant through the regions of the generated
//! file. The loop checks the spans in separate builds when another switch can
//! cause the error. If no span identifies the cause, the loop uses bisection.
//! It compiles a prefix of the possible mutants and halves the range until one mutant
//! stays. When each error is inside a function, one build does a step of the
//! bisection in each of these functions. Else, the bisection goes over all mutants.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::mutation::files::{CrateFile, normalize};
use crate::mutation::schema::{Mode, Owner, PROBE_PREFIX, Rendered, render};
use crate::mutation::sites::{Site, function_ranges};

/// The maximum number of full builds in one removal loop.
pub const MAX_ROUNDS: u32 = 15;

/// The maximum number of builds of both types in one removal loop. A search over 32
/// mutants takes 5 builds, so this is enough for a search in 13 of the full rounds.
const MAX_TOTAL_ROUNDS: u32 = 80;

/// The maximum number of candidates that one search confirms.
const MAX_CONFIRMED: usize = 8;

/// One compiler error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompilerError {
    /// The error code, for example `E0308`.
    pub code: Option<String>,
    /// The first line of the message.
    pub message: String,
    /// For each primary span, the span and then its macro call sites.
    pub spans: Vec<Vec<SpanAt>>,
    /// The target of the build. `None` when the command stopped at this error, so it
    /// did not show the other builds of the target.
    pub target: Option<Target>,
}

/// A cargo target of the package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Target {
    pub kind: Vec<String>,
    pub name: String,
}

/// A byte range in one file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SpanAt {
    /// The file, as rustc writes it.
    pub file: String,
    /// The first byte.
    pub start: usize,
    /// The byte after the last byte.
    pub end: usize,
}

/// The result of one build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Build {
    /// True when cargo reports success.
    pub success: bool,
    /// The compiler errors.
    pub errors: Vec<CompilerError>,
    /// The number of builds of each target that passed.
    pub built: BTreeMap<Target, usize>,
}

#[derive(Deserialize)]
struct CargoLine {
    reason: String,
    target: Option<Target>,
    message: Option<RustcMessage>,
    success: Option<bool>,
}

#[derive(Deserialize)]
struct RustcMessage {
    level: String,
    message: String,
    code: Option<RustcCode>,
    spans: Vec<RustcSpan>,
}

#[derive(Deserialize)]
struct RustcCode {
    code: String,
}

#[derive(Clone, Deserialize)]
struct RustcSpan {
    file_name: String,
    byte_start: usize,
    byte_end: usize,
    is_primary: bool,
    expansion: Option<Box<RustcExpansion>>,
}

#[derive(Clone, Deserialize)]
struct RustcExpansion {
    span: RustcSpan,
}

/// Reads the output of `cargo --message-format=json`. A line that is not JSON
/// or that has another shape does not count.
pub fn parse_build(stdout: &str) -> Build {
    let mut build = Build::default();
    for line in stdout.lines() {
        let Ok(parsed) = serde_json::from_str::<CargoLine>(line) else {
            continue;
        };
        match (parsed.reason.as_str(), parsed.message) {
            ("compiler-message", Some(message)) if is_error(&message) => {
                build.errors.push(CompilerError {
                    target: parsed.target,
                    ..convert(message)
                });
            }
            ("compiler-artifact", _) => {
                if let Some(target) = parsed.target {
                    *build.built.entry(target).or_default() += 1;
                }
            }
            ("build-finished", _) => build.success = parsed.success.unwrap_or(false),
            _ => {}
        }
    }
    build
}

/// True for an error with content. The closing summary line has no span and
/// no code, and cargo repeats it for each target.
fn is_error(message: &RustcMessage) -> bool {
    let error = matches!(
        message.level.as_str(),
        "error" | "error: internal compiler error"
    );
    error && !message.message.starts_with("aborting due to")
}

fn convert(message: RustcMessage) -> CompilerError {
    let spans = message
        .spans
        .iter()
        .filter(|span| span.is_primary)
        .map(span_chain)
        .collect();
    CompilerError {
        code: message.code.map(|code| code.code),
        message: message
            .message
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned(),
        spans,
        target: None,
    }
}

fn span_chain(span: &RustcSpan) -> Vec<SpanAt> {
    let mut chain = Vec::new();
    let mut current = Some(span);
    while let Some(step) = current {
        chain.push(SpanAt {
            file: step.file_name.clone(),
            start: step.byte_start,
            end: step.byte_end,
        });
        current = step.expansion.as_deref().map(|expansion| &expansion.span);
    }
    chain
}

/// The way that the loop found a broken mutant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// An error span is inside the mutant arm.
    Arm,
    /// An error span is inside the switch, outside each mutant arm.
    Site,
    /// No error span selects a mutant, so a bisection found it.
    Bisection,
}

/// One removed mutant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The mutant.
    pub id: u64,
    /// The compile round that removed it.
    pub round: u32,
    /// How the loop found it.
    pub how: Via,
    /// The compiler error code.
    pub code: Option<String>,
    /// The compiler message.
    pub message: String,
}

/// A record of one compile round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RoundRecord {
    /// The round number, from 1.
    pub round: u32,
    /// `full` or `bisection`.
    pub phase: &'static str,
    /// The number of mutants in this build.
    pub mutants: usize,
    /// The number of compiler errors.
    pub errors: usize,
    /// True when the build passed.
    pub success: bool,
}

/// The result of the loop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopResult {
    /// The compile rounds until the schema compiled, or `None` when it never
    /// compiled.
    pub rounds: Option<u32>,
    /// The mutants in the final schema. When the schema never compiled, the
    /// mutants that the loop did not remove.
    pub kept: BTreeSet<u64>,
    /// The removed mutants, in order.
    pub removed: Vec<Removal>,
    /// One record for each round.
    pub log: Vec<RoundRecord>,
    /// The errors of the last failed round.
    pub last_errors: Vec<CompilerError>,
}

/// Renders all files for one set of enabled mutants.
pub fn render_all(files: &[CrateFile], enabled: &BTreeSet<u64>, mode: Mode) -> Vec<Rendered> {
    render_files(files, enabled, !enabled.is_empty(), mode)
}

/// Renders all files. `helper` adds the helper module to each crate root.
fn render_files(
    files: &[CrateFile],
    enabled: &BTreeSet<u64>,
    helper: bool,
    mode: Mode,
) -> Vec<Rendered> {
    files
        .iter()
        .map(|file| {
            let is_root = file.is_root && helper;
            render(
                &file.original,
                &file.found.sites,
                enabled,
                is_root,
                mode,
                file.edition,
            )
        })
        .collect()
}

/// The mutants that a build of a [`Mode::Probe`] schema reports.
pub fn probed_mutants(build: &Build) -> BTreeSet<u64> {
    build
        .errors
        .iter()
        .filter_map(|error| {
            let (_, tail) = error.message.split_once(PROBE_PREFIX)?;
            let digits = tail.split(|c: char| !c.is_ascii_hexdigit()).next()?;
            u64::from_str_radix(digits, 16).ok()
        })
        .collect()
}

/// The mutants of all schema sites, in the order of the source.
pub fn site_mutants(files: &[CrateFile]) -> impl Iterator<Item = u64> {
    files
        .iter()
        .flat_map(|file| &file.found.sites)
        .filter(|site| site.form.in_schema())
        .flat_map(|site| &site.mutants)
        .map(|mutant| mutant.id)
}

/// Runs the loop from the mutants in `start`. `build` writes the rendered files and
/// compiles them.
pub fn run_loop<B>(
    files: &[CrateFile],
    start: BTreeSet<u64>,
    mut build: B,
) -> io::Result<LoopResult>
where
    B: FnMut(&[Rendered]) -> io::Result<Build>,
{
    let order: Vec<u64> = site_mutants(files).collect();
    let mut state = LoopState {
        files,
        build: &mut build,
        result: LoopResult {
            kept: start,
            ..LoopResult::default()
        },
        round: 0,
        compiled: BTreeSet::new(),
        aside: BTreeSet::new(),
        last_cause: None,
        by_function: true,
        helper_checked: false,
        functions: BTreeMap::new(),
    };
    state.run(&order)?;
    Ok(state.result)
}

struct LoopState<'a, B> {
    files: &'a [CrateFile],
    build: &'a mut B,
    result: LoopResult,
    round: u32,
    /// The last set that compiled in a search and still has the same mutants.
    compiled: BTreeSet<u64>,
    /// The mutants that an error span of a trial selected. See [`Self::bisect`].
    aside: BTreeSet<u64>,
    /// The mutant that the last search over all mutants found, and true when it was
    /// the first suspect.
    last_cause: Option<(u64, bool)>,
    /// False after a search in the functions of the errors gave no proof, or after a
    /// function had an error with its cause in another function.
    by_function: bool,
    /// True when the helper module compiled with no mutant.
    helper_checked: bool,
    /// The functions of each file that an error pointed at.
    functions: BTreeMap<usize, Vec<Range<usize>>>,
}

/// The index of a file and the original range of a function in it.
type Function = (usize, Range<usize>);

/// A set of mutants that does not compile.
struct Failing {
    enabled: BTreeSet<u64>,
    /// The first error of its build.
    error: CompilerError,
}

/// The mutants of one function that can be the cause of an error in it.
struct Suspects {
    function: Function,
    /// The mutants, in the order of the source.
    ids: Vec<u64>,
    /// The length of the largest prefix that gave no error.
    low: usize,
    /// The length of the smallest prefix that gave an error.
    high: usize,
    /// The error of the smallest prefix that gave an error.
    error: CompilerError,
    /// The error of the last build in this function.
    failed: Option<CompilerError>,
}

impl Suspects {
    /// The length of the next prefix. It is `low` when the search is complete.
    fn middle(&self) -> usize {
        self.low + (self.high - self.low) / 2
    }

    /// Reads the result of the build with the prefix of length [`Self::middle`].
    fn halve(&mut self) {
        let middle = self.middle();
        match self.failed.take() {
            Some(error) => (self.high, self.error) = (middle, error),
            None => self.low = middle,
        }
    }
}

/// The next action after one build of a search in functions.
enum Step {
    /// Each group can read the result of the build.
    Read,
    /// The build set mutants aside, so the same step runs again without them.
    Repeat,
    /// The cause is not in the functions of the errors.
    NoProof,
    /// The helper module does not compile.
    BrokenHelper,
}

/// The state of one search over all mutants.
struct Candidates {
    /// The mutants that can be the cause.
    suspects: Vec<u64>,
    /// The number of suspects at the start of the list that are the most likely.
    likely: usize,
    /// The mutants that wait until all suspects compile.
    aside: Vec<u64>,
    /// True when the next trial holds one suspect.
    single: bool,
    /// True while a span in a trial sets a mutant aside.
    use_spans: bool,
    /// True when the compiled set is known to fail with all suspects.
    fails: bool,
    /// The error of the last build that failed.
    error: CompilerError,
}

impl Candidates {
    fn new(
        likely: Vec<u64>,
        others: Vec<u64>,
        set_aside: &BTreeSet<u64>,
        error: CompilerError,
    ) -> Self {
        let is_aside = |id: &u64| set_aside.contains(id);
        let (mut aside, mut suspects): (Vec<u64>, Vec<u64>) =
            likely.into_iter().partition(is_aside);
        let likely = suspects.len();
        let (other_aside, others): (Vec<u64>, Vec<u64>) = others.into_iter().partition(is_aside);
        aside.extend(other_aside);
        suspects.extend(others);
        Self {
            fails: aside.is_empty(),
            suspects,
            likely,
            aside,
            single: false,
            use_spans: true,
            error,
        }
    }

    /// The number of suspects in the next trial, or `None` when the search is complete.
    fn next_count(&mut self) -> Option<usize> {
        let many = self.suspects.len();
        if many <= 1 {
            return (!self.fails).then_some(many);
        }
        Some(if std::mem::take(&mut self.single) {
            1
        } else if 0 < self.likely && self.likely < many {
            self.likely.div_ceil(2)
        } else {
            many / 2
        })
    }

    /// Reads a trial that failed with the first `count` suspects.
    fn failed(&mut self, count: usize, build: Build, set_aside: &BTreeSet<u64>) {
        let known = self.aside.len();
        if self.use_spans {
            let moved = self.suspects.extract_if(.., |id| set_aside.contains(id));
            self.aside.extend(moved);
        }
        self.likely = self.likely.saturating_sub(self.aside.len() - known);
        self.fails = self.aside.len() == known;
        if self.fails {
            self.suspects.truncate(count);
            if let Some(error) = build.errors.into_iter().next() {
                self.error = error;
            }
        }
    }

    /// Reads a trial that compiled with the first `count` suspects.
    fn passed(&mut self, count: usize) {
        self.suspects.drain(..count);
        self.likely = self.likely.saturating_sub(count);
        if self.suspects.is_empty() {
            // Only a mutant with a span can be the cause.
            self.suspects = std::mem::take(&mut self.aside);
            self.use_spans = false;
            self.fails = true;
        }
    }
}

/// The mutants that one set of errors selects.
type Selection = Vec<(u64, Via, CompilerError)>;

impl<B> LoopState<'_, B>
where
    B: FnMut(&[Rendered]) -> io::Result<Build>,
{
    fn run(&mut self, order: &[u64]) -> io::Result<()> {
        for full in 1..=MAX_ROUNDS {
            let enabled = self.result.kept.clone();
            let Some((build, rendered)) = self.compile(&enabled, "full")? else {
                break;
            };
            if build.success {
                self.result.rounds = Some(self.round);
                self.result.last_errors.clear();
                break;
            }
            if enabled.is_empty() || full == MAX_ROUNDS || self.round == MAX_TOTAL_ROUNDS {
                break;
            }
            let mut round = self.round;
            let mut selected = select(self.files, &rendered, &enabled, &build.errors);
            if !selected.is_empty() && enabled.len() > 1 && !self.check_switches(&mut selected)? {
                break;
            }
            if selected.is_empty() {
                selected = self.search(order, &enabled, &build, &rendered)?;
                round = self.round;
            }
            if selected.is_empty() {
                break;
            }
            self.remove(selected, round);
        }
        Ok(())
    }

    /// One switch can cause errors in other switches of the same function (#440).
    /// Check the suspects in two groups. If some errors disappear, split the
    /// smaller set again. Return false if the helper itself fails.
    fn check_switches(&mut self, selected: &mut Selection) -> io::Result<bool> {
        for step in 0..MAX_CONFIRMED {
            let trials = self.switch_trials(selected);
            if trials.is_empty() || (step > 0 && trials.len() == 1) {
                break;
            }
            if self.compiled.is_empty() && !self.helper_compiles()? {
                return Ok(false);
            }
            let before = selected.len();
            for trial in trials {
                self.check_trial(selected, trial)?;
            }
            if selected.len() <= 1 || selected.len() == before {
                break;
            }
        }
        Ok(true)
    }

    /// Keep a switch in the schema if its error disappears in this trial.
    fn check_trial(&mut self, selected: &mut Selection, trial: BTreeSet<u64>) -> io::Result<()> {
        // Reserve a build for the full schema.
        if self.round + 1 >= MAX_TOTAL_ROUNDS {
            return Ok(());
        }
        let Some((build, rendered)) = self.compile(&trial, "bisection")? else {
            return Ok(());
        };
        let errors = select(self.files, &rendered, &trial, &build.errors);
        let mut keep = trial;
        for (id, ..) in errors {
            keep.remove(&id);
        }
        selected.retain(|(id, ..)| !keep.contains(id));
        Ok(())
    }

    /// Split the suspects of each function across the same two builds. A
    /// function with one enabled switch cannot have an error from another
    /// switch. A function with just one suspect can still have such an error.
    fn switch_trials(&mut self, selected: &Selection) -> Vec<BTreeSet<u64>> {
        let ids: BTreeSet<_> = selected.iter().map(|&(id, ..)| id).collect();
        let mut trials = [BTreeSet::new(), BTreeSet::new()];
        for (index, file) in self.files.iter().enumerate() {
            let mut groups = BTreeMap::<_, Vec<_>>::new();
            for site in &file.found.sites {
                if !site
                    .mutants
                    .iter()
                    .any(|m| self.result.kept.contains(&m.id))
                {
                    continue;
                }
                let functions = self
                    .functions
                    .entry(index)
                    .or_insert_with(|| function_ranges(&file.original, file.edition));
                let at = site.range.start;
                let function = functions.partition_point(|range| range.end <= at);
                let key = functions
                    .get(function)
                    .filter(|range| range.contains(&at))
                    .map(|range| range.start);
                groups.entry(key).or_default().push(site);
            }
            for group in groups.into_values().filter(|group| group.len() > 1) {
                let suspects = group
                    .into_iter()
                    .filter(|site| site.mutants.iter().any(|m| ids.contains(&m.id)));
                for (i, site) in suspects.enumerate() {
                    let switch = site
                        .mutants
                        .iter()
                        .map(|m| m.id)
                        .filter(|id| ids.contains(id));
                    trials[i % 2].extend(switch);
                }
            }
        }
        trials
            .into_iter()
            .filter(|trial| !trial.is_empty())
            .collect()
    }

    /// Runs one build and records it. The result is `None` at the total limit.
    fn compile(
        &mut self,
        enabled: &BTreeSet<u64>,
        phase: &'static str,
    ) -> io::Result<Option<(Build, Vec<Rendered>)>> {
        if self.round >= MAX_TOTAL_ROUNDS {
            return Ok(None);
        }
        // Even the last build with no switches must compile the helper. Otherwise
        // a name conflict can look like an error in every switch (#439).
        let rendered = render_files(self.files, enabled, true, Mode::Schema);
        self.round += 1;
        let build = (self.build)(&rendered)?;
        self.result.log.push(RoundRecord {
            round: self.round,
            phase,
            mutants: enabled.len(),
            errors: build.errors.len(),
            success: build.success,
        });
        if !build.success {
            self.result.last_errors.clone_from(&build.errors);
            if enabled.is_empty() {
                let removed = self.result.removed.drain(..);
                self.result.kept.extend(removed.map(|removal| removal.id));
            }
        }
        Ok(Some((build, rendered)))
    }

    /// Finds mutants that break the build when no error selects one. The search in
    /// the functions of the errors finds one mutant for each function. When its
    /// result has no proof, a search over all mutants finds one mutant.
    fn search(
        &mut self,
        order: &[u64],
        enabled: &BTreeSet<u64>,
        failed: &Build,
        rendered: &[Rendered],
    ) -> io::Result<Selection> {
        let selected = self.confirm_aside(order, enabled)?;
        if !selected.is_empty() {
            return Ok(selected);
        }
        let groups = if self.by_function {
            self.suspects_by_function(enabled, failed, rendered)
        } else {
            Vec::new()
        };
        let mut smallest = Failing {
            enabled: enabled.clone(),
            error: failed.errors.first().cloned().unwrap_or_default(),
        };
        let function = if groups.len() > 1 {
            if let Some(selected) = self.bisect_functions(&mut smallest, groups)? {
                return Ok(selected);
            }
            self.by_function = false;
            Vec::new()
        } else {
            groups
                .into_iter()
                .next()
                .map_or_else(Vec::new, |group| group.ids)
        };
        let suspects: Vec<u64> = order
            .iter()
            .copied()
            .filter(|id| smallest.enabled.contains(id) && !self.compiled.contains(id))
            .filter(|id| !function.contains(id))
            .collect();
        self.bisect(function, suspects, smallest.error)
    }

    /// Finds one mutant that breaks the build. The proof is a set that compiles and
    /// that fails with this mutant more.
    ///
    /// An error span in a trial is no proof, because a mutant outside the trial can
    /// change the place of the error. The search sets such a mutant aside and goes on
    /// without it. A later full round then removes all mutants that still have a span.
    ///
    /// The search tries the mutants in `likely` before the mutants in `others`.
    fn bisect(
        &mut self,
        likely: Vec<u64>,
        others: Vec<u64>,
        error: CompilerError,
    ) -> io::Result<Selection> {
        let mut candidates = Candidates::new(likely, others, &self.aside, error);
        let start = candidates.suspects.first().copied();
        candidates.single = start.is_some_and(|next| self.is_likely_next(next));
        while let Some(count) = candidates.next_count() {
            let mut trial = self.compiled.clone();
            trial.extend(&candidates.suspects[..count]);
            if count > 0 {
                let Some((build, rendered)) = self.compile(&trial, "bisection")? else {
                    return Ok(Vec::new());
                };
                if !build.success {
                    if candidates.use_spans {
                        self.set_aside(&trial, &build, &rendered);
                    }
                    candidates.failed(count, build, &self.aside);
                    continue;
                }
            }
            self.compiled = trial;
            candidates.passed(count);
        }
        if self.compiled.is_empty() && !self.helper_compiles()? {
            return Ok(Vec::new());
        }
        let cause = candidates.suspects.first().copied();
        self.last_cause = cause.map(|id| (id, cause == start));
        Ok(cause
            .map(|id| (id, Via::Bisection, candidates.error))
            .into_iter()
            .collect())
    }

    /// Sets aside each mutant that an error span of a trial selects. The result is true
    /// for a new mutant. A mutant of the compiled set stays in each trial.
    fn set_aside(&mut self, trial: &BTreeSet<u64>, build: &Build, rendered: &[Rendered]) -> bool {
        let known = self.aside.len();
        let spans = select(self.files, rendered, trial, &build.errors);
        let new = spans.into_iter().map(|(id, ..)| id);
        self.aside
            .extend(new.filter(|id| !self.compiled.contains(id)));
        self.aside.len() > known
    }

    /// Adds each mutant that an earlier search set aside to the compiled set, and keeps
    /// the ones that break the build. The full round did not judge these mutants,
    /// because another error hides their errors. Without this step, each full round
    /// removes only one of them, and the loop can use all its full rounds.
    ///
    /// While another mutant is not in the compiled set, it can be the cause. Without it,
    /// one full round can judge all mutants that are set aside, so the search for it
    /// comes first.
    fn confirm_aside(&mut self, order: &[u64], enabled: &BTreeSet<u64>) -> io::Result<Selection> {
        let open: Vec<u64> = order
            .iter()
            .copied()
            .filter(|id| enabled.contains(id) && !self.compiled.contains(id))
            .collect();
        if self.compiled.is_empty() || !open.iter().all(|id| self.aside.contains(id)) {
            return Ok(Vec::new());
        }
        let error = CompilerError::default();
        self.confirm(open.into_iter().map(|id| (id, error.clone())).collect())
    }

    /// True when the first suspect gets a trial of its own. Broken mutants are often
    /// next to each other, so this applies after a cause at the start of a search, or
    /// after a cause in the same expression.
    fn is_likely_next(&self, next: u64) -> bool {
        self.last_cause
            .is_some_and(|(last, at_start)| at_start || self.overlap(last, next))
    }

    /// True when the sites of the two mutants overlap.
    fn overlap(&self, left: u64, right: u64) -> bool {
        let has = |site: &Site, id| site.mutants.iter().any(|mutant| mutant.id == id);
        self.files.iter().any(|file| {
            let sites = &file.found.sites;
            let (left, right) = (
                sites.iter().find(|site| has(site, left)),
                sites.iter().find(|site| has(site, right)),
            );
            matches!((left, right), (Some(left), Some(right))
                if left.range.start < right.range.end && right.range.start < left.range.end)
        })
    }

    /// Compiles the helper module with no mutant. Each schema holds the helper, so
    /// when this build fails, no schema compiles and no mutant is the cause.
    fn helper_compiles(&mut self) -> io::Result<bool> {
        if !self.helper_checked {
            let Some((build, _)) = self.compile(&BTreeSet::new(), "bisection")? else {
                return Ok(false);
            };
            self.helper_checked = build.success;
        }
        Ok(self.helper_checked)
    }

    /// Groups the possible causes of the errors by function. The result is empty when
    /// an error is outside each function, or when its function has no mutant that can
    /// be the cause.
    fn suspects_by_function(
        &mut self,
        enabled: &BTreeSet<u64>,
        failed: &Build,
        rendered: &[Rendered],
    ) -> Vec<Suspects> {
        let mut groups: Vec<Suspects> = Vec::new();
        for error in &failed.errors {
            let Some(function) = self.function_of(rendered, error) else {
                return Vec::new();
            };
            if groups.iter().any(|group| group.function == function) {
                continue;
            }
            let (file, range) = &function;
            let ids: Vec<u64> = self.files[*file]
                .found
                .sites
                .iter()
                .filter(|site| range.start <= site.range.start && site.range.end <= range.end)
                .flat_map(|site| &site.mutants)
                .map(|mutant| mutant.id)
                .filter(|id| enabled.contains(id) && !self.compiled.contains(id))
                .collect();
            if ids.is_empty() {
                return Vec::new();
            }
            groups.push(Suspects {
                function,
                low: 0,
                high: ids.len(),
                ids,
                error: error.clone(),
                failed: None,
            });
        }
        groups
    }

    /// The outermost function that holds the first primary span of the error.
    fn function_of(&mut self, rendered: &[Rendered], error: &CompilerError) -> Option<Function> {
        let (index, span) = generated_span(self.files, error.spans.first()?)?;
        let file = &self.files[index];
        let offset = rendered[index].original_offset(&file.found.sites, span.start);
        let range = self
            .functions
            .entry(index)
            .or_insert_with(|| function_ranges(&file.original, file.edition))
            .iter()
            .find(|range| range.contains(&offset))?;
        Some((index, range.clone()))
    }

    /// Searches in all functions with one build for each step, and finds at most one
    /// mutant for each function. The other mutants stay out of the builds, because they
    /// can add errors that the failed build did not have.
    ///
    /// An error in a function can have its cause in another function, and one error
    /// can hide another. So the steps only find candidates. The proof is a build that
    /// passes with the largest good prefix of each function, and then a build that
    /// fails when it gets one candidate more. The result is `None` without that proof.
    /// Then `failing` holds the last trial that failed.
    fn bisect_functions(
        &mut self,
        failing: &mut Failing,
        mut groups: Vec<Suspects>,
    ) -> io::Result<Option<Selection>> {
        loop {
            let mut trial = self.compiled.clone();
            for group in &groups {
                let prefix = &group.ids[..group.middle()];
                trial.extend(prefix.iter().filter(|id| !self.aside.contains(id)));
            }
            let last = groups.iter().all(|group| group.middle() == group.low);
            match self.function_step(failing, &mut groups, trial, last)? {
                Step::Repeat => {}
                Step::NoProof => return Ok(None),
                Step::BrokenHelper => return Ok(Some(Vec::new())),
                Step::Read if last => break,
                Step::Read => groups.iter_mut().for_each(Suspects::halve),
            }
        }
        let candidates: Vec<_> = groups
            .into_iter()
            .map(|group| (group.ids[group.low], group.error))
            .take(MAX_CONFIRMED)
            .collect();
        let count = candidates.len();
        let selected = self.confirm(candidates)?;
        if selected.len() < count {
            // One mutant can cause the errors of many functions.
            self.by_function = false;
        }
        Ok((!selected.is_empty()).then_some(selected))
    }

    /// Runs one build of a search in functions. `last` is true when `trial` holds only
    /// good prefixes.
    fn function_step(
        &mut self,
        failing: &mut Failing,
        groups: &mut [Suspects],
        trial: BTreeSet<u64>,
        last: bool,
    ) -> io::Result<Step> {
        if trial.is_empty() {
            // The helper is in no build yet, so it can be the cause.
            return Ok(if self.helper_compiles()? {
                Step::Read
            } else {
                Step::BrokenHelper
            });
        }
        if last && self.compiled == trial {
            return Ok(Step::Read);
        }
        let Some((build, rendered)) = self.compile(&trial, "bisection")? else {
            return Ok(Step::NoProof);
        };
        if build.success {
            self.compiled = trial;
            return Ok(Step::Read);
        }
        if self.set_aside(&trial, &build, &rendered) {
            return Ok(Step::Repeat);
        }
        failing.enabled = trial;
        failing.error = build.errors.first().cloned().unwrap_or_default();
        let explained = !build.errors.is_empty()
            && build
                .errors
                .iter()
                .all(|error| self.record_error(groups, error, &rendered));
        Ok(if explained && !last {
            Step::Read
        } else {
            Step::NoProof
        })
    }

    /// Gives the error to the group of its function. The result is false when no
    /// mutant of the trial in that function can be the cause.
    fn record_error(
        &mut self,
        groups: &mut [Suspects],
        error: &CompilerError,
        rendered: &[Rendered],
    ) -> bool {
        let function = self.function_of(rendered, error);
        let group = groups
            .iter_mut()
            .filter(|group| group.middle() > group.low)
            .find(|group| Some(&group.function) == function.as_ref());
        group.is_some_and(|group| {
            group.failed = Some(error.clone());
            true
        })
    }

    /// Adds each candidate to the compiled set and keeps the ones that break the build.
    /// It stops at a valid candidate, because the other candidates are then often valid
    /// too. A candidate has the error to report when its build gives none.
    fn confirm(&mut self, candidates: Vec<(u64, CompilerError)>) -> io::Result<Selection> {
        let mut selected = Vec::new();
        for (id, error) in candidates.into_iter().take(MAX_CONFIRMED) {
            let mut trial = self.compiled.clone();
            trial.insert(id);
            let Some((build, _)) = self.compile(&trial, "bisection")? else {
                break;
            };
            if build.success {
                self.compiled = trial;
                break;
            }
            // The error in the function can come from another candidate.
            let error = build.errors.into_iter().next().unwrap_or(error);
            selected.push((id, Via::Bisection, error));
        }
        Ok(selected)
    }

    fn remove(&mut self, selected: Selection, round: u32) {
        for (id, how, error) in selected {
            if self.result.kept.remove(&id) {
                if self.compiled.contains(&id) {
                    self.compiled.clear();
                }
                self.result.removed.push(Removal {
                    id,
                    round,
                    how,
                    code: error.code,
                    message: error.message,
                });
            }
        }
    }
}

/// The mutants that the errors select. A span in a mutant arm selects that
/// mutant. A span in the rest of a switch selects all enabled mutants of the
/// site, because the switch itself does not compile there.
fn select(
    files: &[CrateFile],
    rendered: &[Rendered],
    enabled: &BTreeSet<u64>,
    errors: &[CompilerError],
) -> Selection {
    let mut selected = Vec::new();
    for error in errors {
        for chain in &error.spans {
            let Some((index, owner)) = owner_of_chain(files, rendered, chain) else {
                continue;
            };
            match owner {
                Owner::Arm(id) => selected.push((id, Via::Arm, error.clone())),
                Owner::Site(site) => {
                    let mutants = &files[index].found.sites[site].mutants;
                    selected.extend(
                        mutants
                            .iter()
                            .filter(|mutant| enabled.contains(&mutant.id))
                            .map(|mutant| (mutant.id, Via::Site, error.clone())),
                    );
                }
            }
        }
    }
    selected
}

/// Returns the owner of the first span of `chain` that is in a generated file.
pub fn owner_of_chain(
    files: &[CrateFile],
    rendered: &[Rendered],
    chain: &[SpanAt],
) -> Option<(usize, Owner)> {
    let (index, span) = generated_span(files, chain)?;
    let owner = rendered[index].owner_of(span.start..span.end)?;
    Some((index, owner))
}

/// Walks from a span up through its macro call sites to the first span that is
/// in a generated file. Returns the index of that file and the span.
fn generated_span<'s>(files: &[CrateFile], chain: &'s [SpanAt]) -> Option<(usize, &'s SpanAt)> {
    chain.iter().find_map(|span| {
        let key = normalize(Path::new(&span.file.replace('\\', "/")))?;
        let index = files.iter().position(|file| file.path == key)?;
        Some((index, span))
    })
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;
    use crate::mutation::sites::find_sites;
    use crate::parse::Edition;

    const PATH: &str = "src/lib.rs";

    fn files(source: &str) -> Vec<CrateFile> {
        let Ok(found) = find_sites(source, Edition::Edition2021, PATH) else {
            panic!("the source parses");
        };
        vec![CrateFile {
            path: PATH.to_owned(),
            original: source.to_owned(),
            edition: Edition::Edition2021,
            found,
            is_root: true,
            under_cfg: false,
        }]
    }

    /// Runs the loop from all mutants.
    fn run_loop(files: &[CrateFile], mut build: impl FnMut(&[Rendered]) -> Build) -> LoopResult {
        let Ok(result) = super::run_loop(files, site_mutants(files).collect(), |rendered| {
            Ok(build(rendered))
        }) else {
            panic!("the build has no I/O");
        };
        result
    }

    fn error_at(rendered: &str, needle: &str) -> CompilerError {
        let Some(start) = rendered.find(needle) else {
            panic!("{needle} is not in {rendered}");
        };
        CompilerError {
            code: Some("E0001".to_owned()),
            message: "broken".to_owned(),
            spans: vec![vec![SpanAt {
                file: PATH.to_owned(),
                start,
                end: start + needle.len(),
            }]],
            target: None,
        }
    }

    fn fail(errors: Vec<CompilerError>) -> Build {
        Build {
            success: false,
            errors,
            ..Build::default()
        }
    }

    fn pass() -> Build {
        Build {
            success: true,
            ..Build::default()
        }
    }

    #[test]
    fn clean_build_takes_one_round() {
        let files = files("fn f(a: u8) -> bool { a == 1 }");
        let result = run_loop(&files, |_| pass());
        assert_eq!(result.rounds, Some(1));
        assert_eq!(result.kept.len(), 1);
        assert!(result.removed.is_empty());
    }

    #[test]
    fn a_full_round_with_a_broken_helper_blames_no_switch() {
        let files = files("mod __fallow_schema {}\nfn f(a: u8) -> bool { a == 1 }");
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            if text.contains("crate::__fallow_schema::active()") {
                fail(vec![error_at(text, "crate::__fallow_schema::active()")])
            } else if text.matches("mod __fallow_schema").count() > 1 {
                fail(vec![error_at(text, "mod __fallow_schema")])
            } else {
                pass()
            }
        });
        assert_eq!(result.rounds, None);
        assert!(result.removed.is_empty());
        assert_eq!(result.kept.len(), 1);
        assert_eq!(result.log.len(), 2);
        assert!(!result.last_errors.is_empty());
    }

    #[test]
    fn a_full_round_keeps_a_switch_with_an_error_from_another_mutant() {
        let files = files("fn f(a: u8) -> [bool; 3] { [a == 1, a == 2, a == 3] }");
        let arms = ["a != 1", "a != 2", "a != 3"];
        for (index, broken) in arms.iter().enumerate() {
            let result = run_loop(&files, |rendered| {
                let text = &rendered[0].text;
                if text.contains(broken) {
                    let errors = arms.iter().filter(|arm| text.contains(**arm));
                    fail(errors.map(|arm| error_at(text, arm)).collect())
                } else {
                    pass()
                }
            });
            assert!(result.rounds.is_some());
            assert_eq!(result.kept.len(), arms.len() - 1);
            assert_eq!(result.removed.len(), 1);
            assert_eq!(result.removed[0].round, 1);
            assert_eq!(
                result.removed[0].id,
                files[0].found.sites[index].mutants[0].id
            );
        }
    }

    #[test]
    fn a_full_round_checks_many_switches_together() {
        let terms: Vec<_> = (0..100).map(|n| format!("a == {n}")).collect();
        let files = files(&format!(
            "fn f(a: u8) {{ g([{}]) }}\nfn h(a: u8) -> bool {{ a == 101 }}",
            terms.join(", ")
        ));
        let arms: Vec<_> = (0..100).map(|n| format!("a != {n})")).collect();
        for broken_helper in [false, true] {
            let result = run_loop(&files, |rendered| {
                let text = &rendered[0].text;
                let mut errors: Vec<_> = arms
                    .iter()
                    .filter(|arm| text.contains(*arm))
                    .map(|arm| error_at(text, arm))
                    .collect();
                if broken_helper && text.contains("mod __fallow_schema") {
                    errors.push(error_at(text, "mod __fallow_schema"));
                }
                if errors.is_empty() {
                    pass()
                } else {
                    fail(errors)
                }
            });
            if broken_helper {
                assert!(result.rounds.is_none());
                assert!(result.removed.is_empty(), "{}", result.removed.len());
            } else {
                assert!(result.rounds.is_some(), "{}", result.log.len());
                assert_eq!(result.kept.len(), 1);
            }
            assert!(result.log.len() <= 6);
        }
    }

    #[test]
    fn a_full_round_keeps_the_only_switch_with_an_error_span() {
        let files = files("fn f(a: u8) -> (bool, bool) { (a == 1, a == 2) }");
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            if !text.contains("a != 1") {
                pass()
            } else if text.contains("a != 2") {
                fail(vec![error_at(text, "a != 2")])
            } else {
                fail(vec![error_at(text, "fn f")])
            }
        });
        assert!(result.rounds.is_some());
        assert_eq!(result.kept, [mutant_of(&files, 1)].into());
    }

    #[test]
    fn error_in_an_arm_removes_only_that_mutant() {
        let files = files("fn f(a: u8) -> bool { a < 1 }");
        let result = run_loop(&files, |rendered| {
            if rendered[0].text.contains("a >= 1") {
                fail(vec![error_at(&rendered[0].text, "a >= 1")])
            } else {
                pass()
            }
        });
        assert_eq!(result.rounds, Some(2));
        assert_eq!(result.kept.len(), 1);
        assert_eq!(result.removed.len(), 1);
        assert_eq!(result.removed[0].how, Via::Arm);
        assert_eq!(result.removed[0].code.as_deref(), Some("E0001"));
    }

    #[test]
    fn error_in_the_switch_removes_each_mutant_of_the_site() {
        let files = files("fn f(a: u8) -> bool { a < 1 }");
        let result = run_loop(&files, |rendered| {
            if rendered[0]
                .text
                .contains("crate::__fallow_schema::active() {")
            {
                fail(vec![error_at(
                    &rendered[0].text,
                    "crate::__fallow_schema::active() {",
                )])
            } else {
                pass()
            }
        });
        assert_eq!(result.rounds, Some(2));
        assert!(result.kept.is_empty());
        assert_eq!(result.removed.len(), 2);
        assert!(
            result
                .removed
                .iter()
                .all(|removal| removal.how == Via::Site)
        );
    }

    #[test]
    fn nested_error_keeps_the_outer_site() {
        let files = files("fn f(a: u8) -> bool { a == 1 && a == 2 }");
        let result = run_loop(&files, |rendered| {
            if rendered[0].text.contains("a != 2") {
                fail(vec![error_at(&rendered[0].text, "a != 2")])
            } else {
                pass()
            }
        });
        assert_eq!(result.kept.len(), 2);
        assert_eq!(result.removed.len(), 1);
    }

    #[test]
    fn macro_span_walks_up_to_its_call_site() {
        let files = files("fn f(a: u8) -> bool { a == 1 }");
        let result = run_loop(&files, |rendered| {
            if !rendered[0].text.contains("a != 1") {
                return pass();
            }
            let mut error = error_at(&rendered[0].text, "a != 1");
            error.spans[0].insert(
                0,
                SpanAt {
                    file: "/rustc/abc/library/core/src/macros/mod.rs".to_owned(),
                    start: 1,
                    end: 2,
                },
            );
            fail(vec![error])
        });
        assert_eq!(result.removed[0].how, Via::Arm);
        assert_eq!(result.rounds, Some(2));
    }

    /// A build that fails while `broken` is in the enabled set, with an error
    /// that no region holds. The key of a mutant is its arm text.
    fn bisection_build(broken: &'static str) -> impl FnMut(&[Rendered]) -> Build {
        move |rendered| {
            if rendered[0].text.contains(broken) {
                fail(vec![error_at(&rendered[0].text, "fn f")])
            } else {
                pass()
            }
        }
    }

    #[test]
    fn unmapped_error_starts_the_bisection_and_finds_the_mutant() {
        let source = "fn f(a: u8) -> bool { a == 1 }\nfn g(a: u8) -> bool { a == 2 }\n\
                      fn h(a: u8) -> bool { a == 3 }\nfn i(a: u8) -> bool { a == 4 }\n\
                      fn j(a: u8) -> bool { a == 5 }\n";
        let files = files(source);
        let result = run_loop(&files, bisection_build("a != 4"));
        assert_eq!(result.kept.len(), 4);
        assert_eq!(result.removed.len(), 1);
        assert_eq!(result.removed[0].how, Via::Bisection);
        assert_eq!(result.removed[0].code.as_deref(), Some("E0001"));
        let id = files[0].found.sites[3].mutants[0].id;
        assert_eq!(result.removed[0].id, id);
        // One full round, the prefixes, and one full round that passes.
        let Some(rounds) = result.rounds else {
            panic!("the schema compiles");
        };
        assert!((3..=6).contains(&rounds), "{rounds}");
        assert_eq!(rounds as usize, result.log.len());
        assert!(result.log.iter().any(|record| record.phase == "bisection"));
    }

    fn comparisons(count: usize) -> Vec<CrateFile> {
        let mut source = String::new();
        for index in 0..count {
            // A write to a `String` cannot fail.
            let _ = writeln!(source, "fn f{index}(a: u8) -> bool {{ a == {index} }}");
        }
        files(&source)
    }

    #[test]
    fn later_bisections_start_after_the_largest_compiled_prefix() {
        let files = comparisons(192);
        let result = run_loop(&files, |rendered| {
            if ["a != 63", "a != 127", "a != 191"]
                .iter()
                .any(|arm| rendered[0].text.contains(arm))
            {
                fail(vec![CompilerError::default()])
            } else {
                pass()
            }
        });
        assert!(result.rounds.is_some_and(|rounds| rounds > MAX_ROUNDS));
        assert_eq!(result.kept.len(), 189);
        let mut prefix = 0;
        for record in result.log.iter().filter(|r| r.phase == "bisection") {
            assert!(record.mutants > prefix, "{record:?} after {prefix}");
            if record.success {
                prefix = record.mutants;
            }
        }
    }

    #[test]
    fn a_span_in_a_prefix_does_not_remove_a_valid_mutant() {
        let files = comparisons(4);
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            if !text.contains("a != 2") {
                pass()
            } else if text.contains("a != 0") && !text.contains("a != 3") {
                fail(vec![error_at(text, "a != 0")])
            } else {
                fail(vec![CompilerError::default()])
            }
        });
        let ids: Vec<_> = site_mutants(&files).collect();
        assert!(result.rounds.is_some());
        assert_eq!(result.kept, [ids[0], ids[1], ids[3]].into());
    }

    #[test]
    fn loop_stops_at_the_round_cap() {
        let files = comparisons(64);
        let mut calls = 0;
        let result = run_loop(&files, |rendered| {
            calls += 1;
            fail(vec![error_at(&rendered[0].text, "a != ")])
        });
        assert_eq!(result.rounds, None);
        assert_eq!(calls, 15);
        assert_eq!(result.log.len(), MAX_ROUNDS as usize);
        assert!(result.log.iter().all(|record| record.phase == "full"));
    }

    #[test]
    fn a_build_error_stops_the_search_immediately() {
        let files = comparisons(8);
        let mut calls = 0;
        let result = super::run_loop(&files, site_mutants(&files).collect(), |_| {
            calls += 1;
            if calls == 1 {
                Ok(fail(vec![CompilerError::default()]))
            } else {
                Err(io::Error::other("cannot write the schema"))
            }
        });
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn the_last_full_failure_cannot_start_a_bisection() {
        let files = comparisons(32);
        let mut calls = 0;
        let result = run_loop(&files, |rendered| {
            calls += 1;
            if calls < MAX_ROUNDS {
                fail(vec![error_at(&rendered[0].text, "a != ")])
            } else {
                fail(vec![CompilerError::default()])
            }
        });
        assert_eq!(result.rounds, None);
        assert_eq!(calls, MAX_ROUNDS);
        assert_eq!(result.removed.len(), MAX_ROUNDS as usize - 1);
    }

    #[test]
    fn unmapped_failures_stop_at_the_total_cap() {
        let files = comparisons(256);
        let odd: Vec<String> = (1..256).step_by(2).map(|n| format!("a != {n})")).collect();
        let result = run_loop(&files, |rendered| {
            if odd.iter().any(|arm| rendered[0].text.contains(arm)) {
                fail(vec![CompilerError::default()])
            } else {
                pass()
            }
        });
        assert_eq!(result.rounds, None);
        assert_eq!(result.log.len(), MAX_TOTAL_ROUNDS as usize);
        assert!(!result.last_errors.is_empty());
        assert!(!result.kept.is_empty());
    }

    #[test]
    fn a_broken_helper_blames_no_mutant_of_a_function_with_an_error() {
        let files = files("fn f0(a: u8) -> bool { a == 1 }");
        let result = run_loop(&files, |rendered| {
            assert!(rendered[0].text.contains("mod __fallow_schema"));
            fail(vec![borrow_error(&rendered[0].text, 0)])
        });
        assert_eq!(result.rounds, None);
        assert_eq!(result.kept.len(), 1);
        assert_eq!(result.log.len(), 2);
    }

    #[test]
    fn a_broken_helper_stops_the_search_and_blames_no_mutant() {
        let files = comparisons(64);
        let result = run_loop(&files, |rendered| {
            assert!(rendered[0].text.contains("mod __fallow_schema"));
            fail(vec![CompilerError::default()])
        });
        assert_eq!(result.rounds, None);
        assert_eq!(result.kept.len(), 64);
        assert!(result.removed.is_empty());
        assert!(!result.last_errors.is_empty());
        // One full round, six halves and the helper with no mutant.
        assert_eq!(result.log.len(), 8);
        assert_eq!(result.log.last().map(|record| record.mutants), Some(0));
    }

    /// Eight functions with eight comparisons each. The mutant `a != N` is in the
    /// function `f{N / 8}`.
    fn functions() -> Vec<CrateFile> {
        let mut source = String::new();
        for index in 0..8 {
            let terms: Vec<String> = (0..8).map(|n| format!("a == {}", index * 8 + n)).collect();
            // A write to a `String` cannot fail.
            let _ = writeln!(source, "fn f{index}(a: u8) {{ g([{}]) }}", terms.join(", "));
        }
        files(&source)
    }

    /// The numbers in `broken` whose mutant is in the generated text.
    fn present(text: &str, broken: &[u32]) -> Vec<u32> {
        broken
            .iter()
            .copied()
            .filter(|n| text.contains(&format!("a != {n})")))
            .collect()
    }

    fn mutant_of(files: &[CrateFile], number: u32) -> u64 {
        files[0].found.sites[number as usize].mutants[0].id
    }

    fn borrow_error(text: &str, function: u32) -> CompilerError {
        CompilerError {
            code: Some("E0381".to_owned()),
            ..error_at(text, &format!("fn f{function}"))
        }
    }

    #[test]
    fn one_bisection_finds_a_mutant_in_each_function() {
        let files = functions();
        let broken = [3, 8, 23, 24, 37, 42, 49, 62];
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            let errors: Vec<_> = present(text, &broken)
                .iter()
                .map(|n| borrow_error(text, n / 8))
                .collect();
            if errors.is_empty() {
                pass()
            } else {
                fail(errors)
            }
        });
        let removed: BTreeSet<u64> = result.removed.iter().map(|removal| removal.id).collect();
        assert_eq!(removed, broken.map(|n| mutant_of(&files, n)).into());
        assert_eq!(result.kept.len(), 56);
        // Two full rounds, three halves, the good prefixes and eight candidates.
        assert_eq!(result.rounds, Some(14));
    }

    #[test]
    fn an_error_that_another_error_hides_blames_no_valid_mutant() {
        let files = functions();
        let broken = [3, 13];
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            let found = present(text, &broken);
            match found[..] {
                [] => pass(),
                // Without `a != 7`, the error in `f0` hides the error in `f1`.
                [3, 13] if text.contains("a != 7)") => {
                    fail(vec![borrow_error(text, 0), borrow_error(text, 1)])
                }
                [first, ..] => fail(vec![borrow_error(text, first / 8)]),
            }
        });
        let removed: BTreeSet<u64> = result.removed.iter().map(|removal| removal.id).collect();
        assert_eq!(removed, broken.map(|n| mutant_of(&files, n)).into());
        assert!(result.rounds.is_some());
    }

    #[test]
    fn a_span_in_a_trial_does_not_remove_a_valid_mutant() {
        let files = functions();
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            if !text.contains("a != 40)") {
                pass()
            } else if text.contains("a != 7)") {
                fail(vec![borrow_error(text, 0)])
            } else if text.contains("a != 16)") {
                // Without `a != 7`, the same cause gives an error in another switch.
                fail(vec![error_at(text, "a != 16)")])
            } else {
                fail(vec![CompilerError::default()])
            }
        });
        let removed: Vec<u64> = result.removed.iter().map(|removal| removal.id).collect();
        assert_eq!(removed, [mutant_of(&files, 40)]);
    }

    #[test]
    fn spans_that_a_trial_uncovers_cost_one_full_round() {
        let files = comparisons(64);
        let broken: Vec<String> = (20..60).map(|n| format!("a != {n})")).collect();
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            if text.contains("a != 0)") {
                // An error in the library hides the errors in the binaries.
                return fail(vec![CompilerError::default()]);
            }
            let errors: Vec<_> = broken
                .iter()
                .filter(|arm| text.contains(*arm))
                .map(|arm| error_at(text, arm))
                .collect();
            if errors.is_empty() {
                pass()
            } else {
                fail(errors)
            }
        });
        assert_eq!(result.kept.len(), 23);
        assert!(
            result.rounds.is_some_and(|rounds| rounds <= 12),
            "{result:?}"
        );
    }

    #[test]
    fn errors_that_each_full_round_hides_do_not_use_all_full_rounds() {
        let files = comparisons(48);
        let broken: Vec<String> = (0..20).map(|n| format!("a != {n})")).collect();
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            let errors: Vec<_> = broken
                .iter()
                .filter(|arm| text.contains(*arm))
                .map(|arm| error_at(text, arm))
                .collect();
            if errors.is_empty() {
                pass()
            } else if (20..48).any(|n| text.contains(&format!("a != {n})"))) {
                // A type error hides the borrow errors until all their mutants are out.
                fail(vec![CompilerError::default()])
            } else {
                fail(errors)
            }
        });
        assert_eq!(result.kept.len(), 28);
        assert!(result.rounds.is_some(), "{result:?}");
    }

    #[test]
    fn a_library_error_comes_before_the_mutants_that_are_set_aside() {
        let files = comparisons(26);
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            let has = |n: &u32| text.contains(&format!("a != {n})"));
            if (13..26).any(|n| has(&n)) {
                // An error in the library hides the errors in the binary.
                return fail(vec![CompilerError::default()]);
            }
            let errors: Vec<_> = (0..12)
                .filter(has)
                .map(|n| error_at(text, &format!("a != {n})")))
                .collect();
            if errors.is_empty() {
                pass()
            } else {
                fail(errors)
            }
        });
        assert_eq!(result.kept.len(), 1);
        assert!(result.rounds.is_some(), "{result:?}");
    }

    #[test]
    fn a_span_of_a_compiled_mutant_does_not_repeat_a_trial() {
        let files = functions();
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            let broken = present(text, &[6, 12]);
            if broken.is_empty() {
                pass()
            } else if text.contains("a != 7)") {
                fail(vec![borrow_error(text, 0), borrow_error(text, 1)])
            } else {
                // The switch of `a == 0` is in the compiled set after the first trial.
                fail(vec![error_at(text, "a != 0)")])
            }
        });
        let removed: BTreeSet<u64> = result.removed.iter().map(|removal| removal.id).collect();
        assert_eq!(removed, [6, 12].map(|n| mutant_of(&files, n)).into());
        assert!(
            result.rounds.is_some_and(|rounds| rounds < 30),
            "{result:?}"
        );
    }

    #[test]
    fn a_mutant_that_causes_errors_in_two_functions_is_the_only_removal() {
        let files = functions();
        let result = run_loop(&files, |rendered| {
            let text = &rendered[0].text;
            if text.contains("a != 40)") {
                fail(vec![borrow_error(text, 1), borrow_error(text, 5)])
            } else {
                pass()
            }
        });
        assert_eq!(result.removed.len(), 1);
        assert_eq!(result.removed[0].id, mutant_of(&files, 40));
        assert!(result.rounds.is_some());
    }

    #[test]
    fn probed_mutants_are_read_from_the_messages() {
        let build = fail(vec![
            CompilerError {
                message: format!("cannot find value `{PROBE_PREFIX}ab12` in this scope"),
                ..CompilerError::default()
            },
            CompilerError {
                message: "another error".to_owned(),
                ..CompilerError::default()
            },
        ]);
        assert_eq!(probed_mutants(&build), [0xab12].into());
    }

    #[test]
    fn cargo_lines_are_parsed() {
        let stdout = concat!(
            "not json\n",
            r#"{"reason":"compiler-artifact","package_id":"x","target":{"kind":["lib"],"name":"a"}}"#,
            "\n",
            r#"{"reason":"compiler-message","message":{"level":"warning","message":"w","code":null,"spans":[]}}"#,
            "\n",
            r#"{"reason":"compiler-message","message":{"level":"error","message":"aborting due to 1 previous error","code":null,"spans":[]}}"#,
            "\n",
            r#"{"reason":"compiler-message","target":{"kind":["bin"],"name":"b"},"message":{"level":"error","message":"mismatched\nsecond","code":{"code":"E0308"},"spans":[{"file_name":"a/b.rs","byte_start":1,"byte_end":2,"is_primary":false,"expansion":null},{"file_name":"c.rs","byte_start":3,"byte_end":4,"is_primary":true,"expansion":{"span":{"file_name":"d.rs","byte_start":5,"byte_end":6,"is_primary":true,"expansion":null}}}]}}"#,
            "\n",
            r#"{"reason":"build-finished","success":false}"#,
            "\n",
        );
        let build = parse_build(stdout);
        assert!(!build.success);
        assert_eq!(build.errors.len(), 1);
        let error = &build.errors[0];
        assert_eq!(error.code.as_deref(), Some("E0308"));
        assert_eq!(error.message, "mismatched");
        assert_eq!(error.spans.len(), 1);
        assert_eq!(error.spans[0].len(), 2);
        assert_eq!(error.spans[0][1].file, "d.rs");
        let target = |kind: &str, name: &str| Target {
            kind: vec![kind.to_owned()],
            name: name.to_owned(),
        };
        assert_eq!(error.target, Some(target("bin", "b")));
        assert_eq!(build.built, [(target("lib", "a"), 1)].into());
        assert!(parse_build(r#"{"reason":"build-finished","success":true}"#).success);
    }
}
