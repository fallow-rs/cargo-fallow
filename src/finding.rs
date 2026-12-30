//! The finding shape that each check shares, and the CodeClimate output.
//!
//! [`Severity`], [`Action`] and the hash of a finding id come from
//! `fallow-report-protocol`. [`Finding`] and [`Location`] are types of this
//! module, because their members differ from the types of that crate: `id` and
//! `check` here, `finding_id` and `analysis` there. `column` here is a
//! one-based character, and `col` there is a zero-based byte offset.

use std::collections::BTreeMap;

pub use fallow_report_protocol::{Action, Severity, fnv1a64_parts_hex as fingerprint};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The prefix of a CodeClimate `check_name`, the same as in fallow.
const CHECK_NAME_PREFIX: &str = "fallow/";

/// The SARIF level of a severity. The level does not depend on a gate, the
/// same as in fallow.
pub const fn sarif_level(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warn => "warning",
        // SARIF has no `info` level. No rule of this tool has this severity.
        _ => "note",
    }
}

/// The CodeClimate category of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// Code or a dependency that can hide a defect.
    BugRisk,
    /// Code that is harder to read than necessary.
    Clarity,
    /// A large or complex unit.
    Complexity,
    /// Copied code.
    Duplication,
    /// Code that can let an attacker in.
    Security,
}

impl Category {
    /// The CodeClimate spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BugRisk => "Bug Risk",
            Self::Clarity => "Clarity",
            Self::Complexity => "Complexity",
            Self::Duplication => "Duplication",
            Self::Security => "Security",
        }
    }
}

/// The CodeClimate severity of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Impact {
    /// `minor`.
    Minor,
    /// `major`.
    Major,
    /// `critical`.
    Critical,
}

impl Impact {
    /// The CodeClimate spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minor => "minor",
            Self::Major => "major",
            Self::Critical => "critical",
        }
    }
}

/// A place in a file. Lines and columns start at 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Location {
    /// The path relative to the workspace root, with `/` separators.
    pub path: String,
    /// The first line, when the check knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The first column, in characters, when the check knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// The last line, when the place is a range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
}

impl Location {
    /// A place at a line and a column.
    pub fn at(path: impl Into<String>, line: u32, column: u32) -> Self {
        Self {
            path: path.into(),
            line: Some(line),
            column: Some(column),
            end_line: None,
        }
    }
}

type CheckName = &'static str;

/// One finding of one check. The field order is the wire order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Finding {
    /// A stable id: 16 hex digits of a hash of the check, the rule and the
    /// identity of the finding. A run on the same code gives the same id.
    pub id: String,
    /// The check that found it, for example `deps`.
    #[serde(deserialize_with = "check_name")]
    pub check: CheckName,
    /// The rule, for example `unused-dependency`.
    pub rule: String,
    /// The severity of the rule.
    pub severity: Severity,
    /// What is wrong.
    pub message: String,
    /// The main place.
    pub location: Location,
    /// The other places of the same finding, for example the other copies of
    /// a clone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_locations: Vec<Location>,
    /// The next steps.
    pub actions: Vec<Action>,
    /// The CodeClimate category.
    pub category: Category,
    /// The CodeClimate severity.
    pub impact: Impact,
    /// The parts of [`Draft::identity`], for a match that the id cannot give.
    #[serde(skip)]
    pub identity: Vec<String>,
    /// The owner of an item whose identity has no path.
    #[serde(skip)]
    pub owner: Option<Owner>,
    /// The same finding in each other crate that holds the file. The report shows
    /// only this finding, but each copy has the id that a saved baseline or the
    /// base commit of `audit` can have.
    #[serde(skip)]
    pub copies: Vec<Self>,
    /// The call that breaks a boundary rule.
    #[serde(skip)]
    pub call: Option<Call>,
}

/// A call and the expression in front of it, as tokens. A comment, a space and
/// a trailing comma do not count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Call {
    /// For example `a[0]` in `a[0].unwrap()`.
    pub receiver: String,
    /// For example `.unwrap()`. It is empty for a call that has no syntax tree,
    /// for example in a macro with a syntax of its own.
    pub text: String,
    /// The function that has the call, with its `impl` and its inline modules,
    /// and the `let` names of the closures around the call.
    pub function: String,
    /// The receiver and the text without the bodies of closures and without the
    /// contents of strings. For a call that has no syntax tree, the tokens
    /// around it.
    pub key: String,
    /// The strings of `key`.
    pub strings: String,
}

/// The place of an item that its identity does not give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The package. Two packages can have libraries with one name.
    pub package: String,
    /// The index of the module of the item in the module graph of the run. Each crate
    /// has its own modules. A library and a binary of one package can have one name, and
    /// two modules can include one file.
    pub module: usize,
    /// The item path from the module of its file.
    pub path_in_file: String,
    /// The number of the item among the items of the package with the same crate name,
    /// file, path and kind.
    pub twin: usize,
}

