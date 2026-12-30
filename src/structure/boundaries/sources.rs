//! The `scope` and `allow` keys of a source rule.
//!
//! - `scope = "production"` skips the files of test targets, the files below
//!   a test module declaration and the items with a test attribute. A file
//!   that the source walk does not reach counts as production code.
//! - `allow` gives a file a count. The rule counts each place in the file
//!   where a pattern matches, in file order. One place counts once, also when
//!   two patterns match there. Each place after the first `max` places is a
//!   finding. A file with fewer places than `max` is an `allow-entry`
//!   finding, so the count stays exact. A `require` pattern that the file
//!   does not contain is an `allow-entry` finding too.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use ra_ap_syntax::{AstNode, WalkEvent};

use super::{Finding, Kind, Lexed, Spot, invalid, lex, line_col, package_of, source_finding};
use crate::attrs::{AttrClass, attributes_of};
use crate::call::{self, Place};
use crate::console::warn;
use crate::error::CliError;
use crate::finding::Call;
use crate::parse::{Edition, with_parsed};
use crate::structure::config::{AllowedFile, Matching, SourceRule, SourceScope};
use crate::structure::report::Action;
use crate::structure::source::{self, Needs};
use crate::workspace::Workspace;

/// The files of test code: the files of test targets and the files below a
/// test module declaration. A file that other code also reaches is not in the
/// set.
pub fn test_files(workspace: &Workspace, files: &source::Files<'_>) -> BTreeSet<String> {
    source::load_from(workspace, Needs::default(), files)
        .files
        .into_iter()
        .filter(|file| file.test_only)
        .map(|file| file.path)
        .collect()
}

/// True when a pattern can match nothing: it has no token with the token
/// match, or only spaces with the text match.
pub fn is_empty_pattern(matching: Matching, pattern: &str) -> bool {
    match matching {
        Matching::Tokens => lex(pattern).is_empty(),
        Matching::Text => pattern.trim().is_empty(),
    }
}

/// The `allow` entries of the rule, by path. An entry must name a file that
/// the rule reads, one time, and a `require` pattern must not be empty.
pub fn allowed<'r>(
    rule: &'r SourceRule,
    files: &BTreeSet<String>,
) -> Result<BTreeMap<String, &'r AllowedFile>, CliError> {
    let mut counts = BTreeMap::new();
    for entry in &rule.allow {
        let path = normalize(&entry.path);
        if !files.contains(&path) {
            return Err(invalid(&format!(
                "rule `{}` allows `{}`, which is not a file that the rule reads",
                rule.rule, entry.path
            )));
        }
        if let Some(pattern) = entry
            .require
            .iter()
            .find(|pattern| is_empty_pattern(rule.matching, pattern))
        {
            return Err(invalid(&format!(
                "rule `{}` requires the empty pattern `{pattern}` in `{}`",
                rule.rule, entry.path
            )));
        }
        if counts.insert(path, entry).is_some() {
            return Err(invalid(&format!(
                "rule `{}` allows `{}` more than one time",
                rule.rule, entry.path
            )));
        }
    }
    Ok(counts)
}

/// A path relative to the workspace root, with `/` and without `./`.
pub(super) fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// The offset of the first match of one pattern outside the skipped test code.
fn first_match(
    code: &Code,
    tokens: Option<&Lexed>,
    pattern: &str,
    wanted: &[String],
) -> Option<usize> {
    match tokens {
        Some(tokens) => tokens
            .matches(&code.text, wanted)
            .find(|&at| !code.in_test(at)),
        None => code
            .text
            .match_indices(pattern)
            .map(|(at, _)| at)
            .find(|&at| !code.in_test(at)),
    }
}

/// Inserts each match of one pattern outside the skipped test code into `places`.
fn collect_matches<'p>(
    code: &Code,
    tokens: Option<&Lexed>,
    pattern: &'p str,
    wanted: &[String],
    places: &mut BTreeMap<usize, &'p str>,
) {
    match tokens {
        Some(tokens) => {
            for at in tokens
                .matches(&code.text, wanted)
                .filter(|&at| !code.in_test(at))
            {
                places.entry(at).or_insert(pattern);
            }
        }
        None => {
            for (at, _) in code.text.match_indices(pattern) {
                if !code.in_test(at) {
                    places.entry(at).or_insert(pattern);
                }
            }
        }
    }
}

