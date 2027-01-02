//! Anti-gaming weakening signal detection for `audit`.
//!
//! Compares base commit blobs against head files to detect changes that weaken
//! tests, raise thresholds, add suppressions, relax policy, or remove CI
//! security checks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ra_ap_syntax::ast::{self, HasAttrs, HasModuleItem, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode};
use serde::Serialize;
use toml_edit::{DocumentMut, Item, TableLike, Value};

use crate::attrs::attr_body;
use crate::error::CliError;
use crate::parse::{Edition, with_parsed};
use crate::registry::{DefaultLevel, RULES};
use crate::structure::git as size_git;
use crate::structure::source::LineIndex;
use crate::suppress::Markers;

/// A category of weakening signal detected between base and head.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    clap::ValueEnum,
    Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum WeakeningKind {
    /// Arm every weakening kind.
    All,
    /// A test was removed, marked `#[ignore]`, lost assertions, or a test file was deleted.
    TestWeakened,
    /// A numeric limit was raised or a rule severity was relaxed.
    ThresholdLowered,
    /// A `fallow-ignore` comment or config ignore/allow entry was added.
    SuppressionAdded,
    /// A config change disabled or relaxed a gate, check, or boundary rule.
    PolicyRelaxed,
    /// A CI workflow removed a security or fallow check step.
    SecurityCheckRemoved,
}

impl WeakeningKind {
    /// The wire spelling of the kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::TestWeakened => "test-weakened",
            Self::ThresholdLowered => "threshold-lowered",
            Self::SuppressionAdded => "suppression-added",
            Self::PolicyRelaxed => "policy-relaxed",
            Self::SecurityCheckRemoved => "security-check-removed",
        }
    }

    /// True when `armed` enables this weakening kind.
    pub fn is_armed(self, armed: &[Self]) -> bool {
        armed.contains(&Self::All) || armed.contains(&self)
    }
}

/// One detected weakening signal in a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct WeakeningSignal {
    /// The weakening category.
    pub kind: WeakeningKind,
    /// Workspace-relative file path.
    pub path: String,
    /// One-based line number, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Short factual description of what weakened.
    pub detail: String,
}

/// Inputs for weakening detection between base and head.
pub(super) struct Inputs<'a> {
    /// Original git workspace root for reading base blobs.
    pub git_root: &'a Path,
    /// Root directory containing head files (working tree or staged tree).
    pub head_root: &'a Path,
    /// Resolved base commit SHA.
    pub base_sha: &'a str,
    /// Changed files (new paths, including deleted paths).
    pub changed: &'a BTreeSet<String>,
    /// Map from head path to base path for renamed files.
    pub renames: &'a BTreeMap<String, String>,
}

/// Detects weakening signals across all changed files.
pub(super) fn detect(inputs: &Inputs<'_>) -> Result<Vec<WeakeningSignal>, CliError> {
    let relevant: Vec<(&str, &str)> = inputs
        .changed
        .iter()
        .filter_map(|path| {
            let old = inputs
                .renames
                .get(path)
                .map_or(path.as_str(), String::as_str);
            (is_relevant_path(path) || is_relevant_path(old)).then_some((path.as_str(), old))
        })
        .collect();
    if relevant.is_empty() {
        return Ok(Vec::new());
    }

    let specs: Vec<String> = relevant
        .iter()
        .map(|(_, old)| format!("{}:./{old}", inputs.base_sha))
        .collect();
    let spec_refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    let base_blobs = size_git::blobs(inputs.git_root, None, &spec_refs)?;

    let mut signals = Vec::new();
    for ((path, old), base_text) in relevant.iter().zip(base_blobs) {
        if is_relevant_path(path) {
            let head_text = fs::read_to_string(inputs.head_root.join(path)).ok();
            inspect_file(
                path,
                base_text.as_deref(),
                head_text.as_deref(),
                &mut signals,
            );
        } else if is_relevant_path(old) {
            // A relevant file renamed to a non-relevant path (e.g. `tests/a.rs`
            // -> `tests/a.rs.bak`) counts as removing the old file.
            inspect_file(old, base_text.as_deref(), None, &mut signals);
        }
    }

    signals.sort_by(|a, b| {
        (&a.path, a.line, a.kind, &a.detail).cmp(&(&b.path, b.line, b.kind, &b.detail))
    });
    signals.dedup();
    Ok(signals)
}

