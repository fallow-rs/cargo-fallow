//! The findings of one analysis as diagnostics and quick fixes.
//!
//! The edits come from the planner of `fix`, and the kinds of the suppression
//! comments from the rule registry. This module only converts positions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use fallow_report_protocol::Severity;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use xxhash_rust::xxh3::xxh3_128;

use super::uri::{self, Folder};
use crate::check::report::CheckReport;
use crate::finding::{Finding, Location};
use crate::part::Body;
use crate::suppress::Markers;
use crate::{deps, fix, registry, suppress, visibility};

/// The check whose findings are about a whole file but have a line.
const SIZE_CHECK: &str = "size";

/// The result of one file.
#[derive(Debug, Default)]
pub struct File {
    /// The text that the positions belong to, without a byte order mark.
    pub text: String,
    pub diagnostics: Vec<Value>,
    pub offers: Vec<Offer>,
}

/// One quick fix.
#[derive(Debug)]
pub struct Offer {
    /// The place of its diagnostic in the list of the file.
    pub diagnostic: usize,
    title: String,
    /// True for the fix of the finding, false for a suppression comment.
    preferred: bool,
    edit: Value,
}

impl File {
    /// True when the positions fit the text of the client. A client can use
    /// other line breaks and keep the byte order mark.
    pub fn fits(&self, text: &str) -> bool {
        self.text.lines().eq(strip_mark(text).lines())
    }
}

impl Offer {
    /// The code action for the client. `uri` is the file, and `version` is
    /// its version when the client can check it.
    pub fn action(&self, uri: &str, version: Option<&Value>, diagnostic: &Value) -> Value {
        let edit = version.map_or_else(
            || json!({ "changes": { uri: [self.edit] } }),
            |version| {
                json!({ "documentChanges": [{
                    "textDocument": { "uri": uri, "version": version },
                    "edits": [self.edit],
                }] })
            },
        );
        json!({
            "title": self.title,
            "kind": "quickfix",
            "diagnostics": [diagnostic],
            "isPreferred": self.preferred,
            "edit": edit,
        })
    }
}

/// True when the text has a `\r` without a `\n`. It ends a line in the
/// protocol but not in the parser, so the positions do not fit.
fn has_other_line_break(text: &str) -> bool {
    text.split('\r').skip(1).any(|rest| !rest.starts_with('\n'))
}

