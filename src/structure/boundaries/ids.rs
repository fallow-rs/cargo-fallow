//! The boundary findings in the shared shape, with their ids.

use std::collections::{BTreeMap, BTreeSet};

use super::{Finding, Kind, Spot, Summary, sources};
use crate::call::Place;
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
    let calls = calls(workspace, &report.findings);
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
            // More than one rule can deny a call, so the call stays in the map.
            let call = calls.get(&finding.path).zip(use_place(finding));
            if let Some(call) = call.and_then(|(calls, place)| calls.get(&place)) {
                shared = shared.with_anchor(&[&call.function, &call.key, &call.strings]);
                shared.call = Some(call.clone());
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
    sources::read_calls(workspace, places)
}
