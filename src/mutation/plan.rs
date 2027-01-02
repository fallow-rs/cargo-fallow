//! Builds the list of mutants of one package.

use std::ops::Range;

use crate::mutation::coverage::LineRange;
use crate::mutation::equivalent::Reason;
use crate::mutation::files::CrateFile;
use crate::mutation::id::id_text;
use crate::mutation::report::MutantRow;
use crate::mutation::rewrites::{FileRewrites, ProbeSpot, Rewrite, find_rewrites, schema_sites};
use crate::mutation::schema::mutated_text;
use crate::mutation::sites::{Group, Shape, Site};
use crate::mutation::status::{Status, Tier};

/// The longest text of the `original` field, in bytes.
const ORIGINAL_LIMIT: usize = 120;

/// One mutant with its row of the report.
#[derive(Debug, Clone)]
pub struct Planned {
    /// The stable id.
    pub id: u64,
    /// The index of the file.
    pub file: usize,
    /// The range of the report row. The tests that execute its lines run.
    pub report_range: Range<usize>,
    /// The range to replace in a rebuild. It can also hold the operands around
    /// [`Self::report_range`], and a test that executes only those tells nothing.
    pub range: Range<usize>,
    /// The new text of the range in a rebuild.
    pub text: String,
    /// True when the mutant is in a constant context. A coverage map says nothing
    /// about such code, because the compiler can evaluate it.
    pub constant: bool,
    /// The place of the probe in a rebuild.
    pub probe: ProbeSpot,
    /// Why the mutant cannot change a result, when the syntax proves it.
    pub equivalent: Option<Reason>,
    /// The offset of the line and the column of the row: the operator of a binary
    /// expression, else the start of the change.
    pub position: usize,
    /// The row of the report.
    pub row: MutantRow,
}

/// Adds the rebuild mutants with a schema form to the schema sites of each file.
/// Such a mutant then runs in the schema build. When it breaks that build, the
/// removal loop moves it back to the rebuild tier.
pub fn move_into_schema(files: &mut [CrateFile]) {
    for file in files {
        let Ok(found) = find_rewrites(&file.original, file.edition, &file.path) else {
            continue;
        };
        file.found.sites.extend(schema_sites(&found.rewrites));
        // Outer sites first. At one range, a site of a rebuild operator is the
        // outer one, and the order of the other sites stays.
        file.found.sites.sort_by_key(|site| {
            (
                site.range.start,
                std::cmp::Reverse(site.range.end),
                site.origin.is_none(),
            )
        });
    }
}

/// Removes the rebuild mutants that [`move_into_schema`] put into the schema.
pub fn keep_rebuild_only(rewrites: &mut [FileRewrites]) {
    for file in rewrites {
        file.rewrites.retain(|rewrite| rewrite.schema.is_none());
    }
}

/// The rebuild mutants of each file.
pub fn rewrites_of(files: &[CrateFile]) -> Vec<FileRewrites> {
    files
        .iter()
        .map(|file| {
            // The walk of the sites parsed this text, so an error here only
            // leaves the file without rebuild mutants.
            find_rewrites(&file.original, file.edition, &file.path).unwrap_or_default()
        })
        .collect()
}

/// The mutants of the schema tier, by file and offset.
pub fn schema_mutants(files: &[CrateFile]) -> Vec<Planned> {
    site_planned(files, Tier::Schema, |site| site.form.in_schema())
}

/// The mutants of the rebuild tier, by file and offset.
pub fn rebuild_mutants(files: &[CrateFile], rewrites: &[FileRewrites]) -> Vec<Planned> {
    let mut planned = site_planned(files, Tier::Rebuild, |site| !site.form.in_schema());
    for (index, file) in files.iter().enumerate() {
        for rewrite in &rewrites[index].rewrites {
            planned.push(rebuild_mutant(file, index, rewrite));
        }
    }
    planned
}

fn site_planned(files: &[CrateFile], tier: Tier, keep: impl Fn(&Site) -> bool) -> Vec<Planned> {
    let mut planned = Vec::new();
    for (index, file) in files.iter().enumerate() {
        for site in file.found.sites.iter().filter(|site| keep(site)) {
            for mutant in &site.mutants {
                // A mutant of a rebuild operator keeps the range and the text of its
                // rewrite, so its row is the same in each tier, and a rebuild of it
                // applies the same text.
                let (range, text, replacement) = match &mutant.text {
                    Some(text) => (site.report_range().clone(), text.clone(), text.as_str()),
                    None => (
                        site.range.clone(),
                        mutated_text(&file.original, site, mutant),
                        mutant.replacement,
                    ),
                };
                let report_range = range.clone();
                let group = mutant.group.map(|group| (group, &site.range));
                let (range, text) = grouped(&file.original, group, range, text);
                let position = operator_position(site);
                planned.push(Planned {
                    id: mutant.id,
                    file: index,
                    row: row(
                        file,
                        &RowInput {
                            tier,
                            id: mutant.id,
                            operator: mutant.operator,
                            range: &report_range,
                            position,
                            replacement,
                            item: &site.item,
                            under_cfg: site.under_cfg,
                        },
                    ),
                    // Only a mutant of a schema operator can start as a rebuild,
                    // and its site is an expression.
                    probe: ProbeSpot::Wrap(range.clone()),
                    report_range,
                    range,
                    text,
                    constant: false,
                    equivalent: mutant.equivalent,
                    position,
                });
            }
        }
    }
    planned
}