fn is_relevant_path(path: &str) -> bool {
    is_rust_path(path) || is_cargo_toml(path) || is_ci_workflow(path)
}

fn is_rust_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

fn is_cargo_toml(path: &str) -> bool {
    path == "Cargo.toml" || path.ends_with("/Cargo.toml")
}

fn is_integration_test_file(path: &str) -> bool {
    is_rust_path(path) && (path.starts_with("tests/") || path.contains("/tests/"))
}

fn is_ci_workflow(path: &str) -> bool {
    if path == ".gitlab-ci.yml" {
        return true;
    }
    let in_workflows = path.starts_with(".github/workflows/");
    let is_yaml = Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml"));
    in_workflows && is_yaml
}

fn inspect_file(
    path: &str,
    base_text: Option<&str>,
    head_text: Option<&str>,
    signals: &mut Vec<WeakeningSignal>,
) {
    if is_rust_path(path) {
        detect_rust_test_weakening(path, base_text, head_text, signals);
        detect_suppression_comments(path, base_text, head_text, false, signals);
    } else if is_cargo_toml(path) {
        detect_suppression_comments(path, base_text, head_text, true, signals);
        detect_manifest_weakening(path, base_text, head_text, signals);
    } else if is_ci_workflow(path) {
        detect_ci_security_removal(path, base_text, head_text, signals);
    }
}

/// Summary of one Rust test function extracted from the syntax tree.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TestFn {
    /// Scoped name (module path + function name).
    scoped_name: String,
    /// One-based line of the function definition.
    line: usize,
    /// True when the function has `#[ignore]` or `#[cfg_attr(..., ignore)]`.
    ignored: bool,
    /// Assertion count (assertion macros plus `#[should_panic]`).
    assertions: usize,
}

fn detect_rust_test_weakening(
    path: &str,
    base_text: Option<&str>,
    head_text: Option<&str>,
    signals: &mut Vec<WeakeningSignal>,
) {
    let Some(base_src) = base_text else {
        return;
    };
    let Some(head_src) = head_text else {
        detect_deleted_rust_tests(path, base_src, signals);
        return;
    };

    let base_tests = extract_tests(base_src);
    if base_tests.is_empty() {
        return;
    }
    let head_tests = extract_tests(head_src);

    let mut base_groups: BTreeMap<&str, Vec<&TestFn>> = BTreeMap::new();
    for test in &base_tests {
        base_groups
            .entry(test.scoped_name.as_str())
            .or_default()
            .push(test);
    }
    let mut head_groups: BTreeMap<&str, Vec<&TestFn>> = BTreeMap::new();
    for test in &head_tests {
        head_groups
            .entry(test.scoped_name.as_str())
            .or_default()
            .push(test);
    }

    for (name, base_list) in base_groups {
        let head_list = head_groups.get(name).map_or(&[][..], Vec::as_slice);
        compare_test_group(path, &base_list, head_list, signals);
    }
}

/// Compares all test functions sharing one scoped name (e.g. `#[cfg(unix)]`
/// and `#[cfg(windows)]` twins). Exact unchanged twins cancel out first so
/// duplicate names with different assertion counts never false-positive.
fn compare_test_group(
    path: &str,
    base_list: &[&TestFn],
    head_list: &[&TestFn],
    signals: &mut Vec<WeakeningSignal>,
) {
    let mut head_used = vec![false; head_list.len()];
    let mut unmatched_base = Vec::new();
    for &base in base_list {
        if let Some(pos) = head_list.iter().enumerate().position(|(idx, head)| {
            !head_used[idx] && head.ignored == base.ignored && head.assertions == base.assertions
        }) {
            head_used[pos] = true;
        } else {
            unmatched_base.push(base);
        }
    }
    let remaining_head: Vec<&TestFn> = head_list
        .iter()
        .enumerate()
        .filter(|(idx, _)| !head_used[*idx])
        .map(|(_, head)| *head)
        .collect();

    for (idx, base) in unmatched_base.into_iter().enumerate() {
        let Some(&head) = remaining_head.get(idx) else {
            signals.push(WeakeningSignal {
                kind: WeakeningKind::TestWeakened,
                path: path.to_owned(),
                line: Some(base.line),
                detail: format!("removed test `{}`", base.scoped_name),
            });
            continue;
        };
        if !base.ignored && head.ignored {
            signals.push(WeakeningSignal {
                kind: WeakeningKind::TestWeakened,
                path: path.to_owned(),
                line: Some(head.line),
                detail: format!("added `#[ignore]` to test `{}`", head.scoped_name),
            });
        }
        if head.assertions < base.assertions {
            signals.push(WeakeningSignal {
                kind: WeakeningKind::TestWeakened,
                path: path.to_owned(),
                line: Some(head.line),
                detail: format!(
                    "test `{}` assertions dropped from {} to {}",
                    head.scoped_name, base.assertions, head.assertions
                ),
            });
        }
    }
}