fn check_name<'de, D: serde::Deserializer<'de>>(input: D) -> Result<&'static str, D::Error> {
    let name = String::deserialize(input)?;
    crate::registry::RULES
        .iter()
        .map(|rule| rule.check)
        .find(|check| *check == name)
        .ok_or_else(|| serde::de::Error::custom("unknown check"))
}

/// The parts of a finding that the builder needs.
pub struct Draft<'a> {
    /// The check.
    pub check: &'static str,
    /// The rule.
    pub rule: &'a str,
    /// The severity.
    pub severity: Severity,
    /// The message.
    pub message: String,
    /// The main place.
    pub location: Location,
    /// The names that say what the finding is about. Use no line and no index:
    /// [`Finding::with_anchor`] tells two findings with one identity apart.
    pub identity: &'a [&'a str],
    /// The CodeClimate category.
    pub category: Category,
    /// The CodeClimate severity.
    pub impact: Impact,
}

/// The rule name in the hash of a finding id. A rule that had a snake_case
/// id keeps that form in the hash, so that the ids in a saved baseline still
/// match.
pub fn id_rule(rule: &str) -> &str {
    crate::registry::RULES
        .iter()
        .find(|row| row.id == rule)
        .and_then(|row| row.legacy_id)
        .unwrap_or(rule)
}

impl Finding {
    /// Builds a finding with its id, no related places and no actions.
    pub fn new(draft: Draft<'_>) -> Self {
        let mut parts = vec![draft.check, id_rule(draft.rule)];
        parts.extend_from_slice(draft.identity);
        Self {
            id: fingerprint(&parts),
            check: draft.check,
            rule: draft.rule.to_owned(),
            severity: draft.severity,
            message: draft.message,
            location: draft.location,
            related_locations: Vec::new(),
            actions: Vec::new(),
            category: draft.category,
            impact: draft.impact,
            owner: None,
            call: None,
            identity: draft.identity.iter().map(|&part| part.to_owned()).collect(),
            copies: Vec::new(),
        }
    }

    /// The finding with the code around it in its id, for example the function
    /// and the text of a call. `audit` compares only [`Self::identity`], so an
    /// edit of that code does not make an old finding new.
    #[must_use]
    pub fn with_anchor(mut self, anchor: &[&str]) -> Self {
        let mut parts = vec![self.id.as_str()];
        parts.extend_from_slice(anchor);
        self.id = fingerprint(&parts);
        self
    }

    /// The finding with its copies in the other crates that hold the file.
    #[must_use]
    pub fn with_copies(mut self, copies: Vec<Self>) -> Self {
        self.copies = copies;
        self
    }

    /// The finding in each crate that holds the file, the reported one first.
    pub fn in_each_crate(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.copies)
    }

    fn owners(&self) -> impl Iterator<Item = &Owner> {
        self.in_each_crate().filter_map(|copy| copy.owner.as_ref())
    }

    /// True when one module of a crate holds the items of both findings.
    pub fn shares_a_module(&self, other: &Self) -> bool {
        self.owners()
            .any(|owner| other.owners().any(|one| one.module == owner.module))
    }

    /// The finding of an item with this owner.
    #[must_use]
    pub fn with_owner(mut self, owner: Owner) -> Self {
        self.owner = Some(owner);
        self
    }

    /// The finding with these next steps.
    #[must_use]
    pub fn with_actions(mut self, actions: Vec<Action>) -> Self {
        self.actions = actions;
        self
    }

    /// The finding with these other places.
    #[must_use]
    pub fn with_related(mut self, related: Vec<Location>) -> Self {
        self.related_locations = related;
        self
    }

    /// The CodeClimate `check_name`: `fallow/` and the rule in kebab case.
    pub fn check_name(&self) -> String {
        format!("{CHECK_NAME_PREFIX}{}", self.rule.replace('_', "-"))
    }
}

/// The ids that a check gave. Two findings that nothing but their place tells
/// apart, for example two equal calls in one function, get two ids.
#[derive(Debug, Default)]
pub struct Ids(BTreeMap<String, usize>);

impl Ids {
    /// The finding with an id that no earlier finding has. Call it for the
    /// findings of a file in line order, and also for a finding that a comment
    /// hides. Of equal findings, only the later ones have their number in the
    /// id, so a new one takes the last number and the others keep their ids.
    #[must_use]
    pub fn unique(&mut self, mut finding: Finding) -> Finding {
        let count = self.0.entry(finding.id.clone()).or_default();
        if *count > 0 {
            finding.id = fingerprint(&[&finding.id, &count.to_string()]);
        }
        *count += 1;
        finding
    }
}

/// The findings as a CodeClimate report: a JSON array with one issue for each
/// finding.
pub fn codeclimate(findings: &[Finding]) -> Value {
    findings.iter().map(issue).collect()
}