/// The text without the byte order mark. The parser does not count the mark
/// as a character.
fn strip_mark(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Converts the findings of a report, keyed by the path of the client.
/// `read_text` tells if the analysis read the text with a hash, and `None`
/// when that is not known. A file then has diagnostics, but no edits. The
/// result is `None` when a file changed after the analysis read it.
pub fn convert(
    report: &CheckReport,
    root: &Path,
    folder: &Folder,
    read_text: impl Fn(&str, u128) -> Option<bool>,
) -> Option<BTreeMap<PathBuf, File>> {
    let edits = engine_edits(report);
    let client_path = |path: &str| folder.client_path(&root.join(path));
    let mut files: BTreeMap<PathBuf, (File, Option<bool>)> = BTreeMap::new();
    for finding in &report.findings {
        let path = client_path(&finding.location.path);
        let (file, same) = files.entry(path).or_insert_with(|| {
            let path = &finding.location.path;
            let bytes = fs::read(root.join(path)).unwrap_or_default();
            let same = read_text(path, xxh3_128(&bytes));
            let text = String::from_utf8(bytes).unwrap_or_default();
            let text = strip_mark(&text).to_owned();
            let file = File {
                text,
                ..File::default()
            };
            (file, same)
        });
        let index = file.diagnostics.len();
        let related: Vec<Value> = finding
            .related_locations
            .iter()
            .map(|place| related(place, &uri::from_path(&client_path(&place.path))))
            .collect();
        file.diagnostics
            .push(diagnostic(finding, &file.text, &related));
        if *same != Some(true) || has_other_line_break(&file.text) {
            continue;
        }
        let fixed = edits
            .get(&key(finding))
            .and_then(|edit| edit.apply(&file.text).ok());
        if let Some(fixed) = fixed {
            let title = finding
                .actions
                .first()
                .map_or(finding.message.as_str(), |action| {
                    action.description.as_str()
                });
            file.offers.push(Offer {
                diagnostic: index,
                title: title.trim_end_matches('.').to_owned(),
                preferred: true,
                edit: text_edit(&file.text, &fixed),
            });
        }
        if let Some((title, edit)) = suppression(finding, &file.text) {
            file.offers.push(Offer {
                diagnostic: index,
                title,
                preferred: false,
                edit,
            });
        }
    }
    files
        .into_iter()
        .map(|(path, (file, same))| (same != Some(false)).then_some((path, file)))
        .collect()
}

/// One planned edit of `fix`.
enum Edit {
    Dependency(fix::deps::Edit),
    Visibility(fix::visibility::Edit),
}

impl Edit {
    fn apply(&self, text: &str) -> Result<String, String> {
        match self {
            Self::Dependency(edit) => fix::deps::apply(text, &[edit]),
            Self::Visibility(edit) => fix::visibility::apply(text, &[edit]),
        }
    }
}

/// The id and the place of a finding. Two items under different `cfg`
/// conditions can share an id, and so can an item of the library and one of
/// the binary.
type Key = (String, String, Option<u32>, Option<u32>);

fn key(finding: &Finding) -> Key {
    (
        finding.id.clone(),
        finding.location.path.clone(),
        finding.location.line,
        finding.location.column,
    )
}

/// The edits that `fix` plans, keyed by finding. An edit that needs
/// `cargo check` to judge it is not an editor action.
fn engine_edits(report: &CheckReport) -> FxHashMap<Key, Edit> {
    let mut edits = FxHashMap::default();
    for body in report.bodies() {
        match body {
            Body::Deps(report) => dependency_edits(report, &mut edits),
            Body::Visibility(report) => visibility_edits(report, &mut edits),
            _ => {}
        }
    }
    edits
}

fn dependency_edits(report: &deps::report::DepsReport, edits: &mut FxHashMap<Key, Edit>) {
    let mut plan = fix::deps::plan(report);
    plan.retain(|edit| !edit.guarded);
    for finding in &report.findings {
        let edit = plan.iter().find(|edit| {
            (
                &edit.manifest_path,
                &edit.section,
                &edit.dependency,
                &edit.platform,
            ) == (
                &finding.manifest_path,
                &finding.section,
                &finding.dependency,
                &finding.platform,
            )
        });
        if let Some(edit) = edit {
            let key = key(&deps::report::shared_finding(finding));
            edits.insert(key, Edit::Dependency(edit.clone()));
        }
    }
}

fn visibility_edits(
    report: &visibility::report::VisibilityReport,
    edits: &mut FxHashMap<Key, Edit>,
) {
    let plan = fix::visibility::plan(report);
    for (row, shared) in report.findings.iter().zip(report.shared_findings()) {
        let edit = plan.iter().find(|edit| {
            edit.path == row.file
                && row
                    .actions
                    .iter()
                    .any(|action| action.range == Some(edit.range))
        });
        if let Some(edit) = edit {
            edits.insert(key(&shared), Edit::Visibility(edit.clone()));
        }
    }
}

fn diagnostic(finding: &Finding, text: &str, related: &[Value]) -> Value {
    let severity = match finding.severity {
        Severity::Error => 1,
        Severity::Warn => 2,
        _ => 3,
    };
    let mut value = json!({
        "range": range(finding, text),
        "severity": severity,
        "code": finding.rule,
        "source": "cargo-fallow",
        "message": finding.message,
        "data": { "id": finding.id },
    });
    if let Some(rule) = rule(finding) {
        value["codeDescription"] = json!({ "href": rule.docs });
    }
    if !related.is_empty() {
        value["relatedInformation"] = Value::from(related);
    }
    value
}

/// The registry entry of a finding. A boundary rule can have the name of a rule
/// of an opt-in check, and then it belongs to the entry of its own check.
fn rule(finding: &Finding) -> Option<&'static registry::Rule> {
    let named = registry::find(&finding.rule);
    named
        .filter(|rule| rule.check == finding.check || !matches!(rule.check, "security" | "flags"))
        .or_else(|| {
            registry::RULES
                .iter()
                .find(|rule| rule.check == finding.check)
        })
}

fn related(place: &Location, uri: &str) -> Value {
    let line = place.line.unwrap_or(1).saturating_sub(1);
    json!({
        "location": { "uri": uri, "range": span((line, 0), (line, 0)) },
        "message": "Another place of the same finding",
    })
}

fn span(start: (u32, u32), end: (u32, u32)) -> Value {
    json!({
        "start": { "line": start.0, "character": start.1 },
        "end": { "line": end.0, "character": end.1 },
    })
}

/// From the first character of the finding to the end of that line. A long
/// range would mark a whole function. A visibility finding has the place of a
/// name, and only the name is marked: another item can follow on the line.
fn range(finding: &Finding, text: &str) -> Value {
    let place = &finding.location;
    let line = place.line.unwrap_or(1).max(1) - 1;
    let content = line_text(text, line).trim_end();
    let skip = place.column.map_or_else(
        || content.chars().take_while(|c| c.is_whitespace()).count(),
        |column| usize::try_from(column.saturating_sub(1)).unwrap_or(usize::MAX),
    );
    let start = units(content.chars().take(skip));
    let rest = content.chars().skip(skip);
    let length = if finding.check == visibility::report::KIND {
        let ends =
            |c: &char| c.is_whitespace() || (c.is_ascii_punctuation() && !matches!(c, '_' | '#'));
        units(rest.take_while(|c| !ends(c)))
    } else {
        units(rest)
    };
    span((line, start), (line, start + length))
}

/// The length in UTF-16 code units, the unit of a position in the protocol.
fn units(text: impl Iterator<Item = char>) -> u32 {
    u32::try_from(text.map(char::len_utf16).sum::<usize>()).unwrap_or(u32::MAX)
}