/// The range and the text of a rebuild, with parentheses where necessary.
fn grouped(
    original: &str,
    group: Option<(Group, &Range<usize>)>,
    range: Range<usize>,
    text: String,
) -> (Range<usize>, String) {
    let Some((kind, group)) = group else {
        return (range, text);
    };
    let before = &original[group.start..range.start];
    let after = &original[range.end..group.end];
    (group.clone(), kind.render(before, &text, after))
}

fn rebuild_mutant(file: &CrateFile, index: usize, rewrite: &Rewrite) -> Planned {
    let (range, text) = grouped(
        &file.original,
        rewrite.group.as_ref().map(|(group, range)| (*group, range)),
        rewrite.range.clone(),
        rewrite.replacement.clone(),
    );
    Planned {
        id: rewrite.id,
        file: index,
        report_range: rewrite.range.clone(),
        range,
        text,
        constant: rewrite.constant,
        probe: rewrite.probe.clone(),
        equivalent: rewrite.equivalent,
        position: rewrite.range.start,
        row: row(
            file,
            &RowInput {
                tier: Tier::Rebuild,
                id: rewrite.id,
                operator: rewrite.operator,
                range: &rewrite.range,
                position: rewrite.range.start,
                replacement: &rewrite.replacement,
                item: &rewrite.item,
                under_cfg: rewrite.under_cfg,
            },
        ),
    }
}

struct RowInput<'a> {
    tier: Tier,
    id: u64,
    operator: &'static str,
    range: &'a Range<usize>,
    /// The offset that the report points at.
    position: usize,
    replacement: &'a str,
    item: &'a str,
    under_cfg: bool,
}

/// The offset of the operator of a binary site, else the start of the site. A chain
/// such as `a && b && c` has some sites with one start, so only the operator tells
/// them apart.
fn operator_position(site: &Site) -> usize {
    match site.shape {
        Shape::Binary { operator_start, .. } => operator_start,
        Shape::Condition | Shape::Splice { .. } | Shape::Block | Shape::ArmGuard { .. } => {
            site.report_range().start
        }
    }
}