fn detect_deleted_rust_tests(path: &str, base_src: &str, signals: &mut Vec<WeakeningSignal>) {
    let base_tests = extract_tests(base_src);
    if base_tests.is_empty() {
        return;
    }
    if is_integration_test_file(path) {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::TestWeakened,
            path: path.to_owned(),
            line: None,
            detail: format!("removed integration test file `{path}`"),
        });
        return;
    }
    for test in base_tests {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::TestWeakened,
            path: path.to_owned(),
            line: None,
            detail: format!("removed test `{}` (file deleted)", test.scoped_name),
        });
    }
}

fn extract_tests(source: &str) -> Vec<TestFn> {
    with_parsed(source, Edition::CURRENT, |parsed, text| {
        let index = LineIndex::new(text);
        let mut tests = Vec::new();
        let mut scope = Vec::new();
        collect_tests_in_items(parsed.items(), &index, &mut scope, &mut tests);
        tests
    })
    .unwrap_or_default()
}

fn collect_tests_in_items(
    items: impl Iterator<Item = ast::Item>,
    index: &LineIndex,
    scope: &mut Vec<String>,
    out: &mut Vec<TestFn>,
) {
    for item in items {
        match item {
            ast::Item::Fn(func) => {
                if let Some(test) = inspect_test_fn(&func, index, scope) {
                    out.push(test);
                }
            }
            ast::Item::Module(module) => {
                let name = module
                    .name()
                    .map_or_else(|| "<mod>".to_owned(), |n| n.text().to_string());
                if let Some(list) = module.item_list() {
                    scope.push(name);
                    collect_tests_in_items(list.items(), index, scope, out);
                    scope.pop();
                }
            }
            _ => {}
        }
    }
}

fn inspect_test_fn(func: &ast::Fn, index: &LineIndex, scope: &[String]) -> Option<TestFn> {
    let mut is_test = false;
    let mut ignored = false;
    let mut should_panic = false;
    for attr in func.attrs() {
        if is_cfg_attr_ignore(&attr) {
            ignored = true;
            continue;
        }
        let Some(path) = attr.path() else {
            continue;
        };
        let segments: Vec<String> = path
            .segments()
            .filter_map(|seg| seg.name_ref().map(|n| n.text().to_string()))
            .collect();
        if is_test_attr(&segments) {
            is_test = true;
        }
        if segments.as_slice() == ["ignore"] {
            ignored = true;
        }
        if segments.as_slice() == ["should_panic"] {
            should_panic = true;
        }
    }
    if !is_test {
        return None;
    }
    let name = func.name()?.text().to_string();
    let scoped_name = if scope.is_empty() {
        name
    } else {
        format!("{}::{name}", scope.join("::"))
    };
    let offset = func.name().map_or_else(
        || func.syntax().text_range().start(),
        |n| n.syntax().text_range().start(),
    );
    let line = usize::try_from(index.position(offset).0).unwrap_or(1);
    let body_assertions = func
        .body()
        .map_or(0, |body| count_assertions(body.syntax()));
    let assertions = body_assertions + usize::from(should_panic);
    Some(TestFn {
        scoped_name,
        line,
        ignored,
        assertions,
    })
}

fn is_cfg_attr_ignore(attr: &ast::Attr) -> bool {
    let body = attr_body(attr);
    let Some(inner) = body
        .strip_prefix("cfg_attr(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    let Some((_, attrs)) = inner.split_once(',') else {
        return false;
    };
    attrs
        .split(',')
        .any(|part| part == "ignore" || part.starts_with("ignore="))
}

fn is_test_attr(segments: &[String]) -> bool {
    match segments {
        [single] => matches!(single.as_str(), "test" | "rstest"),
        [.., last] => last == "test",
        [] => false,
    }
}

fn count_assertions(body: &SyntaxNode) -> usize {
    body.descendants()
        .filter_map(ast::MacroCall::cast)
        .filter(|call| {
            call.path()
                .and_then(|path| path.segment())
                .and_then(|seg| seg.name_ref())
                .is_some_and(|name| is_assertion_macro(name.text()))
        })
        .count()
}