/// The findings of one file. `allow` is the `allow` entry of the file.
fn judge(
    workspace: &Workspace,
    prepared: &Prepared<'_>,
    path: &str,
    code: &Code,
    tokens: Option<&Lexed>,
    allow: Option<&AllowedFile>,
) -> Vec<Finding> {
    let rule = prepared.rule;
    let max = allow.map(|entry| entry.max);
    let mut found = Vec::new();
    let mut places: BTreeMap<usize, &str> = BTreeMap::new();
    for (pattern, wanted) in &prepared.patterns {
        // A file outside `allow` gives one finding for each pattern: the first
        // match. A file in `allow` counts each place.
        if max.is_some() {
            collect_matches(code, tokens, pattern.as_str(), wanted, &mut places);
        } else if let Some(at) = first_match(code, tokens, pattern, wanted) {
            let (line, col) = line_col(&code.text, at);
            found.push(Finding {
                spot: Spot::File,
                ..source_finding(workspace, rule, path, pattern, line, col)
            });
        }
    }
    let Some(max) = max else {
        return found;
    };
    let count = places.len();
    if let Some(entry) = allow {
        found.extend(entry_findings(
            workspace,
            rule,
            path,
            entry,
            count,
            |pattern| {
                let wanted = if tokens.is_some() {
                    lex(pattern)
                } else {
                    Vec::new()
                };
                first_match(code, tokens, pattern, &wanted).is_some()
            },
        ));
    }
    let skip = usize::try_from(max).unwrap_or(usize::MAX);
    for (index, (at, pattern)) in places.into_iter().enumerate().skip(skip) {
        let (line, col) = line_col(&code.text, at);
        let mut finding = source_finding(workspace, rule, path, pattern, line, col);
        if rule.message.is_none() {
            let _ = write!(
                finding.message,
                " (match {} of the rule, over the allowed {max})",
                index + 1
            );
        }
        found.push(finding);
    }
    found
}

/// The `allow-entry` findings of one allowed file: a count under `max`, and
/// each `require` pattern that `contains` does not find.
fn entry_findings(
    workspace: &Workspace,
    rule: &SourceRule,
    path: &str,
    entry: &AllowedFile,
    count: usize,
    contains: impl Fn(&str) -> bool,
) -> Vec<Finding> {
    let mut found = Vec::new();
    if count < usize::try_from(entry.max).unwrap_or(usize::MAX) {
        found.push(entry_finding(
            workspace,
            rule,
            path,
            None,
            format!(
                "{path} has {count} {} of the rule `{}`, fewer than its `max = {}`",
                if count == 1 { "match" } else { "matches" },
                rule.rule,
                entry.max
            ),
            Action::manual(
                "lower-max",
                format!(
                    "Set `max = {count}` for `{path}` in the rule, so a new match fails the rule"
                ),
            ),
        ));
    }
    for pattern in entry.require.iter().filter(|pattern| !contains(pattern)) {
        found.push(entry_finding(
            workspace,
            rule,
            path,
            Some(pattern),
            format!(
                "{path} does not contain {pattern}, which the rule `{}` requires",
                rule.rule
            ),
            Action::manual(
                "add-required",
                format!("Use `{pattern}` in `{path}`, or remove the entry of the file"),
            ),
        ));
    }
    found
}

fn entry_finding(
    workspace: &Workspace,
    rule: &SourceRule,
    path: &str,
    pattern: Option<&str>,
    message: String,
    action: Action,
) -> Finding {
    Finding {
        rule: rule.rule.clone(),
        kind: Kind::AllowEntry,
        spot: Spot::File,
        from: package_of(workspace, path),
        to: rule.owner.clone().unwrap_or_default(),
        path: path.to_owned(),
        line: 1,
        col: 1,
        pattern: pattern.map(str::to_owned),
        dependency_kinds: Vec::new(),
        origin: None,
        message,
        actions: vec![action],
    }
}

/// The editions that a parse tries, newest first.
const EDITIONS: [Edition; 4] = [
    Edition::Edition2024,
    Edition::Edition2021,
    Edition::Edition2018,
    Edition::Edition2015,
];

/// The text of one file and the byte ranges of its test items.
pub struct Code {
    /// The text. In the production scope, the text has LF line endings.
    pub text: String,
    tests: Vec<Range<usize>>,
}

