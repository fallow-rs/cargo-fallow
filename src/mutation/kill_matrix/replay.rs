//! The removal proposal of a saved report, made again with other pins:
//! `cargo fallow mutants --from-report <json> --keep <test>`. The command builds
//! nothing and runs no test, so a new pin needs no new run.
//!
//! The proposal reads only the tests of the matrix, their kills and the
//! inconclusive tests, and the report holds each of them. The saved report with
//! the pins of its run gives the proposal of its run. The candidates, unique
//! kills and status do not depend on pins and stay unchanged. The command uses
//! the saved proposal weight unless `--weight` gives another. `--weight time`
//! reads each baseline time and refuses a report that has no times instead of
//! guessing.

use std::path::Path;

use serde_json::Value;

use super::KillMatrix;
use super::proposal::Weight;
use crate::mutation::report::KIND;
use crate::report::{NO_TYPE_ANALYSIS, PROTOCOL_VERSION, SCHEMA_VERSION};

/// The largest saved report file that `--from-report` reads (128 MiB).
const MAX_REPORT_BYTES: u64 = 128 * 1024 * 1024;

/// Reads a saved report file up to [`MAX_REPORT_BYTES`].
///
/// # Errors
///
/// Returns an error when the file cannot open, exceeds the size limit, fails to
/// read, or holds invalid UTF-8.
pub fn read_report(path: &Path) -> Result<String, String> {
    crate::fsio::read_bounded(path, MAX_REPORT_BYTES).map_err(|err| err.to_string())
}

/// A saved report and its kill matrix with the proposal of the pins.
#[derive(Debug)]
pub struct Replay {
    /// The saved report, with the new matrix in `kill_matrix`.
    pub report: Value,
    /// The kill matrix with the new proposal. An incomplete matrix has none.
    pub matrix: KillMatrix,
}

/// Makes the proposal for `text` with `pins` and `weight`. Uses the saved
/// proposal weight when `weight` is `None`, or `count` when no proposal exists.
///
/// # Errors
///
/// Returns an error when `text` is not a JSON object, has another report kind,
/// has no kill matrix, or lacks a baseline time under `Weight::Time`.
pub fn replay(text: &str, pins: &[String], weight: Option<Weight>) -> Result<Replay, String> {
    let mut report: Value =
        serde_json::from_str(text).map_err(|err| format!("the report is no JSON: {err}"))?;
    if !report.is_object() {
        return Err("the report is not a JSON object".to_owned());
    }
    if let Some(kind) = report.get("kind")
        && kind.as_str() != Some(KIND)
    {
        return match kind.as_str() {
            Some(name) => Err(format!(
                "the report is a `{name}` report, not a `{KIND}` report"
            )),
            None => Err(format!("the report is not a `{KIND}` report")),
        };
    }
    let saved = report
        .get_mut("kill_matrix")
        .filter(|matrix| !matrix.is_null())
        .ok_or("the report has no kill matrix: its run had no `--kill-matrix`")?;
    let matrix = serde_json::from_value::<KillMatrix>(saved.take())
        .map_err(|err| format!("cannot read the kill matrix of the report: {err}"))?;
    let weight = weight
        .or_else(|| matrix.proposal.as_ref().map(|proposal| proposal.weight))
        .unwrap_or_default();
    let matrix = matrix.with_proposal(pins, weight)?;
    *saved = serde_json::to_value(&matrix).map_err(|err| err.to_string())?;
    add_header(&mut report)?;
    Ok(Replay { report, matrix })
}

