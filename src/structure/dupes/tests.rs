use ra_ap_syntax::AstNode;

use super::*;
use crate::parse::{Edition, with_parsed};
use crate::structure::source::{LineIndex, count_lines};

/// A function with about 70 tokens over 8 lines. `name` and `value` change the
/// names and a number.
fn body(name: &str, value: u32) -> String {
    format!(
        "fn {name}(items: &[u32], limit: u32) -> u32 {{\n    let mut total = 0;\n    for item in items {{\n        if *item > limit {{\n            total += item * {value};\n        }} else {{\n            total -= 1;\n        }}\n    }}\n    total + limit * 3 - items.len() as u32\n}}\n"
    )
}

fn file(path: &str, source: &str, mode: Mode) -> File {
    let tokens = with_parsed(source, Edition::Edition2024, |parsed, text| {
        let index = LineIndex::new(text);
        tokens::tokens(parsed.syntax(), &index, mode, true)
    })
    .unwrap_or_default();
    File {
        path: path.to_owned(),
        lines: count_lines(source),
        skip_metrics: false,
        test_only: false,
        functions: Vec::new(),
        tokens,
        test_lines: 0,
    }
}

fn run(files: &[File], settings: &Duplication) -> Found {
    run_limited(files, settings, &Limits::default()).unwrap_or_default()
}

fn run_limited(files: &[File], settings: &Duplication, limits: &Limits) -> Result<Found, TimedOut> {
    let refs: Vec<&File> = files.iter().collect();
    detect(&refs, settings, limits, &|_, _| false)
}

#[test]
fn production_mode_puts_a_barrier_where_a_test_item_was() {
    let test_item = "#[cfg(test)]\nfn t() {}\n";
    let split = format!("{}{test_item}{}", body("a", 1), body("b", 2));
    let joined = format!("{}{}", body("a", 1), body("b", 2));
    let mut x = file("x.rs", &split, Mode::Exact);
    x.test_lines = 2;
    let mut files: Vec<File> = production_file(&x).into_iter().collect();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].lines, count_lines(&split) - 2);
    files.push(file("y.rs", &joined, Mode::Exact));
    let found = run(&files, &Duplication::default());
    // The test item is on lines 12 and 13 of `x.rs`. No copy spans them.
    for group in &found.groups {
        for instance in group.instances.iter().filter(|i| i.file == "x.rs") {
            assert!(
                instance.end_line < 12 || instance.start_line > 13,
                "{instance:?}"
            );
        }
    }
    assert_eq!(found.groups.len(), 2, "{:?}", found.groups);
}

#[test]
fn production_mode_leaves_out_a_test_file() {
    let mut x = file("x.rs", &body("a", 1), Mode::Exact);
    x.test_only = true;
    assert!(production_file(&x).is_none());
}

#[test]
fn two_copies_in_two_files_form_one_group() {
    let settings = Duplication::default();
    let files = [
        file("a/x.rs", &body("one", 2), settings.mode),
        file(
            "b/y.rs",
            &format!("const A: u8 = 1;\n{}", body("one", 2)),
            settings.mode,
        ),
    ];
    let found = run(&files, &settings);
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    let group = &found.groups[0];
    let places: Vec<(&str, u32, u32)> = group
        .instances
        .iter()
        .map(|i| (i.file.as_str(), i.start_line, i.end_line))
        .collect();
    assert_eq!(places, vec![("a/x.rs", 1, 11), ("b/y.rs", 2, 12)]);
    assert!(group.fingerprint.starts_with("dup:"));
    assert_eq!(group.actions[0].kind, "extract-shared");
    assert_eq!(found.stats.duplicated_lines, 22);
    assert_eq!(found.stats.total_lines, 23);
    assert_eq!(found.families.len(), 1);
}