impl Code {
    /// True when the offset is in a test item.
    pub fn in_test(&self, offset: usize) -> bool {
        self.tests.iter().any(|range| range.contains(&offset))
    }
}

/// One validated source rule ready for file judging.
pub struct Prepared<'r> {
    /// The rule configuration.
    pub rule: &'r SourceRule,
    /// The files that this rule checks.
    pub files: BTreeSet<String>,
    /// The denied patterns and their lexed token sequences.
    pub patterns: Vec<(String, Vec<String>)>,
    /// The `allow` entries by path.
    pub allowed: BTreeMap<String, &'r AllowedFile>,
}

/// Looks up pre-parsed production [`Code`] for a path from the shared source set.
pub type CodeLookup<'a> = dyn Fn(&str) -> Option<Arc<Code>> + Sync + 'a;

/// Judges the union of files across all prepared rules on parallel threads.
/// Each file is read, parsed and lexed at most once per scope. Findings and
/// warnings keep rule order, then file order within each rule.
pub fn judge_files(
    workspace: &Workspace,
    rules: &[Prepared<'_>],
    lookup: &CodeLookup<'_>,
) -> (Vec<Finding>, usize) {
    let mut by_file: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, prepared) in rules.iter().enumerate() {
        for path in &prepared.files {
            by_file.entry(path.as_str()).or_default().push(index);
        }
    }
    let union: Vec<(&str, Vec<usize>)> = by_file.into_iter().collect();
    let per_file = parallel_map(&union, |(path, indices)| {
        judge_one_file(workspace, path, indices, rules, lookup)
    });
    let mut by_rule: Vec<Vec<Result<Vec<Finding>, String>>> =
        std::iter::repeat_with(Vec::new).take(rules.len()).collect();
    for outcomes in per_file {
        for (rule_index, outcome) in outcomes {
            by_rule[rule_index].push(outcome);
        }
    }
    let mut found = Vec::new();
    let mut count = 0;
    for outcomes in by_rule {
        for result in outcomes {
            match result {
                Ok(findings) => {
                    count += 1;
                    found.extend(findings);
                }
                Err(message) => warn(&message),
            }
        }
    }
    (found, count)
}

#[derive(Clone, Copy)]
enum ReadError {
    Unreadable,
    Parse(crate::parse::ParseOutcome),
}

impl ReadError {
    fn warning(self, rule: &SourceRule, path: &str) -> String {
        match self {
            Self::Unreadable => format!(
                "cannot read `{path}`, so the rule `{}` does not judge it",
                rule.rule
            ),
            Self::Parse(outcome) => format!(
                "the rule `{}` does not judge `{path}`: {}",
                rule.rule,
                source::parse_reason(outcome)
            ),
        }
    }
}