fn row(file: &CrateFile, input: &RowInput<'_>) -> MutantRow {
    let (line, column) = line_and_column(&file.original, input.position);
    MutantRow {
        id: id_text(input.id),
        tier: input.tier,
        operator: input.operator,
        file: file.path.clone(),
        item: input.item.to_owned(),
        line,
        column,
        original: short_text(&file.original[input.range.clone()]),
        replacement: short_text(input.replacement),
        status: Status::Pending,
        reason: None,
        killed_by: None,
        killers: Vec::new(),
        retried: false,
        removed_from_schema: false,
        under_cfg: file.under_cfg || input.under_cfg,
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

/// The line and the byte column of an offset of the original text. The schema
/// build can move code, so a report never reads a position from a build.
fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let column = offset - before.rfind('\n').map_or(0, |at| at + 1) + 1;
    (line, column)
}

/// The first and the last line of a range of the original text.
pub fn lines_of(text: &str, range: &Range<usize>) -> LineRange {
    let mut start = range.start.min(text.len());
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = range.end.saturating_sub(1).max(start).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let (first, _) = line_and_column(text, start);
    let (last, _) = line_and_column(text, end);
    let line = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    (line(first), line(last))
}

/// The text in one line of at most [`ORIGINAL_LIMIT`] bytes.
fn short_text(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut end = line.len().min(ORIGINAL_LIMIT);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::mutation::rewrites::apply;

    #[test]
    fn a_binary_site_points_at_its_operator() {
        let text = concat!(
            "fn f(a: bool, b: bool, c: bool) -> bool {\n",
            "    a\n",
            "    && b\n",
            "    && c /* left */\n",
            "        && a // && b\n",
            "        && b /* a /* && */ c */  // left\r\n",
            "    /* é */ && c\n",
            "}\n",
        );
        let Ok(found) = crate::mutation::sites::find_sites(
            text,
            crate::parse::Edition::Edition2021,
            "src/lib.rs",
        ) else {
            panic!("the source parses");
        };
        let places: Vec<(usize, usize)> = found
            .sites
            .iter()
            .map(|site| line_and_column(text, operator_position(site)))
            .collect();
        assert_eq!(places, [(7, 14), (6, 9), (5, 9), (4, 5), (3, 5)]);
    }

    #[test]
    fn line_and_column_start_at_one() {
        assert_eq!(line_and_column("ab\ncd", 0), (1, 1));
        assert_eq!(line_and_column("ab\ncd", 1), (1, 2));
        assert_eq!(line_and_column("ab\ncd", 3), (2, 1));
        assert_eq!(line_and_column("ab\ncd", 4), (2, 2));
    }

    #[test]
    fn a_range_gives_its_first_and_last_line() {
        let text = "a\nb c\nd\n";
        assert_eq!(lines_of(text, &(0..1)), (1, 1));
        assert_eq!(lines_of(text, &(2..5)), (2, 2));
        assert_eq!(lines_of(text, &(2..7)), (2, 3));
        // The newline at the end of a range is still on the line of the range.
        assert_eq!(lines_of(text, &(2..6)), (2, 2));
        assert_eq!(lines_of(text, &(2..2)), (2, 2));
    }

    #[test]
    fn lines_of_handles_a_range_ending_with_a_multibyte_char() {
        let text = "a\ncafé";
        assert_eq!(lines_of(text, &(2..text.len())), (2, 2));
        let single = "é";
        assert_eq!(lines_of(single, &(0..single.len())), (1, 1));
    }

    #[test]
    fn short_text_keeps_one_line_and_a_char_boundary() {
        assert_eq!(short_text("a == b\n  && c"), "a == b && c");
        assert_eq!(short_text(""), "");
        let long = "é".repeat(100);
        let short = short_text(&long);
        assert!(short.len() <= ORIGINAL_LIMIT);
        assert!(short.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_multiline_replacement_collapses_in_the_row_but_stays_exact_in_text() {
        let source = "fn f(x: u64) -> u32 {\n    x\n        as u32\n        >> 3\n}\n";
        let Ok(found) = find_rewrites(source, crate::parse::Edition::Edition2021, "src/lib.rs")
        else {
            panic!("the source parses");
        };
        let file = CrateFile {
            path: "src/lib.rs".to_owned(),
            original: source.to_owned(),
            edition: crate::parse::Edition::Edition2021,
            found: crate::mutation::sites::FileSites::default(),
            under_cfg: false,
            is_root: true,
        };
        let planned = rebuild_mutants(&[file], &[found]);
        let Some(shift) = planned
            .iter()
            .find(|item| item.row.operator == "arithmetic-operator")
        else {
            panic!("the shift is planned");
        };
        assert_eq!(shift.text, "(x\n        as u32)\n        <<");
        assert_eq!(shift.row.replacement, "(x as u32) <<");
    }

    /// The file of `source` with the sites of both tiers in the schema.
    fn file_of(source: &str) -> CrateFile {
        let edition = crate::parse::Edition::Edition2021;
        let Ok(found) = crate::mutation::sites::find_sites(source, edition, "src/lib.rs") else {
            panic!("the source parses: {source}");
        };
        let mut files = [CrateFile {
            path: "src/lib.rs".to_owned(),
            original: source.to_owned(),
            edition,
            found,
            under_cfg: false,
            is_root: true,
        }];
        move_into_schema(&mut files);
        let [file] = files;
        file
    }

    /// The text of `source` with one pair of parentheses around each binary
    /// expression and no other parentheses, so two texts of one program are equal.
    fn grouping(source: &str) -> String {
        use ra_ap_syntax::{NodeOrToken, SyntaxKind, SyntaxNode};
        fn write(node: &SyntaxNode, out: &mut String) {
            let binary = node.kind() == SyntaxKind::BIN_EXPR;
            out.push_str(if binary { "(" } else { "" });
            for child in node.children_with_tokens() {
                match child {
                    NodeOrToken::Node(child) => write(&child, out),
                    NodeOrToken::Token(token) => {
                        let paren = node.kind() == SyntaxKind::PAREN_EXPR
                            && matches!(token.kind(), SyntaxKind::L_PAREN | SyntaxKind::R_PAREN);
                        if !paren && !token.kind().is_trivia() {
                            out.push_str(token.text());
                            out.push(' ');
                        }
                    }
                }
            }
            out.push_str(if binary { ")" } else { "" });
        }
        let edition = crate::parse::Edition::Edition2021;
        let Ok(text) = crate::parse::with_parsed(source, edition, |file, _| {
            let mut out = String::new();
            write(ra_ap_syntax::AstNode::syntax(file), &mut out);
            out
        }) else {
            panic!("the source parses: {source}");
        };
        text
    }

    /// The rebuilds of `source` that are not the program of their schema arm, and the
    /// report columns of all its rebuilds.
    fn other_programs(source: &str) -> (Vec<String>, BTreeSet<usize>) {
        let files = [file_of(source)];
        let mut planned = schema_mutants(&files);
        planned.extend(rebuild_mutants(&files, &rewrites_of(&files)));
        let arms: Vec<(u64, String)> = files[0]
            .found
            .sites
            .iter()
            .filter(|site| site.shape != Shape::Block)
            .flat_map(|site| site.mutants.iter().map(move |mutant| (site, mutant)))
            .map(|(site, mutant)| {
                let arm = format!("({})", mutated_text(source, site, mutant));
                (mutant.id, apply(source, &site.range, &arm))
            })
            .collect();
        let pairs: Vec<(usize, String, &String)> = planned
            .iter()
            .flat_map(|plan| {
                let rebuild = apply(source, &plan.range, &plan.text);
                arms.iter()
                    .filter(|(id, _)| *id == plan.id)
                    .map(move |(_, arm)| (plan.row.column, rebuild.clone(), arm))
            })
            .collect();
        let columns = pairs.iter().map(|(column, ..)| *column).collect();
        let differs = pairs
            .into_iter()
            .filter(|(_, rebuild, arm)| grouping(rebuild) != grouping(arm))
            .map(|(_, rebuild, arm)| format!("{rebuild} is not {arm}"))
            .collect();
        (differs, columns)
    }

    /// A switch holds its arm as a unit. A rebuild must keep that unit when the new
    /// operator binds looser than the original one, or one id names two programs.
    #[test]
    fn a_rebuild_has_the_grouping_of_the_schema_arm_for_each_operator_pair() {
        let compares = |operator| matches!(operator, "==" | "!=" | "<" | "<=" | ">" | ">=");
        let operators = [
            "*", "/", "%", "+", "-", "<<", ">>", "&", "^", "|", "==", "!=", "<", "<=", ">", ">=",
            "&&", "||",
        ];
        for first in operators {
            // Rust has no chain of two comparisons.
            for second in operators
                .into_iter()
                .filter(|second| !(compares(first) && compares(second)))
            {
                let source = format!("fn f() {{ let _ = a {first} b {second} c; }}");
                let (differs, columns) = other_programs(&source);
                assert_eq!(columns.len(), 2, "each operator has a mutant: {source}");
                assert!(differs.is_empty(), "{}", differs.join("\n"));
            }
        }
    }

    /// A tighter replacement must keep the original operands in both tiers.
    #[test]
    fn arithmetic_swaps_keep_both_operands() {
        for (expr, replacement, expected) in [
            ("a - b * c", "+", "a - (b + c)"),
            ("a + b + c", "*", "(a + b) * c"),
            ("a - b / c", "/", "a / (b / c)"),
            ("a-*b", "/", "a / *b"),
        ] {
            let source = format!("fn f(a: A, b: B, c: C) {{ let _ = {expr}; }}");
            let files = [file_of(&source)];
            for plans in [
                schema_mutants(&files),
                rebuild_mutants(&files, &rewrites_of(&files)),
            ] {
                let expected =
                    grouping(&format!("fn f(a: A, b: B, c: C) {{ let _ = {expected}; }}"));
                assert!(
                    plans.iter().any(|plan| {
                        plan.row.replacement == replacement
                            && grouping(&apply(&source, &plan.range, &plan.text)) == expected
                    }),
                    "{expr} with {replacement}"
                );
            }
        }
    }

    /// In `a[0]` with ` & b` on the next line, a test can execute `a[0]` and no operator.
    /// The parentheses of a rebuild must not make such a test select the mutant.
    #[test]
    fn the_parentheses_of_a_rebuild_do_not_add_lines_to_the_mutant() {
        let source = "fn f(a: A) {\n    a[0]\n        & b\n        & c;\n}\n";
        let files = [file_of(source)];
        let mut planned = schema_mutants(&files);
        planned.extend(rebuild_mutants(&files, &rewrites_of(&files)));
        let lines: Vec<(LineRange, LineRange)> = planned
            .iter()
            .filter(|plan| plan.text.starts_with('('))
            .map(|plan| {
                let lines = |range| lines_of(source, range);
                (lines(&plan.range), lines(&plan.report_range))
            })
            .collect();
        // Each tier has a plan for `|` and one for `^`.
        assert_eq!(lines, [((2, 3), (3, 3)); 4]);
    }
}