#[test]
fn three_copies_give_one_group_with_three_instances() {
    let settings = Duplication::default();
    // The names differ, so the clone starts after the name. A different item
    // after each copy keeps the clone to the function.
    let source = format!(
        "{}struct P;\n{}enum Q {{}}\n{}",
        body("a", 2),
        body("b", 2),
        body("c", 2)
    );
    let found = run(&[file("x.rs", &source, settings.mode)], &settings);
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    assert_eq!(found.groups[0].instances.len(), 3);
}

#[test]
fn a_clone_under_the_line_limit_is_dropped() {
    let settings = Duplication {
        min_lines: 20,
        ..Duplication::default()
    };
    let files = [
        file("x.rs", &body("a", 2), settings.mode),
        file("y.rs", &body("a", 2), settings.mode),
    ];
    assert!(run(&files, &settings).groups.is_empty());
}

#[test]
fn loose_mode_matches_renamed_copies_and_exact_mode_does_not() {
    let exact = Duplication::default();
    let loose = Duplication {
        mode: Mode::Loose,
        ..Duplication::default()
    };
    let make = |mode| {
        [
            file("x.rs", &body("a", 2).replace("total", "sum"), mode),
            file("y.rs", &body("a", 7), mode),
        ]
    };
    assert_eq!(run(&make(Mode::Exact), &exact).groups.len(), 0);
    assert_eq!(run(&make(Mode::Loose), &loose).groups.len(), 1);
}

#[test]
fn a_suppression_comment_removes_the_instance_and_the_group() {
    let settings = Duplication::default();
    let files = [
        file(
            "x.rs",
            &format!(
                "// fallow-ignore-next-line code-duplication\n{}",
                body("a", 2)
            ),
            settings.mode,
        ),
        file("y.rs", &body("a", 2), settings.mode),
    ];
    let refs: Vec<&File> = files.iter().collect();
    // The comment is on line 1 of `x.rs`, so the copy at line 2 is hidden.
    let hides = |path: &str, line: u32| path == "x.rs" && line == 2;
    let found = detect(&refs, &settings, &Limits::default(), &hides).unwrap_or_default();
    assert!(found.groups.is_empty());
}

#[test]
fn skip_local_drops_a_group_in_one_folder() {
    let settings = Duplication {
        skip_local: true,
        ..Duplication::default()
    };
    let files = [
        file("src/x.rs", &body("a", 2), settings.mode),
        file("src/y.rs", &body("a", 2), settings.mode),
    ];
    assert!(run(&files, &settings).groups.is_empty());
}

#[test]
fn merged_ranges_join_overlaps_and_touching_lines_only_on_request() {
    let mut ranges = RangeSet::default();
    ranges.insert(1, 3, false);
    ranges.insert(4, 6, false);
    assert_eq!(
        ranges
            .ranges
            .iter()
            .map(|(&a, &b)| (a, b))
            .collect::<Vec<_>>(),
        vec![(1, 3), (4, 6)]
    );
    ranges.insert(2, 5, false);
    assert_eq!(
        ranges
            .ranges
            .iter()
            .map(|(&a, &b)| (a, b))
            .collect::<Vec<_>>(),
        vec![(1, 6)]
    );
    let mut lines = RangeSet::default();
    lines.insert(1, 3, true);
    lines.insert(4, 6, true);
    assert_eq!(
        lines
            .ranges
            .iter()
            .map(|(&a, &b)| (a, b))
            .collect::<Vec<_>>(),
        vec![(1, 6)]
    );
    assert!(lines.contains(2, 6));
    assert!(!lines.contains(2, 7));
}

/// A data table: one long run of the same two tokens, `1` and `,`.
fn table(values: usize) -> String {
    format!("static T: &[u32] = &[{}];\n", "1, ".repeat(values))
}