fn is_assertion_macro(name: &str) -> bool {
    matches!(
        name,
        "assert"
            | "assert_eq"
            | "assert_ne"
            | "debug_assert"
            | "debug_assert_eq"
            | "debug_assert_ne"
            | "assert_matches"
            | "matches"
            | "panic"
    )
}

fn detect_suppression_comments(
    path: &str,
    base_text: Option<&str>,
    head_text: Option<&str>,
    is_toml: bool,
    signals: &mut Vec<WeakeningSignal>,
) {
    let Some(head_src) = head_text else {
        return;
    };
    let parse = |text: &str| {
        if is_toml {
            Markers::of_toml(text)
        } else {
            Markers::of_rust(text)
        }
    };
    let head_markers = parse(head_src).markers;
    if head_markers.is_empty() {
        return;
    }
    let mut base_counts: BTreeMap<(bool, Vec<String>), usize> = BTreeMap::new();
    if let Some(base_src) = base_text {
        for marker in parse(base_src).markers {
            *base_counts
                .entry((marker.covers.is_some(), marker.kinds))
                .or_default() += 1;
        }
    }
    for marker in head_markers {
        let key = (marker.covers.is_some(), marker.kinds.clone());
        if let Some(count) = base_counts.get_mut(&key)
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        let kind_label = if marker.kinds.is_empty() {
            "all".to_owned()
        } else {
            marker.kinds.join(", ")
        };
        let scope = if marker.covers.is_some() {
            "fallow-ignore-next-line"
        } else {
            "fallow-ignore-file"
        };
        signals.push(WeakeningSignal {
            kind: WeakeningKind::SuppressionAdded,
            path: path.to_owned(),
            line: usize::try_from(marker.line).ok(),
            detail: format!("added `{scope}` suppression ({kind_label})"),
        });
    }
}

fn detect_manifest_weakening(
    path: &str,
    base_text: Option<&str>,
    head_text: Option<&str>,
    signals: &mut Vec<WeakeningSignal>,
) {
    let Some(head_src) = head_text else {
        return;
    };
    let Ok(head_doc) = head_src.parse::<DocumentMut>() else {
        return;
    };
    let base_doc = base_text.and_then(|src| src.parse::<DocumentMut>().ok());

    // Member or root package `[package.metadata.fallow.deps] ignored`.
    let base_pkg = base_doc
        .as_ref()
        .and_then(|d| metadata_fallow(d, "package"));
    let head_pkg = metadata_fallow(&head_doc, "package");
    if let Some(head_tbl) = head_pkg {
        detect_added_list_entries(
            path,
            subtable(base_pkg, "deps"),
            subtable(Some(head_tbl), "deps"),
            "ignored",
            "package.metadata.fallow.deps.ignored",
            signals,
        );
    }

    if path != "Cargo.toml" {
        return;
    }

    let base_fallow = base_doc
        .as_ref()
        .and_then(|d| metadata_fallow(d, "workspace"));
    let head_fallow = metadata_fallow(&head_doc, "workspace");

    if let Some(head_tbl) = head_fallow {
        detect_threshold_changes(path, base_fallow, head_tbl, signals);
        detect_rule_relaxations(path, base_fallow, head_tbl, signals);
        detect_config_suppressions(path, base_fallow, head_tbl, signals);
        detect_policy_relaxations(path, base_fallow, head_tbl, signals);
    } else if base_fallow.is_some() {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::PolicyRelaxed,
            path: path.to_owned(),
            line: None,
            detail: "removed `[workspace.metadata.fallow]` configuration table".to_owned(),
        });
    }
}

fn metadata_fallow<'a>(doc: &'a DocumentMut, root_key: &str) -> Option<&'a dyn TableLike> {
    doc.get(root_key)?
        .as_table_like()?
        .get("metadata")?
        .as_table_like()?
        .get("fallow")?
        .as_table_like()
}

fn subtable<'a>(table: Option<&'a dyn TableLike>, key: &str) -> Option<&'a dyn TableLike> {
    table?.get(key)?.as_table_like()
}

fn get_f64(table: Option<&dyn TableLike>, key: &str) -> Option<f64> {
    let value = table?.get(key)?.as_value()?;
    match value {
        Value::Integer(int) => i32::try_from(*int.value()).ok().map(f64::from),
        Value::Float(flt) => Some(*flt.value()),
        _ => None,
    }
}

