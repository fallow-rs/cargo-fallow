#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use super::*;
use crate::mutation::status::Tier;

const WHOLE: Scope = Scope {
    files: false,
    in_diff: false,
    tier: TierChoice::All,
    stopped_by: None,
    retry: true,
    test_workspace: false,
};

fn with(id: &str, status: Status) -> MutantRow {
    MutantRow {
        id: id.to_owned(),
        tier: Tier::Schema,
        operator: "return-value",
        file: "a.rs".to_owned(),
        item: String::new(),
        line: 1,
        column: 1,
        original: String::new(),
        replacement: String::new(),
        status,
        reason: None,
        killed_by: None,
        killers: Vec::new(),
        retried: false,
        removed_from_schema: false,
        under_cfg: false,
        duration_ms: 0,
        tests_run: 0,
        doctests_run: 0,
        no_line_data: false,
        accepted: false,
        covering: None,
        covering_tests: Vec::new(),
        verdict: None,
        actions: Vec::new(),
    }
}

fn killed(id: &str, killers: &[&str]) -> MutantRow {
    let mut r = with(id, Status::Killed);
    r.killers = killers.iter().map(|k| (*k).to_owned()).collect();
    r.killed_by = r.killers.first().cloned();
    r
}

#[test]
fn a_kill_with_one_killer_is_unique_and_shared_kills_make_a_candidate() {
    let rows = [
        killed("m1", &["p::b one", "p::b two"]),
        killed("m2", &["p::b one"]),
        killed("m3", &["p::b two", "p::b one"]),
        with("m4", Status::Survived),
    ];
    let matrix = of(
        &rows,
        &["p::b$one".into(), "p::b$two".into(), "p::b$idle".into()],
        WHOLE,
    );
    assert_eq!(matrix.status, MatrixStatus::Complete);
    assert!(matrix.reasons.is_empty());
    assert_eq!(
        matrix.tests,
        [
            MatrixTest {
                test: "p::b one".into(),
                kills: vec!["m1".into(), "m2".into(), "m3".into()],
                unique_kills: vec!["m2".into()],
                time_ms: None,
            },
            MatrixTest {
                test: "p::b two".into(),
                kills: vec!["m1".into(), "m3".into()],
                unique_kills: vec![],
                time_ms: None,
            },
        ]
    );
    assert_eq!(matrix.candidates, ["p::b two"]);
    assert_eq!(matrix.coverage_without_kills, ["p::b idle"]);
}

#[test]
fn equal_kill_sets_make_both_tests_candidates() {
    let rows = [killed("m1", &["a", "b"]), killed("m2", &["b", "a"])];
    assert_eq!(of(&rows, &[], WHOLE).candidates, ["a", "b"]);
}

/// The baseline names a test `binary$test`; a doctest has no time there.
#[test]
fn each_test_gets_its_baseline_time() {
    let rows = [killed("m1", &["p::b one", "src/lib.rs - f (line 3)"])];
    let times = BTreeMap::from([("p::b$one".to_owned(), 12), ("p::b$idle".to_owned(), 5)]);
    let matrix = of(&rows, &[], WHOLE).with_times(&times);
    let time = |name: &str| {
        matrix
            .tests
            .iter()
            .find(|test| test.test == name)
            .expect("the test is in the matrix")
            .time_ms
    };
    assert_eq!(time("p::b one"), Some(12));
    assert_eq!(time("src/lib.rs - f (line 3)"), None);
}