/// Adds the header members that the saved report of an older version lacks.
fn add_header(report: &mut Value) -> Result<(), String> {
    let type_aware = serde_json::to_value(NO_TYPE_ANALYSIS).map_err(|err| err.to_string())?;
    if let Value::Object(members) = report {
        members
            .entry("protocol_version")
            .or_insert_with(|| PROTOCOL_VERSION.into());
        members
            .entry("schema_version")
            .or_insert_with(|| SCHEMA_VERSION.into());
        members.entry("type_aware").or_insert(type_aware);
    }
    Ok(())
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::mutation::kill_matrix::MatrixStatus;
    use crate::mutation::kill_matrix::proposal::tests::{names, test};

    fn matrix(inconclusive: &[&str]) -> KillMatrix {
        KillMatrix {
            status: MatrixStatus::Complete,
            reasons: Vec::new(),
            tests: vec![
                test("p a", &["m1", "m2"]),
                test("p b", &["m1", "m2"]),
                test("p c", &["m3"]),
            ],
            coverage_without_kills: vec!["p d".to_owned()],
            candidates: vec!["p a".to_owned(), "p b".to_owned()],
            undecided: inconclusive
                .iter()
                .map(|_| "1 mutant timed out".to_owned())
                .collect(),
            inconclusive: inconclusive.iter().map(|test| (*test).to_owned()).collect(),
            own_lines: BTreeMap::from([("p a".to_owned(), 0)]),
            proposal: None,
        }
    }

    fn saved(matrix: &KillMatrix) -> Value {
        json!({
            "protocol_version": 1,
            "schema_version": 1,
            "kind": "mutants",
            "type_aware": { "enabled": false, "version": null },
            "package": "p",
            "kill_matrix": matrix,
        })
    }

    #[test]
    fn the_saved_report_of_an_older_version_gets_the_header() {
        let run = matrix(&[])
            .with_proposal(&[], Weight::Count)
            .expect("the matrix gets a proposal");
        let old = json!({ "kind": "mutants", "package": "p", "kill_matrix": run });
        let replay = replay(&old.to_string(), &[], None).expect("the report replays");
        assert_eq!(replay.report, saved(&run));
    }

    #[test]
    fn the_saved_report_gives_the_proposal_of_its_run() {
        // With no inconclusive test the report leaves out `undecided` and `inconclusive`.
        for (inconclusive, run_pins) in [(&[][..], &[][..]), (&["p b"][..], &["c"][..])] {
            let run = matrix(inconclusive)
                .with_proposal(&names(run_pins), Weight::Count)
                .expect("the matrix gets a proposal");
            let report = saved(&run);
            let replay =
                replay(&report.to_string(), &names(run_pins), None).expect("the report replays");
            assert_eq!(replay.matrix, run);
            assert_eq!(replay.report, report);
        }
    }

    #[test]
    fn a_pin_gives_another_proposal_and_a_pinned_run_replays_without_it() {
        let run = matrix(&[])
            .with_proposal(&[], Weight::Count)
            .expect("the matrix gets a proposal");
        assert_eq!(
            run.proposal
                .as_ref()
                .expect("the matrix has a proposal")
                .keep,
            names(&["p a", "p c"])
        );
        let pinned =
            replay(&saved(&run).to_string(), &names(&["p b"]), None).expect("the report replays");
        let proposal = pinned
            .matrix
            .proposal
            .clone()
            .expect("the matrix has a proposal");
        assert_eq!(proposal.keep, names(&["p b", "p c"]));
        assert_eq!(
            pinned.report["kill_matrix"]["proposal"]["keep"],
            json!(["p b", "p c"])
        );
        assert_eq!(pinned.matrix.candidates, run.candidates);
        let unpinned = replay(&pinned.report.to_string(), &[], None).expect("the report replays");
        assert_eq!(unpinned.matrix, run);
    }

    #[test]
    fn a_report_with_times_replays_by_time_and_one_without_is_refused() {
        let old = saved(
            &matrix(&[])
                .with_proposal(&[], Weight::Count)
                .expect("the matrix gets a proposal"),
        )
        .to_string();
        let err = replay(&old, &[], Some(Weight::Time)).expect_err("the report is refused");
        assert!(
            err.contains("`--weight time` needs the baseline time"),
            "{err}"
        );
        let mut timed = matrix(&[]);
        for (test, ms) in timed.tests.iter_mut().zip([40, 10, 5]) {
            test.time_ms = Some(ms);
        }
        let run = timed
            .with_proposal(&[], Weight::Count)
            .expect("the matrix gets a proposal");
        let by_time =
            replay(&saved(&run).to_string(), &[], Some(Weight::Time)).expect("the report replays");
        // With no `--weight` the report by time replays by time; a weight given wins.
        let again = replay(&by_time.report.to_string(), &[], None).expect("the report replays");
        assert_eq!(again.matrix, by_time.matrix);
        let proposal = by_time.matrix.proposal.expect("the matrix has a proposal");
        assert_eq!(proposal.keep, names(&["p b", "p c"]));
        assert_eq!((proposal.keep_ms, proposal.remove_ms), (Some(15), Some(40)));
        assert_eq!(
            by_time.report["kill_matrix"]["proposal"]["weight"],
            json!("time")
        );
        assert_eq!(
            by_time.report["kill_matrix"]["tests"][0]["time_ms"],
            json!(40)
        );
        let back = replay(&by_time.report.to_string(), &[], Some(Weight::Count))
            .expect("the report replays");
        assert_eq!(back.matrix, run);

        // Zero-kill inconclusive tests stay in `inconclusive` without clearing `keep_ms`.
        let mut with_zero_kill = matrix(&["p d", "src/lib.rs - idle_doc"]);
        for (test, ms) in with_zero_kill.tests.iter_mut().zip([40, 10, 5]) {
            test.time_ms = Some(ms);
        }
        let replayed = replay(&saved(&with_zero_kill).to_string(), &[], Some(Weight::Time))
            .expect("zero-kill inconclusive tests replay by time");
        let proposal = replayed.matrix.proposal.expect("the matrix has a proposal");
        assert_eq!(proposal.keep, names(&["p b", "p c"]));
        assert_eq!((proposal.keep_ms, proposal.remove_ms), (Some(15), Some(40)));
        assert_eq!(
            replayed.matrix.inconclusive,
            names(&["p d", "src/lib.rs - idle_doc"])
        );
    }

    #[test]
    fn an_incomplete_matrix_gets_no_proposal() {
        let incomplete = KillMatrix {
            status: MatrixStatus::Incomplete,
            reasons: vec!["1 mutant did not run".to_owned()],
            candidates: Vec::new(),
            ..matrix(&[])
        };
        let replay = replay(
            &saved(&incomplete).to_string(),
            &names(&["p a"]),
            Some(Weight::Time),
        )
        .expect("the report replays");
        assert_eq!(replay.matrix.proposal, None);
        assert!(replay.report["kill_matrix"].get("proposal").is_none());
    }

    #[test]
    fn a_report_with_no_kill_matrix_is_refused() {
        let no_matrix = json!({ "kind": "mutants", "kill_matrix": null }).to_string();
        for (text, words) in [
            ("{}", "its run had no `--kill-matrix`"),
            (no_matrix.as_str(), "its run had no `--kill-matrix`"),
            ("not json", "the report is no JSON"),
            (
                r#"{"kill_matrix": {"status": "complete"}}"#,
                "cannot read the kill matrix",
            ),
        ] {
            let err = replay(text, &[], None).expect_err("the report is refused");
            assert!(err.contains(words), "{text}: {err}");
        }
    }

    #[test]
    fn an_older_report_without_own_lines_or_times_replays_by_count() {
        let older = json!({
            "kind": "mutants",
            "package": "p",
            "kill_matrix": {
                "status": "complete",
                "reasons": [],
                "tests": [
                    { "test": "p a", "kills": ["m1"], "unique_kills": [] },
                    { "test": "p b", "kills": ["m1"], "unique_kills": [] }
                ],
                "coverage_without_kills": [],
                "candidates": ["p a", "p b"]
            }
        });
        let replayed = replay(&older.to_string(), &[], None).expect("the older report replays");
        let proposal = replayed.matrix.proposal.expect("the matrix has a proposal");
        assert_eq!(proposal.keep, names(&["p a"]));
        assert_eq!(proposal.remove.len(), 1);
        assert_eq!(proposal.remove[0].test, "p b");
    }

    #[test]
    fn non_object_json_and_non_mutants_reports_are_refused() {
        let other_kind = json!({
            "kind": "deps",
            "kill_matrix": matrix(&[])
        })
        .to_string();
        let other_kind_no_matrix = json!({ "kind": "deps" }).to_string();
        for (text, words) in [
            ("[1, 2]", "JSON object"),
            (other_kind.as_str(), "not a `mutants` report"),
            (other_kind_no_matrix.as_str(), "not a `mutants` report"),
        ] {
            let err = replay(text, &[], None).expect_err("the report is refused");
            assert!(err.contains(words), "{text}: {err}");
        }
    }
}