fn get_bool(table: Option<&dyn TableLike>, key: &str) -> Option<bool> {
    table?.get(key)?.as_value()?.as_bool()
}

fn get_str<'a>(table: Option<&'a dyn TableLike>, key: &str) -> Option<&'a str> {
    table?.get(key)?.as_value()?.as_str()
}

fn get_string_array(table: Option<&dyn TableLike>, key: &str) -> Vec<String> {
    table
        .and_then(|t| t.get(key))
        .and_then(Item::as_value)
        .and_then(Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn detect_threshold_changes(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    const HEALTH_LIMITS: &[(&str, f64)] = &[
        ("max-cyclomatic", 20.0),
        ("max-cognitive", 15.0),
        ("max-file-lines", 2000.0),
    ];
    let base_health = subtable(base, "health");
    let head_health = subtable(Some(head), "health");
    for &(key, default) in HEALTH_LIMITS {
        let base_val = get_f64(base_health, key).unwrap_or(default);
        let head_val = get_f64(head_health, key).unwrap_or(default);
        check_raised_limit(path, "health", key, base_val, head_val, signals);
    }
    let base_fn_lines = get_f64(base_health, "max-function-lines")
        .or_else(|| get_f64(base_health, "max-unit-size"))
        .unwrap_or(60.0);
    let head_fn_lines = get_f64(head_health, "max-function-lines")
        .or_else(|| get_f64(head_health, "max-unit-size"))
        .unwrap_or(60.0);
    check_raised_limit(
        path,
        "health",
        "max-function-lines",
        base_fn_lines,
        head_fn_lines,
        signals,
    );

    let base_crap = get_f64(base_health, "max-crap").unwrap_or(30.0);
    let head_crap = get_f64(head_health, "max-crap").unwrap_or(30.0);
    if base_crap > 0.0 && head_crap == 0.0 {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::ThresholdLowered,
            path: path.to_owned(),
            line: None,
            detail: format!("disabled `health.max-crap` (was {base_crap}, now 0)"),
        });
    } else if head_crap > base_crap {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::ThresholdLowered,
            path: path.to_owned(),
            line: None,
            detail: format!("raised `health.max-crap` from {base_crap} to {head_crap}"),
        });
    }

    const DUP_LIMITS: &[(&str, f64)] = &[
        ("min-tokens", 50.0),
        ("min-lines", 5.0),
        ("min-occurrences", 2.0),
    ];
    let base_dup = subtable(base, "duplication");
    let head_dup = subtable(Some(head), "duplication");
    for &(key, default) in DUP_LIMITS {
        let base_val = get_f64(base_dup, key).unwrap_or(default);
        let head_val = get_f64(head_dup, key).unwrap_or(default);
        check_raised_limit(path, "duplication", key, base_val, head_val, signals);
    }
    if let Some(base_val) = get_f64(base_dup, "threshold") {
        match get_f64(head_dup, "threshold") {
            None => signals.push(WeakeningSignal {
                kind: WeakeningKind::ThresholdLowered,
                path: path.to_owned(),
                line: None,
                detail: format!("removed `duplication.threshold` limit (was {base_val})"),
            }),
            Some(head_val) if head_val > base_val => signals.push(WeakeningSignal {
                kind: WeakeningKind::ThresholdLowered,
                path: path.to_owned(),
                line: None,
                detail: format!("raised `duplication.threshold` from {base_val} to {head_val}"),
            }),
            _ => {}
        }
    }
}

fn check_raised_limit(
    path: &str,
    section: &str,
    key: &str,
    base_val: f64,
    head_val: f64,
    signals: &mut Vec<WeakeningSignal>,
) {
    if head_val > base_val {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::ThresholdLowered,
            path: path.to_owned(),
            line: None,
            detail: format!("raised `{section}.{key}` from {base_val} to {head_val}"),
        });
    }
}

fn severity_rank(level: &str) -> Option<u8> {
    match level.trim().to_ascii_lowercase().as_str() {
        "off" => Some(0),
        "warn" | "warning" => Some(1),
        "error" => Some(2),
        _ => None,
    }
}

fn default_rule_rank(rule_id: &str) -> u8 {
    RULES
        .iter()
        .find(|row| row.id == rule_id || row.legacy_id == Some(rule_id))
        .map_or(2, |row| match row.level {
            DefaultLevel::Error => 2,
            DefaultLevel::Warn => 1,
        })
}