#[test]
fn a_long_periodic_run_keeps_the_search_fast_and_finds_the_real_clone() {
    let settings = Duplication::default();
    let files = [
        file(
            "a/x.rs",
            &format!("{}{}", table(40_000), body("one", 2)),
            settings.mode,
        ),
        file("b/y.rs", &body("one", 2), settings.mode),
    ];
    let started = std::time::Instant::now();
    let found = run(&files, &settings);
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 10, "the search took {elapsed:?}");
    let across = found
        .groups
        .iter()
        .filter(|group| group.instances.iter().any(|i| i.file == "b/y.rs"))
        .count();
    assert_eq!(across, 1, "{:?}", found.groups);
    // The table gives at most a few groups, not one group for each length.
    assert!(found.groups.len() <= 4, "{} groups", found.groups.len());
}

#[test]
fn a_file_over_the_token_budget_is_skipped_with_a_reason() {
    let settings = Duplication::default();
    let limits = Limits {
        max_file_tokens: 500,
        ..Limits::default()
    };
    let files = [
        file("big.rs", &table(1000), settings.mode),
        file("x.rs", &body("a", 2), settings.mode),
        file("y.rs", &body("a", 2), settings.mode),
    ];
    let Ok(found) = run_limited(&files, &settings, &limits) else {
        panic!("the search finishes");
    };
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    assert_eq!(found.skipped.len(), 1, "{:?}", found.skipped);
    assert_eq!(found.skipped[0].path, "big.rs");
    assert!(
        found.skipped[0].reason.contains("over the limit of 500"),
        "{}",
        found.skipped[0].reason
    );
    assert_eq!(found.stats.total_files, 2);
}

#[test]
fn a_repeat_with_many_places_keeps_the_first_places() {
    let settings = Duplication::default();
    let limits = Limits {
        max_places: 3,
        ..Limits::default()
    };
    let files: Vec<File> = (0..6)
        .map(|index| file(&format!("f{index}.rs"), &body("a", 2), settings.mode))
        .collect();
    let Ok(found) = run_limited(&files, &settings, &limits) else {
        panic!("the search finishes");
    };
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    assert_eq!(found.groups[0].instances.len(), 3);
    let again = run_limited(&files, &settings, &limits).unwrap_or_default();
    assert_eq!(found.groups[0].instances, again.groups[0].instances);
}

#[test]
fn the_search_stops_at_the_deadline() {
    let settings = Duplication::default();
    let limits = Limits {
        deadline: std::time::Duration::ZERO,
        ..Limits::default()
    };
    let files = [
        file("x.rs", &body("a", 2), settings.mode),
        file("y.rs", &body("a", 2), settings.mode),
    ];
    assert!(run_limited(&files, &settings, &limits).is_err());
}

#[test]
fn columns_on_a_long_line_cost_no_rescan_of_the_line() {
    let line = "1, ".repeat(100_000);
    let index = LineIndex::new(&line);
    let started = std::time::Instant::now();
    let mut last = 0;
    for offset in (0..line.len()).step_by(3) {
        last = index
            .position(ra_ap_syntax::TextSize::from(
                u32::try_from(offset).unwrap_or(0),
            ))
            .1;
    }
    assert_eq!(last as usize, line.len() - 2);
    assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
    let wide = "é, 1";
    let index = LineIndex::new(wide);
    assert_eq!(index.position(ra_ap_syntax::TextSize::from(4)), (1, 4));
}

#[test]
fn adjacent_identical_functions_before_another_pub_fn_form_one_group() {
    let pub_body = |name: &str| format!("pub {}", body(name, 2));
    let two_source = format!(
        "{}\n{}\npub fn tail(x: u32) -> u32 {{\n    x + 1\n}}\n",
        pub_body("first"),
        pub_body("second")
    );
    let three_source = format!(
        "{}\n{}\n{}\npub fn tail(x: u32) -> u32 {{\n    x + 1\n}}\n",
        pub_body("first"),
        pub_body("second"),
        pub_body("third")
    );
    for mode in [Mode::Exact, Mode::Structural, Mode::Loose] {
        let settings = Duplication {
            mode,
            ..Duplication::default()
        };
        for (source, copies) in [(&two_source, 2), (&three_source, 3)] {
            let found = run(&[file("x.rs", source, mode)], &settings);
            assert_eq!(found.groups.len(), 1, "mode {mode:?}: {:?}", found.groups);
            assert_eq!(
                found.groups[0].instances.len(),
                copies,
                "mode {mode:?}: {:?}",
                found.groups
            );
        }
    }
}