/// The tests that ran with an undecided mutant are inconclusive; the others stay
/// candidates, and the proposal keeps the inconclusive ones.
#[test]
fn an_undecided_mutant_withholds_only_the_tests_that_ran_with_it() {
    for (status, singular, _) in UNDECIDED
        .into_iter()
        .filter(|(s, _, _)| PER_TEST.contains(s))
    {
        let mut undecided = with("m3", status);
        undecided.covering = Some(vec!["c".to_owned()]);
        let rows = [
            killed("m1", &["a", "b"]),
            killed("m2", &["b", "c"]),
            undecided,
        ];
        let matrix = of(&rows, &[], WHOLE)
            .with_proposal(&[], Weight::Count)
            .expect("the matrix gets a proposal");
        assert_eq!(matrix.status, MatrixStatus::Complete, "{status:?}");
        assert!(matrix.reasons.is_empty());
        assert_eq!(matrix.undecided, [format!("1 mutant {singular}")]);
        assert_eq!(matrix.inconclusive, ["c"]);
        assert_eq!(matrix.candidates, ["a", "b"]);
        let Some(proposal) = matrix.proposal else {
            panic!("a complete matrix has a proposal");
        };
        assert_eq!(proposal.keep, ["a", "c"]);
        // A reason of the whole run voids the bound doubt with the candidates.
        let files = Scope {
            files: true,
            ..WHOLE
        };
        let matrix = of(&rows, &[], files);
        assert_eq!(matrix.status, MatrixStatus::Incomplete);
        assert!(matrix.undecided.is_empty() && matrix.inconclusive.is_empty());
    }
}

/// An excluded mutant with no selected test and no doctest puts no test in
/// doubt, so both `undecided` and `inconclusive` stay empty.
#[test]
fn an_excluded_mutant_with_empty_covering_leaves_no_undecided_doubt() {
    let mut uncovered = with("m3", Status::Excluded);
    uncovered.covering = Some(Vec::new());
    let rows = [killed("m1", &["a", "b"]), killed("m2", &["a"]), uncovered];
    let matrix = of(&rows, &[], WHOLE)
        .with_proposal(&[], Weight::Count)
        .expect("the matrix gets a proposal");
    assert_eq!(matrix.status, MatrixStatus::Complete);
    assert!(matrix.reasons.is_empty());
    assert!(matrix.undecided.is_empty(), "{:?}", matrix.undecided);
    assert!(matrix.inconclusive.is_empty(), "{:?}", matrix.inconclusive);
    assert_eq!(matrix.candidates, ["b"]);
}

/// An inconclusive doctest with `$` in its file path matches its killer name,
/// stays out of `candidates`, stays in `proposal.keep`, and skips `--weight time`.
/// A zero-kill inconclusive test stays in `inconclusive`, stays out of
/// `proposal.keep`, and does not erase `keep_ms`.
#[test]
fn dollar_doctest_and_zero_kill_inconclusive_tests_stay_consistent_with_the_proposal() {
    let mut timeout = with("m3", Status::Timeout);
    timeout.covering = covering(
        Some(&["p::b$zero".to_owned()]),
        [&[
            "src/bill$usd.rs - price".to_owned(),
            "src/lib.rs - idle_doc".to_owned(),
        ][..]],
    );
    let rows = [
        killed("m1", &["p::b a", "p::b b"]),
        killed("m2", &["p::b a", "src/bill usd.rs - price"]),
        timeout,
    ];
    let mapped = [
        "p::b$a".to_owned(),
        "p::b$b".to_owned(),
        "p::b$zero".to_owned(),
    ];
    let times = BTreeMap::from([
        ("p::b$a".to_owned(), 40),
        ("p::b$b".to_owned(), 10),
        ("p::b$zero".to_owned(), 5),
    ]);
    let matrix = of(&rows, &mapped, WHOLE)
        .with_times(&times)
        .with_proposal(&[], Weight::Time)
        .expect("inconclusive untimed doctest is not weighed");
    assert_eq!(matrix.status, MatrixStatus::Complete);
    assert_eq!(matrix.coverage_without_kills, ["p::b zero"]);
    assert_eq!(
        matrix.inconclusive,
        [
            "p::b zero",
            "src/bill usd.rs - price",
            "src/lib.rs - idle_doc",
        ]
    );
    assert_eq!(matrix.candidates, ["p::b a", "p::b b"]);
    let proposal = matrix.proposal.expect("a complete matrix has a proposal");
    assert_eq!(proposal.keep, ["p::b b", "src/bill usd.rs - price"]);
    assert_eq!(proposal.remove.len(), 1);
    assert_eq!(proposal.remove[0].test, "p::b a");
    assert!(proposal.unmatched_pins.is_empty());

    // When only zero-kill tests are inconclusive, timed `keep_ms` stays intact.
    let mut zero_only = with("m4", Status::Timeout);
    zero_only.covering = covering(
        Some(&["p::b$zero".to_owned()]),
        [&["src/lib.rs - idle_doc".to_owned()][..]],
    );
    let timed_rows = [killed("m1", &["p::b a", "p::b b"]), zero_only];
    let timed_matrix = of(&timed_rows, &mapped, WHOLE)
        .with_times(&times)
        .with_proposal(&[], Weight::Time)
        .expect("zero-kill inconclusive tests are not weighed");
    let timed_proposal = timed_matrix
        .proposal
        .expect("a complete matrix has a proposal");
    assert_eq!(timed_proposal.keep, ["p::b b"]);
    assert_eq!(
        (timed_proposal.keep_ms, timed_proposal.remove_ms),
        (Some(10), Some(40))
    );
}