const fn rank_label(rank: u8) -> &'static str {
    match rank {
        0 => "off",
        1 => "warn",
        _ => "error",
    }
}

fn detect_rule_relaxations(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    let base_rules = subtable(base, "rules");
    let head_rules = subtable(Some(head), "rules");
    let mut keys = BTreeSet::new();
    if let Some(tbl) = base_rules {
        for (rule, _) in tbl.iter() {
            keys.insert(rule.to_owned());
        }
    }
    if let Some(tbl) = head_rules {
        for (rule, _) in tbl.iter() {
            keys.insert(rule.to_owned());
        }
    }
    for rule in keys {
        let base_level = get_str(base_rules, &rule);
        let head_level = get_str(head_rules, &rule);
        let default_rank = default_rule_rank(&rule);
        let base_rank = base_level.and_then(severity_rank).unwrap_or(default_rank);
        let head_rank = head_level.and_then(severity_rank).unwrap_or(default_rank);
        if head_rank < base_rank {
            let from = base_level.unwrap_or_else(|| rank_label(base_rank));
            let to = head_level.unwrap_or_else(|| rank_label(head_rank));
            signals.push(WeakeningSignal {
                kind: WeakeningKind::ThresholdLowered,
                path: path.to_owned(),
                line: None,
                detail: format!("relaxed rule `{rule}` from `{from}` to `{to}`"),
            });
        }
    }
}

fn detect_added_list_entries(
    path: &str,
    base: Option<&dyn TableLike>,
    head: Option<&dyn TableLike>,
    key: &str,
    label: &str,
    signals: &mut Vec<WeakeningSignal>,
) {
    let base_items: BTreeSet<String> = get_string_array(base, key).into_iter().collect();
    for item in get_string_array(head, key) {
        if !base_items.contains(&item) {
            signals.push(WeakeningSignal {
                kind: WeakeningKind::SuppressionAdded,
                path: path.to_owned(),
                line: None,
                detail: format!("added `{item}` to `{label}`"),
            });
        }
    }
}

fn detect_config_suppressions(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    const IGNORE_LISTS: &[(&str, &str)] = &[
        ("deps", "ignored"),
        ("files", "exclude"),
        ("visibility", "exclude-crates"),
        ("visibility", "public-crates"),
        ("health", "exclude"),
        ("duplication", "exclude"),
    ];
    for &(section, key) in IGNORE_LISTS {
        let label = format!("{section}.{key}");
        detect_added_list_entries(
            path,
            subtable(base, section),
            subtable(Some(head), section),
            key,
            &label,
            signals,
        );
    }
    detect_boundary_allow_additions(path, base, head, signals);
}

fn boundary_rule_tables<'a>(
    bounds: Option<&'a dyn TableLike>,
    array_key: &str,
) -> Vec<&'a dyn TableLike> {
    let Some(item) = bounds.and_then(|t| t.get(array_key)) else {
        return Vec::new();
    };
    if let Some(tables) = item.as_array_of_tables() {
        return tables.iter().map(|t| t as &dyn TableLike).collect();
    }
    if let Some(arr) = item.as_value().and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(|v| v.as_inline_table().map(|t| t as &dyn TableLike))
            .collect();
    }
    Vec::new()
}

fn detect_boundary_allow_additions(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    let base_bounds = subtable(base, "boundaries");
    let Some(head_bounds) = subtable(Some(head), "boundaries") else {
        return;
    };
    for (array_key, field) in [
        ("crates", "allow"),
        ("modules", "allow"),
        ("items", "allow-via"),
        ("sources", "exclude"),
    ] {
        let base_count: usize = boundary_rule_tables(base_bounds, array_key)
            .into_iter()
            .map(|entry| get_string_array(Some(entry), field).len())
            .sum();
        let head_count: usize = boundary_rule_tables(Some(head_bounds), array_key)
            .into_iter()
            .map(|entry| get_string_array(Some(entry), field).len())
            .sum();
        if head_count > base_count {
            signals.push(WeakeningSignal {
                kind: WeakeningKind::SuppressionAdded,
                path: path.to_owned(),
                line: None,
                detail: format!(
                    "added entries to `boundaries.{array_key}.{field}` ({base_count} -> {head_count})"
                ),
            });
        }
    }
}