fn issue(finding: &Finding) -> Value {
    let mut value = json!({
        "type": "issue",
        "check_name": finding.check_name(),
        "description": finding.message,
        "categories": [finding.category.as_str()],
        "severity": finding.impact.as_str(),
        "fingerprint": finding.id,
        "location": location(&finding.location),
    });
    if !finding.related_locations.is_empty() {
        value["other_locations"] = finding.related_locations.iter().map(location).collect();
    }
    value
}

fn location(place: &Location) -> Value {
    let begin = place.line.unwrap_or(1).max(1);
    let mut lines = json!({ "begin": begin });
    if let Some(end) = place.end_line {
        lines["end"] = json!(end.max(begin));
    }
    json!({ "path": place.path, "lines": lines })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft<'a>(identity: &'a [&'a str], location: Location) -> Draft<'a> {
        Draft {
            check: "deps",
            rule: "unused-dependency",
            severity: Severity::Error,
            message: "m".to_owned(),
            location,
            identity,
            category: Category::BugRisk,
            impact: Impact::Major,
        }
    }

    #[test]
    fn a_kebab_case_visibility_rule_keeps_the_id_of_its_snake_case_form() {
        let location = Location::at("src/lib.rs".to_owned(), 3, 1);
        let mut draft = draft(&["my_crate", "helper", "function"], location);
        draft.check = "visibility";
        draft.rule = "dead-public";
        let finding = Finding::new(draft);
        assert_eq!(finding.rule, "dead-public");
        assert_eq!(
            finding.id,
            fingerprint(&[
                "visibility",
                "dead_public",
                "my_crate",
                "helper",
                "function"
            ])
        );
    }

    #[test]
    fn a_new_finding_with_another_anchor_changes_no_other_id() {
        let place = Location::at("src/lib.rs", 1, 1);
        let finding = |anchor| Finding::new(draft(&["x"], place.clone())).with_anchor(&[anchor]);
        let ids = |anchors: &[&'static str]| -> Vec<String> {
            let mut ids = Ids::default();
            let unique = |anchor: &&'static str| ids.unique(finding(anchor)).id;
            anchors.iter().map(unique).collect()
        };
        let old = ids(&["b", "b"]);
        assert_ne!(old[0], old[1]);
        assert_eq!(ids(&["a", "b", "b"])[1..], old);
        assert_eq!(ids(&["b", "b", "b"])[..2], old);
    }

    #[test]
    fn fingerprint_is_fnv1a_with_a_separator_after_each_part() {
        // FNV-1a 64 of the single byte 0xff.
        assert_eq!(fingerprint(&[""]), "af64724c8602eb6e");
        assert_eq!(fingerprint(&[]), "cbf29ce484222325");
        assert_ne!(fingerprint(&["ab", "c"]), fingerprint(&["a", "bc"]));
        assert_eq!(fingerprint(&["a", "b"]).len(), 16);
    }

    #[test]
    fn the_id_depends_on_the_identity_and_not_on_the_message() {
        let place = Location::at("Cargo.toml", 3, 1);
        let one = Finding::new(draft(&["Cargo.toml", "serde"], place.clone()));
        let mut moved = draft(&["Cargo.toml", "serde"], Location::at("Cargo.toml", 9, 1));
        moved.message = "other".to_owned();
        assert_eq!(one.id, Finding::new(moved).id);
        assert_ne!(
            one.id,
            Finding::new(draft(&["Cargo.toml", "toml"], place)).id
        );
    }

    #[test]
    fn codeclimate_issue_has_the_fallow_fields() {
        let finding =
            Finding::new(draft(&["x"], Location::at("Cargo.toml", 3, 1))).with_related(vec![
                Location {
                    path: "b.rs".to_owned(),
                    line: Some(2),
                    column: None,
                    end_line: Some(1),
                },
            ]);
        let report = codeclimate(std::slice::from_ref(&finding));
        assert_eq!(
            report,
            json!([{
                "type": "issue",
                "check_name": "fallow/unused-dependency",
                "description": "m",
                "categories": ["Bug Risk"],
                "severity": "major",
                "fingerprint": finding.id,
                "location": { "path": "Cargo.toml", "lines": { "begin": 3 } },
                "other_locations": [{ "path": "b.rs", "lines": { "begin": 2, "end": 2 } }],
            }])
        );
    }

    #[test]
    fn a_place_without_a_line_begins_at_line_one_and_names_are_kebab_case() {
        let mut finding = Finding::new(draft(
            &["x"],
            Location {
                path: "Cargo.toml".to_owned(),
                line: None,
                column: None,
                end_line: None,
            },
        ));
        finding.rule = "dead-public".to_owned();
        let report = codeclimate(&[finding]);
        assert_eq!(report[0]["location"]["lines"], json!({ "begin": 1 }));
        assert_eq!(report[0]["check_name"], "fallow/dead-public");
    }
}