#[test]
fn adjacent_else_if_branches_form_one_group() {
    let branch = "\
        let mut total = 0;
        for item in items {
            if *item > limit {
                total += item * 2;
            } else {
                total -= 1;
            }
        }
        total += limit * 3 - items.len() as u32;";
    let source = format!(
        "pub fn chain(items: &[u32], limit: u32, kind: u8) -> u32 {{\n    if kind == 1 {{\n{branch}\n    }} else if kind == 2 {{\n{branch}\n    }} else if kind == 3 {{\n        limit\n    }} else {{\n        0\n    }}\n}}\n"
    );
    let settings = Duplication {
        min_tokens: 30,
        ..Duplication::default()
    };
    let found = run(&[file("x.rs", &source, settings.mode)], &settings);
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    assert_eq!(found.groups[0].instances.len(), 2, "{:?}", found.groups);
}

#[test]
fn two_instances_starting_on_one_line_keep_distinct_finding_ids() {
    let group = CloneGroup {
        fingerprint: "dup:01234567".to_owned(),
        instances: vec![
            Instance {
                file: "src/lib.rs".to_owned(),
                start_line: 10,
                end_line: 10,
                start_col: 1,
                end_col: 20,
                functions: Vec::new(),
            },
            Instance {
                file: "src/lib.rs".to_owned(),
                start_line: 10,
                end_line: 15,
                start_col: 22,
                end_col: 2,
                functions: Vec::new(),
            },
        ],
        token_count: 30,
        line_count: 6,
        actions: Vec::new(),
    };
    let summary = Summary {
        mode: "exact",
        min_tokens: 30,
        min_lines: 5,
        production: false,
        stats: Stats::default(),
        generated_files: 0,
        clone_families: Vec::new(),
        skipped_files: Vec::new(),
    };
    let report = Report::new("duplication", summary, vec![group]);
    let findings = shared_findings(&report);
    assert_eq!(findings.len(), 2);
    assert_ne!(findings[0].id, findings[1].id);
}

#[test]
fn a_third_loop_does_not_hide_two_equal_loops() {
    let copy = "\
    for item in a.iter().zip(b) {
        if *item.0 > limit {
            total += item.0 * 3 + item.1;
        } else if *item.1 > limit {
            total += item.1 * 5 + item.0;
        } else {
            total += 1;
        }
    }
";
    let source = format!(
        "pub fn sums(a: &[u32], b: &[u32], limit: u32) -> u32 {{\n    let mut total = 0;\n{copy}{copy}    for other in b {{\n        total += other;\n    }}\n    total\n}}\n"
    );
    let settings = Duplication::default();
    let found = run(&[file("x.rs", &source, settings.mode)], &settings);
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    let lines: Vec<(u32, u32)> = found.groups[0]
        .instances
        .iter()
        .map(|instance| (instance.start_line, instance.end_line))
        .collect();
    assert_eq!(lines, vec![(3, 11), (12, 20)]);
}

/// The raw groups of one file: the length and the first token of each place.
/// `text` ends with a unique value, as each file in the sequence does.
fn raw(text: &[u32], max_places: usize) -> Vec<(usize, Vec<usize>)> {
    raw_in_files(text, &[0], max_places)
        .into_iter()
        .map(|(length, places)| {
            let starts = places.into_iter().map(|(_, start)| start).collect();
            (length, starts)
        })
        .collect()
}

/// The raw groups of one or more files: the length and `(file, start)` of each
/// place.
fn raw_in_files(
    text: &[u32],
    starts: &[usize],
    max_places: usize,
) -> Vec<(usize, Vec<(usize, usize)>)> {
    let limits = Limits {
        max_places,
        ..Limits::default()
    };
    let clock = Clock {
        started: std::time::Instant::now(),
        deadline: limits.deadline,
    };
    raw_groups(
        Joined {
            text,
            alphabet: 100,
            starts,
        },
        5,
        &limits,
        &clock,
        &|_| true,
    )
    .unwrap_or_default()
    .iter()
    .map(|group| {
        let places = group
            .places
            .iter()
            .map(|place| (place.file, place.start))
            .collect();
        (group.length, places)
    })
    .collect()
}