fn detect_policy_relaxations(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    if get_str(base, "baseline").is_none() && get_str(Some(head), "baseline").is_some() {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::PolicyRelaxed,
            path: path.to_owned(),
            line: None,
            detail: "added `baseline` in `[workspace.metadata.fallow]`".to_owned(),
        });
    }
    let base_dup = subtable(base, "duplication");
    let head_dup = subtable(Some(head), "duplication");
    if !get_bool(base_dup, "production").unwrap_or(false)
        && get_bool(head_dup, "production").unwrap_or(false)
    {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::PolicyRelaxed,
            path: path.to_owned(),
            line: None,
            detail: "enabled `duplication.production = true` (skips test code)".to_owned(),
        });
    }
    if !get_bool(base_dup, "skip-local").unwrap_or(false)
        && get_bool(head_dup, "skip-local").unwrap_or(false)
    {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::PolicyRelaxed,
            path: path.to_owned(),
            line: None,
            detail: "enabled `duplication.skip-local = true`".to_owned(),
        });
    }
    let base_policy = get_str(subtable(base, "health"), "cyclomatic-policy").unwrap_or("standard");
    let head_policy =
        get_str(subtable(Some(head), "health"), "cyclomatic-policy").unwrap_or("standard");
    if base_policy == "standard" && head_policy != "standard" {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::PolicyRelaxed,
            path: path.to_owned(),
            line: None,
            detail: format!(
                "relaxed `health.cyclomatic-policy` from `{base_policy}` to `{head_policy}`"
            ),
        });
    }
    detect_visibility_kinds_relaxation(path, base, head, signals);
    detect_removed_boundary_rules(path, base, head, signals);
}

fn detect_visibility_kinds_relaxation(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    let base_kinds = get_string_array(subtable(base, "visibility"), "kinds");
    let head_kinds = get_string_array(subtable(Some(head), "visibility"), "kinds");
    if head_kinds.is_empty() {
        return;
    }
    let narrowed = if base_kinds.is_empty() {
        true
    } else {
        base_kinds.iter().any(|kind| !head_kinds.contains(kind))
    };
    if narrowed {
        signals.push(WeakeningSignal {
            kind: WeakeningKind::PolicyRelaxed,
            path: path.to_owned(),
            line: None,
            detail: "narrowed `visibility.kinds` in `[workspace.metadata.fallow]`".to_owned(),
        });
    }
}

fn detect_removed_boundary_rules(
    path: &str,
    base: Option<&dyn TableLike>,
    head: &dyn TableLike,
    signals: &mut Vec<WeakeningSignal>,
) {
    let Some(base_bounds) = subtable(base, "boundaries") else {
        return;
    };
    let head_bounds = subtable(Some(head), "boundaries");
    for key in ["crates", "modules", "sources", "items", "reexports", "cfg"] {
        let base_len = boundary_rule_tables(Some(base_bounds), key).len();
        let head_len = boundary_rule_tables(head_bounds, key).len();
        if head_len < base_len {
            signals.push(WeakeningSignal {
                kind: WeakeningKind::PolicyRelaxed,
                path: path.to_owned(),
                line: None,
                detail: format!(
                    "removed rule(s) from `boundaries.{key}` ({base_len} -> {head_len})"
                ),
            });
        }
    }
}

fn detect_ci_security_removal(
    path: &str,
    base_text: Option<&str>,
    head_text: Option<&str>,
    signals: &mut Vec<WeakeningSignal>,
) {
    const CHECKS: &[(&str, &[&str])] = &[
        ("cargo fallow", &["cargo fallow", "cargo-fallow"]),
        ("cargo audit", &["cargo audit", "cargo-audit"]),
        ("cargo deny", &["cargo deny", "cargo-deny"]),
        ("codeql", &["codeql", "github/codeql-action"]),
    ];
    let Some(base_src) = base_text else {
        return;
    };
    let head_src = head_text.unwrap_or("");
    for &(label, patterns) in CHECKS {
        let base_count = count_ci_matches(base_src, patterns);
        let head_count = count_ci_matches(head_src, patterns);
        if base_count > 0 && head_count < base_count {
            let detail = if head_text.is_none() {
                format!("removed CI workflow containing `{label}`")
            } else {
                format!("removed `{label}` check from CI workflow")
            };
            signals.push(WeakeningSignal {
                kind: WeakeningKind::SecurityCheckRemoved,
                path: path.to_owned(),
                line: None,
                detail,
            });
        }
    }
}

fn count_ci_matches(text: &str, patterns: &[&str]) -> usize {
    text.lines()
        .map(strip_yaml_comment)
        .filter(|line| !line.trim().is_empty())
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            patterns.iter().any(|pattern| lower.contains(pattern))
        })
        .count()
}