/// With no tests of its own (each test ran, or it came from the journal), or not
/// run at all, an undecided mutant leaves the whole matrix incomplete.
#[test]
fn an_undecided_mutant_with_unknown_tests_or_an_unnamed_kill_withholds_the_candidates() {
    for (status, singular, plural) in UNDECIDED {
        let mut undecided = with("m2", status);
        if status == Status::Pending {
            undecided.covering = Some(vec!["a".to_owned()]);
        }
        let rows = [killed("m1", &["a", "b"]), undecided];
        let matrix = of(&rows, &[], WHOLE);
        assert_eq!(matrix.status, MatrixStatus::Incomplete, "{status:?}");
        assert_eq!(matrix.reasons, [format!("1 mutant {singular}")]);
        assert!(matrix.candidates.is_empty());
        assert!(matrix.undecided.is_empty() && matrix.inconclusive.is_empty());
        // The kills stay readable.
        assert_eq!(matrix.tests.len(), 2);

        let two = [
            killed("m1", &["a", "b"]),
            with("m2", status),
            with("m3", status),
        ];
        let matrix = of(&two, &[], WHOLE);
        assert_eq!(matrix.status, MatrixStatus::Incomplete, "{status:?}");
        assert_eq!(matrix.reasons, [format!("2 mutants {plural}")]);
        assert!(matrix.candidates.is_empty());
    }
    let rows = [
        killed("m1", &["a", "b"]),
        killed("m2", &[]),
        killed("m3", &[]),
    ];
    let matrix = of(&rows, &[], WHOLE);
    assert_eq!(matrix.reasons, ["2 mutants killed with no test named"]);
    assert!(matrix.candidates.is_empty());
}

#[test]
fn a_compile_error_and_no_coverage_leave_the_matrix_complete() {
    let rows = [
        killed("m1", &["a"]),
        with("m2", Status::CompileError),
        with("m3", Status::NoCoverage),
        with("m4", Status::Survived),
    ];
    let matrix = of(&rows, &[], WHOLE);
    assert_eq!(matrix.status, MatrixStatus::Complete);
    assert!(matrix.candidates.is_empty(), "a unique kill keeps its test");
}

#[test]
fn a_run_of_part_of_the_package_or_with_no_second_look_withholds_the_candidates() {
    let rows = [killed("m1", &["a", "b"]), killed("m2", &["a"])];
    assert_eq!(of(&rows, &[], WHOLE).candidates, ["b"]);
    let partial = [
        (
            Scope {
                files: true,
                ..WHOLE
            },
            "the run held only the mutants of `--file`",
        ),
        (
            Scope {
                in_diff: true,
                ..WHOLE
            },
            "the run held only the mutants of `--in-diff`",
        ),
        (
            Scope {
                tier: TierChoice::Schema,
                ..WHOLE
            },
            "the run held only the mutants of `--tier schema`",
        ),
        (
            Scope {
                tier: TierChoice::Rebuild,
                ..WHOLE
            },
            "the run held only the mutants of `--tier rebuild`",
        ),
        (
            Scope {
                stopped_by: Some(StopReason::TimeBudget),
                ..WHOLE
            },
            "the run stopped at its time budget",
        ),
        (
            Scope {
                stopped_by: Some(StopReason::LowMemory),
                ..WHOLE
            },
            "the run stopped on low memory",
        ),
        (
            Scope {
                retry: false,
                ..WHOLE
            },
            "the kills got no second look (`--no-retry`)",
        ),
        (
            Scope {
                test_workspace: true,
                ..WHOLE
            },
            "the workspace tests ran only on mutants that survived the package tests",
        ),
    ];
    for (scope, reason) in partial {
        let matrix = of(&rows, &[], scope);
        assert_eq!(matrix.status, MatrixStatus::Incomplete, "{reason}");
        assert_eq!(matrix.reasons, [reason]);
        assert!(matrix.candidates.is_empty());
    }
}