/// Loads `path` at most once per scope and judges it for every rule in `indices`.
fn judge_one_file(
    workspace: &Workspace,
    path: &str,
    indices: &[usize],
    rules: &[Prepared<'_>],
    lookup: &CodeLookup<'_>,
) -> Vec<(usize, Result<Vec<Finding>, String>)> {
    let root = workspace.root.as_std_path();
    let mut all_code: Option<Result<Code, ReadError>> = None;
    let mut prod_code: Option<Result<Arc<Code>, ReadError>> = None;
    let mut all_tokens: Option<Lexed> = None;
    let mut prod_tokens: Option<Lexed> = None;
    let mut results = Vec::with_capacity(indices.len());
    for &rule_index in indices {
        let prepared = &rules[rule_index];
        let rule = prepared.rule;
        let allow = prepared.allowed.get(path).copied();
        let outcome = match rule.scope {
            SourceScope::All => {
                let loaded = all_code.get_or_insert_with(|| read_all(root, path));
                judge_loaded(
                    workspace,
                    prepared,
                    path,
                    loaded.as_ref(),
                    &mut all_tokens,
                    allow,
                )
            }
            SourceScope::Production => {
                let loaded = prod_code.get_or_insert_with(|| {
                    lookup(path).map_or_else(|| read_production(root, path).map(Arc::new), Ok)
                });
                judge_loaded(
                    workspace,
                    prepared,
                    path,
                    loaded.as_deref(),
                    &mut prod_tokens,
                    allow,
                )
            }
        };
        results.push((rule_index, outcome));
    }
    results
}

fn judge_loaded(
    workspace: &Workspace,
    prepared: &Prepared<'_>,
    path: &str,
    loaded: Result<&Code, &ReadError>,
    tokens: &mut Option<Lexed>,
    allow: Option<&AllowedFile>,
) -> Result<Vec<Finding>, String> {
    let code = loaded.map_err(|err| err.warning(prepared.rule, path))?;
    let lexed = (prepared.rule.matching == Matching::Tokens)
        .then(|| &*tokens.get_or_insert_with(|| Lexed::new(&code.text)));
    Ok(judge(workspace, prepared, path, code, lexed, allow))
}

fn read_all(root: &Path, path: &str) -> Result<Code, ReadError> {
    let text = fs::read_to_string(root.join(path)).map_err(|_| ReadError::Unreadable)?;
    Ok(Code {
        text,
        tests: Vec::new(),
    })
}

fn read_production(root: &Path, path: &str) -> Result<Code, ReadError> {
    let text = fs::read_to_string(root.join(path)).map_err(|_| ReadError::Unreadable)?;
    // The file can belong to a package of any edition, so each edition gets a
    // try. The test attributes do not depend on the edition.
    let mut parsed = Err(crate::parse::ParseOutcome::Parsed);
    for edition in EDITIONS {
        parsed = with_parsed(&text, edition, code_of);
        if parsed.is_ok() {
            break;
        }
    }
    parsed.map_err(ReadError::Parse)
}

/// The call at each of the places, by file.
pub fn read_calls(
    workspace: &Workspace,
    places: BTreeMap<&str, BTreeSet<Place>>,
) -> BTreeMap<String, BTreeMap<Place, Call>> {
    let files: Vec<_> = places.into_iter().collect();
    let found = parallel_map(&files, |(path, places)| {
        let text = fs::read(workspace.root.as_std_path().join(path)).unwrap_or_default();
        call::calls(&String::from_utf8_lossy(&text), places)
    });
    let paths = files.iter().map(|(path, _)| (*path).to_owned());
    paths.zip(found).collect()
}

/// Maps each item on parallel threads and keeps the order of `items`.
pub(super) fn parallel_map<T: Sync, R: Send>(items: &[T], map: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, crate::source_set::MAX_WORKERS)
        .min(items.len().max(1));
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = thread::scope(|scope| {
        let handles: Vec<_> = std::iter::repeat_with(|| {
            scope.spawn(|| {
                let mut done = Vec::new();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break done;
                    };
                    done.push((index, map(item)));
                }
            })
        })
        .take(workers)
        .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Extracts the normalized text and test item byte ranges from a parsed tree.
pub fn code_of(file: &ra_ap_syntax::ast::SourceFile, text: &str) -> Code {
    Code {
        text: text.to_owned(),
        tests: test_ranges(file.syntax()),
    }
}

/// The byte ranges of the outermost items with a test attribute.
fn test_ranges(root: &ra_ap_syntax::SyntaxNode) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut walk = root.preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if attributes_of(&node) == AttrClass::Test {
            let range = node.text_range();
            ranges.push(usize::from(range.start())..usize::from(range.end()));
            walk.skip_subtree();
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(source: &str) -> Vec<Range<usize>> {
        with_parsed(source, Edition::CURRENT, |file, _| {
            test_ranges(file.syntax())
        })
        .unwrap_or_default()
    }

    #[test]
    fn a_test_item_and_an_inner_test_attribute_give_a_range() {
        let source = "fn a() {}\n#[cfg(test)]\nmod t { fn b() {} }\n";
        assert_eq!(ranges(source), vec![10..42]);
        assert_eq!(ranges("#![cfg(test)]\nfn a() {}\n"), vec![0..24]);
        assert_eq!(
            ranges("#[cfg(not(test))]\nfn a() {}\n"),
            Vec::<Range<usize>>::new()
        );
    }

    #[test]
    fn the_parallel_map_keeps_the_order_of_the_items() {
        let items: Vec<usize> = (0..1000).collect();
        let mapped = parallel_map(&items, |item| item * 2);
        assert_eq!(
            mapped,
            items.iter().map(|item| item * 2).collect::<Vec<_>>()
        );
        assert!(parallel_map(&[] as &[usize], |item| *item).is_empty());
    }

    #[test]
    fn an_allowed_path_gets_slashes_and_loses_dot_parts() {
        assert_eq!(normalize("./crates\\a//b.rs"), "crates/a/b.rs");
    }
}