/// Strips a YAML `#` comment outside single or double quotes.
fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_space = true;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_space => return &line[..idx],
            _ => {}
        }
        prev_space = ch.is_whitespace();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_test_removal_ignore_cfg_attr_ignore_and_dropped_assertions() {
        let base = r"
#[test]
fn keeps_ok() {
    assert_eq!(1, 1);
}

#[test]
fn gets_ignored() {
    assert!(true);
}

#[test]
fn gets_cfg_ignored() {
    assert!(true);
}

#[test]
fn loses_assert() {
    assert_eq!(1, 1);
    assert_ne!(1, 2);
}

#[tokio::test]
async fn gets_removed() {
    assert!(true);
}
";
        let head = r"
#[test]
fn keeps_ok() {
    assert_eq!(1, 1);
}

#[test]
#[ignore]
fn gets_ignored() {
    assert!(true);
}

#[test]
#[cfg_attr(unix, ignore)]
fn gets_cfg_ignored() {
    assert!(true);
}

#[test]
fn loses_assert() {
    assert_eq!(1, 1);
}
";
        let mut signals = Vec::new();
        detect_rust_test_weakening("src/lib.rs", Some(base), Some(head), &mut signals);
        assert_eq!(signals.len(), 4, "{signals:?}");
        assert!(
            signals
                .iter()
                .all(|s| s.kind == WeakeningKind::TestWeakened)
        );
        assert!(signals.iter().any(|s| s.detail.contains("gets_ignored")));
        assert!(
            signals
                .iter()
                .any(|s| s.detail.contains("gets_cfg_ignored"))
        );
        assert!(signals.iter().any(|s| s.detail.contains("loses_assert")));
        assert!(signals.iter().any(|s| s.detail.contains("gets_removed")));
    }

    #[test]
    fn duplicate_cfg_tests_do_not_false_positive_when_unchanged() {
        let src = r"
#[cfg(unix)]
#[test]
fn platform_check() {
    assert_eq!(1, 1);
}

#[cfg(windows)]
#[test]
fn platform_check() {
    assert_eq!(1, 1);
    assert_ne!(1, 2);
}
";
        let mut signals = Vec::new();
        detect_rust_test_weakening("src/lib.rs", Some(src), Some(src), &mut signals);
        assert!(signals.is_empty(), "{signals:?}");
    }

    #[test]
    fn detects_manifest_real_keys_deleted_stricter_limits_and_inline_tables() {
        let base = r#"
[workspace]
members = ["app"]

[workspace.metadata.fallow.health]
max-cognitive = 5

[workspace.metadata.fallow.rules]
code-duplication = "error"
"#;
        let head = r#"
[workspace]
members = ["app"]

[workspace.metadata.fallow]
baseline = "baseline.json"
health = { cyclomatic-policy = "flat-match" }
duplication = { production = true, skip-local = true }
deps = { ignored = ["serde"] }
visibility = { exclude-crates = ["app"] }
"#;
        let mut signals = Vec::new();
        detect_manifest_weakening("Cargo.toml", Some(base), Some(head), &mut signals);
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::ThresholdLowered
                    && s.detail.contains("max-cognitive")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::ThresholdLowered
                    && s.detail.contains("code-duplication")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::SuppressionAdded && s.detail.contains("serde")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::SuppressionAdded
                    && s.detail.contains("exclude-crates")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::PolicyRelaxed && s.detail.contains("baseline")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::PolicyRelaxed
                    && s.detail.contains("duplication.production")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::PolicyRelaxed && s.detail.contains("skip-local")),
            "{signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|s| s.kind == WeakeningKind::PolicyRelaxed
                    && s.detail.contains("cyclomatic-policy")),
            "{signals:?}"
        );
    }

    #[test]
    fn detects_ci_security_step_removal_and_ignores_yaml_comments() {
        let base = "jobs:\n  ci:\n    steps:\n      - run: cargo audit\n      - run: cargo test # mentions cargo deny\n";
        let head = "jobs:\n  ci:\n    steps:\n      - run: cargo test\n";
        let mut signals = Vec::new();
        detect_ci_security_removal(
            ".github/workflows/ci.yml",
            Some(base),
            Some(head),
            &mut signals,
        );
        assert_eq!(signals.len(), 1, "{signals:?}");
        assert!(signals[0].detail.contains("cargo audit"));
    }
}