const COPY: [u32; 7] = [20, 21, 22, 23, 24, 25, 26];

#[test]
fn a_repeat_over_the_end_of_a_copy_gives_the_group_of_the_copy() {
    // `shared` tokens of the copy follow the last copy.
    let text = |copies: usize, shared: usize| {
        let mut text = vec![1];
        text.extend(COPY.repeat(copies));
        text.extend(&COPY[..shared]);
        text.extend([2, 99]);
        text
    };
    assert_eq!(raw(&text(2, 3), 128), vec![(7, vec![1, 8])]);
    assert_eq!(raw(&text(3, 3), 128), vec![(7, vec![1, 8, 15])]);
    // The minimum is 5 tokens, so the 6 shared tokens are a clone too.
    assert_eq!(
        raw(&text(2, 6), 128),
        vec![(7, vec![1, 8]), (6, vec![1, 8, 15])]
    );
}

#[test]
fn a_copy_that_holds_a_shorter_copy_gives_both_groups() {
    // `a b a` follows itself in the first run, and `a b` in the second run.
    let (a, b) = ([10, 11], [20, 21, 22]);
    let whole = [&a[..], &b, &a].concat();
    let mut text = vec![1];
    text.extend(whole.repeat(2));
    text.extend([10, 2]);
    text.extend(&whole);
    text.extend(b);
    text.extend(a);
    text.extend([3, 99]);
    assert_eq!(
        raw(&text, 128),
        vec![(7, vec![1, 8, 17]), (5, vec![1, 8, 17, 22])]
    );
}

#[test]
fn a_run_with_more_copies_than_the_place_limit_gives_the_copy_one_time() {
    // The token after the run sets the order of the suffixes, and that order
    // sets the places that a repeat keeps. Each order has a case.
    for after in [1, 40] {
        let mut text = vec![30];
        text.extend(COPY.repeat(12));
        text.extend([20, 21, 22, after]);
        for separate in [2, 3] {
            text.extend(COPY);
            text.push(separate);
        }
        text.push(99);
        assert_eq!(raw(&text, 3), vec![(7, vec![1, 8, 15])], "{after}");
    }
}

#[test]
fn short_copy_under_min_lines_does_not_hide_longer_cross_file_clone() {
    let s1 = "    out.sort();\n    out.push(limit * 2 + 1);\n";
    let s2 = "    out.push(items.iter().map(|x| x * 3 + limit).filter(|x| *x > 7).sum());\n    out.push(items.iter().map(|x| x - 7).max().unwrap_or(limit));\n";
    let a = format!(
        "pub fn alpha(items: &[u32], out: &mut Vec<u32>, limit: u32) {{\n    if limit > 1 {{ out.clear(); }}\n{s1}{s2}{s1}{s2}{s1}    let _ = limit;\n}}\n"
    );
    let b = format!(
        "pub fn beta(items: &[u32], out: &mut Vec<u32>, limit: u32) {{\n{s1}{s2}{s1}    drop(items);\n}}\n"
    );
    let settings = Duplication::default();
    let found = run(
        &[
            file("a.rs", &a, settings.mode),
            file("b.rs", &b, settings.mode),
        ],
        &settings,
    );
    assert_eq!(found.groups.len(), 1, "{:?}", found.groups);
    assert_eq!(found.groups[0].instances.len(), 2, "{:?}", found.groups);

    let shorter = Duplication {
        min_lines: 4,
        ..Duplication::default()
    };
    let found_short = run(
        &[
            file("a.rs", &a, shorter.mode),
            file("b.rs", &b, shorter.mode),
        ],
        &shorter,
    );
    assert_eq!(found_short.groups.len(), 1, "{:?}", found_short.groups);
    assert_eq!(
        found_short.groups[0].instances.len(),
        3,
        "{:?}",
        found_short.groups
    );
}