fn line_text(text: &str, line: u32) -> &str {
    usize::try_from(line)
        .ok()
        .and_then(|line| text.lines().nth(line))
        .unwrap_or_default()
}

/// The smallest edit that makes `new` from `old`. It does not divide a line
/// break of two characters, because a position cannot be between them.
fn text_edit(old: &str, new: &str) -> Value {
    let divides =
        |text: &str, at: usize| text[..at].ends_with('\r') && text[at..].starts_with('\n');
    let mut prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    if divides(old, prefix) || divides(new, prefix) {
        prefix -= 1;
    }
    let mut suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    if divides(old, old.len() - suffix) || divides(new, new.len() - suffix) {
        suffix -= 1;
    }
    let end = old.len() - suffix;
    json!({
        "range": span(position(old, prefix), position(old, end)),
        "newText": new[prefix..new.len() - suffix],
    })
}

/// The position of a byte offset.
fn position(text: &str, offset: usize) -> (u32, u32) {
    let before = &text[..offset];
    let start = before.rfind('\n').map_or(0, |at| at + 1);
    let line = before.matches('\n').count();
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        units(before[start..].chars()),
    )
}

/// The comment that hides the finding, as a title and an edit.
fn suppression(finding: &Finding, text: &str) -> Option<(String, Value)> {
    let rule = rule(finding).filter(|rule| !rule.fixed)?;
    let kind = if rule.suppress_kind && rule.id == finding.rule {
        rule.id
    } else {
        suppress::check_name(finding.check)?
    };
    let extension = Path::new(&finding.location.path).extension();
    let toml = extension.is_some_and(|extension| extension == "toml");
    let sign = if toml { "#" } else { "//" };
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let line = finding
        .location
        .line
        .filter(|_| finding.check != SIZE_CHECK)
        .map(|line| line.max(1) - 1);
    let (line, indent, scope) = match line {
        Some(line) => {
            let content = line_text(text, line);
            let indent = &content[..content.len() - content.trim_start().len()];
            (line, indent, "next-line")
        }
        // A `#!` line stays the first line. `#![` starts an attribute.
        None if text.starts_with("#!") && !text.starts_with("#![") => (1, "", "file"),
        None => (0, "", "file"),
    };
    let marker = format!("fallow-ignore-{scope} {kind}");
    let comment = format!("{indent}{sign} {marker}{end}");
    // The line can start inside a string or a block comment. The text would
    // then become a part of it, so the engine must read it as a marker.
    let at = text
        .split_inclusive('\n')
        .take(usize::try_from(line).ok()?)
        .map(str::len)
        .sum::<usize>();
    let new = format!("{}{comment}{}", &text[..at], &text[at..]);
    let markers = if toml {
        Markers::of_toml(&new)
    } else {
        Markers::of_rust(&new)
    };
    if !markers.markers.iter().any(|marker| marker.line == line + 1) {
        return None;
    }
    Some((
        format!("Add `{sign} {marker}`"),
        json!({ "range": span((line, 0), (line, 0)), "newText": comment }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Category, Draft, Impact};

    fn finding(check: &'static str, rule: &str, location: Location) -> Finding {
        Finding::new(Draft {
            check,
            rule,
            severity: Severity::Error,
            message: "m".to_owned(),
            location,
            identity: &[],
            category: Category::Clarity,
            impact: Impact::Minor,
        })
    }

    #[test]
    fn a_suppression_names_a_kind_that_hides_the_finding() {
        let text = "#!/usr/bin/env run\r\n    fn a() {}\r\n";
        for (check, rule, line, expected) in [
            (
                "boundaries",
                "my-layer-rule",
                2,
                Some((1, "    // fallow-ignore-next-line boundaries\r\n")),
            ),
            (
                "size",
                "file-lines",
                1,
                Some((1, "// fallow-ignore-file size\r\n")),
            ),
            ("visibility", "stale-suppression", 2, None),
            ("parse", "parse-error", 1, None),
        ] {
            let finding = finding(check, rule, Location::at("src/a.rs", line, 1));
            let edit = suppression(&finding, text).map(|(_, edit)| edit);
            let expected = expected.map(
                |(line, text)| json!({ "range": span((line, 0), (line, 0)), "newText": text }),
            );
            assert_eq!(edit, expected, "{rule}");
        }
    }

    #[test]
    fn a_text_edit_counts_utf16_units_and_keeps_shared_text() {
        assert_eq!(
            text_edit("a\n\u{1f980}xy\n", "a\n\u{1f980}xzy\n"),
            json!({ "range": span((1, 3), (1, 3)), "newText": "z" })
        );
        // No position is between the two characters of a line break.
        assert_eq!(
            text_edit("a\r\nb\r\n", "a\nb\n"),
            json!({ "range": span((0, 1), (2, 0)), "newText": "\nb\n" })
        );
        // The prefix and the suffix must not use the same character twice.
        assert_eq!(
            text_edit("aa", "a"),
            json!({ "range": span((0, 1), (0, 2)), "newText": "" })
        );
    }
}
