//! The boundary findings in the shared shape, with their ids.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use super::{Finding, Kind, Spot, Summary, sources};
use crate::call::{self, Place};
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::structure::report::{Report, shared_actions};
use crate::workspace::Workspace;

/// The findings in the shared shape. The id uses the rule, the file and the
/// denied target. The id of a use also has its function and its text, so another
/// use above it does not change the id.
pub(super) fn shared_findings(
    workspace: &Workspace,
    report: &Report<Summary, Finding>,
) -> Vec<shared::Finding> {
    let mut calls = calls(workspace, &report.findings);
    let mut ids = shared::Ids::default();
    report
        .findings
        .iter()
        .map(|finding| {
            let pattern = finding.pattern.as_deref().unwrap_or_default();
            let mut identity = vec![finding.path.as_str(), &finding.to, pattern];
            if finding.kind == Kind::AllowEntry {
                identity.push(finding.kind.as_str());
            }
            let mut shared = shared::Finding::new(Draft {
                check: "boundaries",
                rule: &finding.rule,
                severity: Severity::Error,
                message: finding.message.clone(),
                location: Location::at(finding.path.clone(), finding.line, finding.col),
                identity: &identity,
                category: Category::BugRisk,
                impact: Impact::Major,
            })
            .with_actions(shared_actions(&finding.actions));
            if let Some(place) = use_place(finding)
                && let Some(call) = calls
                    .get_mut(&finding.path)
                    .and_then(|calls| calls.remove(&place))
            {
                shared = shared.with_anchor(&[&call.function, &call.key]);
                shared.call = Some(call);
            }
            ids.unique(shared)
        })
        .collect()
}

/// The place of the use that breaks the rule. A finding that speaks for its
/// file has none.
fn use_place(finding: &Finding) -> Option<Place> {
    let name = match finding.spot {
        Spot::File => return None,
        Spot::Column => None,
        Spot::Line => finding.to.rsplit("::").next().map(str::to_owned),
    };
    Some(Place {
        line: finding.line,
        column: finding.col,
        name,
    })
}

/// The call at the place of each use, by file.
fn calls(
    workspace: &Workspace,
    findings: &[Finding],
) -> BTreeMap<String, BTreeMap<Place, shared::Call>> {
    let mut places: BTreeMap<&str, BTreeSet<Place>> = BTreeMap::new();
    for finding in findings {
        if let Some(place) = use_place(finding) {
            places.entry(&finding.path).or_default().insert(place);
        }
    }
    let files: Vec<_> = places.into_iter().collect();
    let found = sources::parallel_map(&files, |(path, places)| {
        let text = fs::read(workspace.root.as_std_path().join(path)).unwrap_or_default();
        call::calls(&String::from_utf8_lossy(&text), places)
    });
    let paths = files.iter().map(|(path, _)| (*path).to_owned());
    paths.zip(found).collect()
}