#[test]
fn own_lines_leave_out_test_code() {
    use crate::mutation::coverage::parse_test_map;
    use crate::mutation::sites::find_sites;
    use crate::parse::Edition;
    let source = "fn f() -> u8 {\n    1\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(super::f(), 1);\n    }\n}\n";
    let Ok(found) = find_sites(source, Edition::Edition2021, "src/lib.rs") else {
        panic!("the source must parse");
    };
    let file = CrateFile {
        path: "src/lib.rs".to_owned(),
        original: source.to_owned(),
        edition: Edition::Edition2021,
        found,
        is_root: true,
        under_cfg: false,
    };
    let map = parse_test_map(
        std::path::Path::new("/w"),
        "src/lib.rs",
        &[
            (
                "p::b$tests::t",
                "SF:/w/src/lib.rs\nDA:1,1\nDA:2,1\nDA:7,1\nDA:8,1\n",
            ),
            ("p::b$tests::u", "SF:/w/src/lib.rs\nDA:1,1\nDA:2,0\n"),
        ],
    );
    assert_eq!(
        own_lines(&map, &[file]),
        [
            ("p::b tests::t".to_owned(), 1),
            ("p::b tests::u".to_owned(), 0)
        ]
        .into()
    );
}

#[test]
fn own_lines_handles_test_code_ending_with_multibyte_utf8() {
    use crate::mutation::coverage::parse_test_map;
    use crate::mutation::sites::find_sites;
    use crate::parse::Edition;
    for (source, lcov) in [
        (
            "#![cfg(test)]\nfn t() {} // café",
            "SF:/w/src/lib.rs\nDA:2,1\n",
        ),
        (
            "fn f() {}\nenum E {\n    #[cfg(test)]\n    Café\n}\n",
            "SF:/w/src/lib.rs\nDA:4,1\n",
        ),
    ] {
        let Ok(found) = find_sites(source, Edition::Edition2021, "src/lib.rs") else {
            panic!("the source must parse: {source}");
        };
        let file = CrateFile {
            path: "src/lib.rs".to_owned(),
            original: source.to_owned(),
            edition: Edition::Edition2021,
            found,
            is_root: true,
            under_cfg: false,
        };
        let map = parse_test_map(
            std::path::Path::new("/w"),
            "src/lib.rs",
            &[("p::b$t", lcov)],
        );
        assert_eq!(own_lines(&map, &[file]).get("p::b t"), Some(&0), "{source}");
    }
}

#[test]
fn own_lines_counts_only_the_passed_files() {
    use crate::mutation::sites::find_sites;
    use crate::parse::Edition;
    let source = "fn f() -> u8 {\n    1\n}\n";
    let Ok(found) = find_sites(source, Edition::Edition2021, "src/a.rs") else {
        panic!("the source must parse");
    };
    let file_a = CrateFile {
        path: "src/a.rs".to_owned(),
        original: source.to_owned(),
        edition: Edition::Edition2021,
        found,
        is_root: false,
        under_cfg: false,
    };
    let Ok(map) = serde_json::from_str::<CoverageMap>(
        r#"{
            "format": 2,
            "tests": ["p::b$one", "p::b$two"],
            "unmapped": [],
            "fail_alone": [],
            "files": {
                "src/a.rs": {"known": [[1, 2]], "hits": {"0": [[1, 2]], "1": [[1, 1]]}},
                "src/b.rs": {"known": [[1, 5]], "hits": {"0": [[1, 5]]}}
            }
        }"#,
    ) else {
        panic!("valid map json");
    };
    assert_eq!(
        own_lines(&map, &[file_a]),
        [("p::b one".to_owned(), 1), ("p::b two".to_owned(), 0)].into()
    );
}