#[test]
fn overlapping_repeat_with_long_remainder_keeps_longer_group() {
    // Two copies plus 5 shared tokens (the minimum), and a separate occurrence
    // of the full 12-token repeat so both the 12-token and 7-token groups stay.
    let mut text = vec![1];
    text.extend(COPY.repeat(2));
    text.extend(&COPY[..5]);
    text.push(2);
    text.extend(COPY);
    text.extend(&COPY[..5]);
    text.extend([3, 99]);
    let found = raw(&text, 128);
    assert_eq!(
        found,
        vec![
            (12, vec![1, 21]),
            (7, vec![1, 8, 21]),
            (5, vec![1, 8, 15, 21, 28])
        ]
    );
}

#[test]
fn overlap_distance_ignores_places_in_different_files() {
    // Same repeat in two files at starts 1 and 7 (difference 6 < length 10).
    // Because the places are in different files, no copy group is split off.
    let repeat: [u32; 10] = [20, 21, 22, 23, 24, 25, 26, 27, 28, 29];
    let mut text = vec![1];
    text.extend(repeat);
    text.push(98);
    let second_file = text.len();
    text.extend([2, 3, 4, 5, 6, 7, 8]);
    text.extend(repeat);
    text.push(99);
    assert_eq!(
        raw_in_files(&text, &[0, second_file], 128),
        vec![(10, vec![(0, 1), (1, 7)])]
    );
}

#[test]
fn structural_mode_preserves_closure_captures_variants_and_field_names() {
    let settings = Duplication {
        mode: Mode::Structural,
        min_tokens: 15,
        min_lines: 3,
        ..Duplication::default()
    };

    // 1. Closure parameter must not collide with an outer local variable slot.
    let closure_a = "pub fn a(total: u32, xs: &[u32]) -> u32 {\n    xs.iter().map(|item| item * total + item + total).sum()\n}\n";
    let closure_b = "pub fn b(total: u32, xs: &[u32]) -> u32 {\n    xs.iter().map(|item| item * item + item + item).sum()\n}\n";
    let found = run(
        &[
            file("ca.rs", closure_a, Mode::Structural),
            file("cb.rs", closure_b, Mode::Structural),
        ],
        &settings,
    );
    assert!(
        found.groups.is_empty(),
        "closure param collided with outer local: {:?}",
        found.groups
    );

    // 2. Match arm unit variants / constants are not local bindings.
    let pat_a = "pub fn pa(x: Kind) -> u32 {\n    match x {\n        Alpha => 10 + 20 + 30,\n        Beta => 40 + 50 + 60,\n    }\n}\n";
    let pat_b = "pub fn pb(x: Kind) -> u32 {\n    match x {\n        Gamma => 10 + 20 + 30,\n        Delta => 40 + 50 + 60,\n    }\n}\n";
    let found = run(
        &[
            file("pa.rs", pat_a, Mode::Structural),
            file("pb.rs", pat_b, Mode::Structural),
        ],
        &settings,
    );
    assert!(
        found.groups.is_empty(),
        "match arm variants were blinded as locals: {:?}",
        found.groups
    );

    // 3. Struct literal field names are preserved even when a local shares the name.
    let field_a = "pub fn fa(width: u32, height: u32) -> Shape {\n    Shape { width: width, height: height }\n}\n";
    let field_b = "pub fn fb(user_id: u32, org_id: u32) -> Shape {\n    Shape { user_id: user_id, org_id: org_id }\n}\n";
    let found = run(
        &[
            file("fa.rs", field_a, Mode::Structural),
            file("fb.rs", field_b, Mode::Structural),
        ],
        &settings,
    );
    assert!(
        found.groups.is_empty(),
        "struct literal field names were blinded: {:?}",
        found.groups
    );
}
