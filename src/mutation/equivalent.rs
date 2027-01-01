//! Finds the mutants that cannot change a result, so no test can detect them.
//!
//! A run leaves such a mutant out, because it always survives and it lowers the
//! score. `--list --skipped` shows each one with its reason. Each rule is a proof
//! from the syntax. An operator can be overloaded, so a rule about an operand
//! needs an operand with a known primitive type. When the syntax does not give the
//! type, the mutant stays in the run.

use std::collections::BTreeMap;
use std::ops::Range;

use ra_ap_syntax::ast::{self, HasAttrs, HasName, LiteralKind};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxText};
use serde::Serialize;

use crate::mutation::files::CrateFile;
use crate::mutation::operand_types::{Primitive, Types, literal};
use crate::mutation::plan::{Planned, rebuild_mutants, schema_mutants};
use crate::mutation::rewrites::FileRewrites;

/// Why a mutant cannot change a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "MutantSkipReason")]
pub enum Reason {
    /// Both operators give the other operand back, for example `x * 1` and `x / 1`.
    IdentityOperand,
    /// The guard is already the literal of the replacement.
    LiteralTruth,
    /// Both operands are integer literals, and both operators give one result.
    ProvenComparison,
    /// The body of the function already is the replacement value.
    SameValue,
    /// The value of a deleted match arm goes to another arm with the same body.
    SameArm,
}

impl Reason {
    /// Each reason, in the order of the report.
    pub const ALL: [Self; 5] = [
        Self::IdentityOperand,
        Self::LiteralTruth,
        Self::ProvenComparison,
        Self::SameValue,
        Self::SameArm,
    ];

    /// False for a replacement that is the body itself: it was never a mutant.
    pub fn is_planned(reason: Option<Self>) -> bool {
        reason != Some(Self::SameValue)
    }

    /// The wire spelling of the reason.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdentityOperand => "identity-operand",
            Self::LiteralTruth => "literal-truth",
            Self::ProvenComparison => "proven-comparison",
            Self::SameValue => "same-value",
            Self::SameArm => "same-arm",
        }
    }
}

/// One mutant that a run leaves out, because it cannot change a result.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct SkippedMutant {
    /// The stable id: 16 hexadecimal digits. `--inspect` accepts it.
    pub mutant_id: String,
    /// The operator name.
    pub operator: &'static str,
    /// Why the mutant cannot change a result.
    pub reason: Reason,
    /// The place of the change.
    pub location: Location,
    /// The change.
    pub change: Change,
}

/// The place of a skipped mutant.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SkippedMutantLocation")]
pub struct Location {
    /// The file, relative to the workspace root.
    pub file: String,
    /// The line, from 1.
    pub line: usize,
    /// The column, from 1, in bytes.
    pub column: usize,
    /// The byte offsets of the replaced text: the start and the end.
    pub span: [usize; 2],
}

/// The change of a skipped mutant.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SkippedMutantChange")]
pub struct Change {
    /// The start of the original text.
    pub from: String,
    /// The replacement text.
    pub to: String,
}

/// The number of skipped mutants of each reason. A reason with no mutant has 0.
pub fn count_by_reason(skipped: &[SkippedMutant]) -> BTreeMap<Reason, usize> {
    let mut counts: BTreeMap<Reason, usize> = Reason::ALL.map(|reason| (reason, 0)).into();
    for mutant in skipped {
        *counts.entry(mutant.reason).or_default() += 1;
    }
    counts
}

/// The mutants that the run left out of its plan. A replacement that is the body
/// itself was never a mutant of a run.
pub fn count_left_out(skipped: &[SkippedMutant]) -> usize {
    let left_out = |mutant: &&SkippedMutant| Reason::is_planned(Some(mutant.reason));
    skipped.iter().filter(left_out).count()
}

/// Sorts the mutants by place, so that the two tiers form one list.
pub fn sort(skipped: &mut [SkippedMutant]) {
    skipped.sort_by(|a, b| {
        let key = |mutant: &SkippedMutant| (mutant.location.span, mutant.mutant_id.clone());
        (&a.location.file, key(a)).cmp(&(&b.location.file, key(b)))
    });
}

/// Removes the equivalent mutants from the schema sites and returns them.
pub fn take_from_sites(files: &mut [CrateFile]) -> Vec<SkippedMutant> {
    let found = files.iter().any(|file| {
        let mut mutants = file.found.sites.iter().flat_map(|site| &site.mutants);
        mutants.any(|mutant| mutant.equivalent.is_some())
    });
    if !found {
        return Vec::new();
    }
    let skipped = records(files, schema_mutants(files));
    for file in files {
        file.found.sites.retain_mut(|site| {
            if site.form.in_schema() {
                site.mutants.retain(|mutant| mutant.equivalent.is_none());
            }
            !site.mutants.is_empty()
        });
    }
    skipped
}

/// Removes the equivalent mutants from the rebuild mutants and returns them.
pub fn take_from_rewrites(
    files: &[CrateFile],
    rewrites: &mut [FileRewrites],
) -> Vec<SkippedMutant> {
    let skipped = records(files, rebuild_mutants(files, rewrites));
    for file in rewrites {
        file.rewrites.retain(|rewrite| rewrite.equivalent.is_none());
    }
    skipped
}

fn records(files: &[CrateFile], planned: Vec<Planned>) -> Vec<SkippedMutant> {
    planned
        .into_iter()
        .filter_map(|planned| {
            let reason = planned.equivalent?;
            let Range { start, end } = planned.report_range;
            // The row of a comparison has the whole expression and the new operator.
            // The change here is the operator only, so `from` and `to` match.
            let (start, end, from) = if reason == Reason::ProvenComparison {
                let operator = comparison_operator(&files[planned.file].original, planned.position);
                let end = planned.position + operator.len();
                (planned.position, end, operator.to_owned())
            } else {
                (start, end, planned.row.original)
            };
            Some(SkippedMutant {
                reason,
                mutant_id: planned.row.id,
                operator: planned.row.operator,
                location: Location {
                    file: planned.row.file,
                    line: planned.row.line,
                    column: planned.row.column,
                    span: [start, end],
                },
                change: Change {
                    from,
                    to: planned.row.replacement,
                },
            })
        })
        .collect()
}

/// The comparison operator that starts at `position`.
fn comparison_operator(original: &str, position: usize) -> &str {
    let text = &original[position..];
    let end = text.find(|c| !matches!(c, '<' | '>' | '=' | '!'));
    &text[..end.unwrap_or(text.len())]
}

/// The reason why `replacement` gives the same result as the arithmetic or bitwise
/// operator of `binary`.
///
/// A floating-point sum has no rule: `-0.0 + 0.0` is `0.0`, and `-0.0 - 0.0` is
/// `-0.0`.
pub fn arithmetic(binary: &ast::BinExpr, replacement: &str, types: &Types) -> Option<Reason> {
    let kind = binary.op_token()?.kind();
    let (left, right) = (binary.lhs()?, binary.rhs()?);
    let swap = (kind, replacement.trim_end_matches('='));
    let int = |expr: &ast::Expr| types.of(expr) == Some(Primitive::Integer);
    // The literal decides a side only when the type of the other side is known.
    let same = match swap {
        (SyntaxKind::STAR | SyntaxKind::STAREQ, "/")
        | (SyntaxKind::SLASH | SyntaxKind::SLASHEQ, "*") => {
            (is_integer(&right, 1) && int(&left))
                || (is_float_one(&right) && types.of(&left) == Some(Primitive::Float))
        }
        (SyntaxKind::PLUS | SyntaxKind::PLUSEQ, "-")
        | (SyntaxKind::MINUS | SyntaxKind::MINUSEQ, "+")
        | (SyntaxKind::SHL | SyntaxKind::SHLEQ, ">>")
        | (SyntaxKind::SHR | SyntaxKind::SHREQ, "<<") => is_integer(&right, 0) && int(&left),
        (SyntaxKind::CARET | SyntaxKind::CARETEQ, "|") => {
            (is_integer(&right, 0) && int(&left)) || (is_integer(&left, 0) && int(&right))
        }
        _ => false,
    };
    same.then_some(Reason::IdentityOperand)
}

/// The reason why the minus sign of `prefix` has no effect: `-0` is `0`.
pub fn unary(prefix: &ast::PrefixExpr) -> Option<Reason> {
    let is_minus = prefix.op_token()?.kind() == SyntaxKind::MINUS;
    (is_minus && is_integer(&prefix.expr()?, 0)).then_some(Reason::IdentityOperand)
}

/// The reason why `replacement` gives the same result as the comparison of
/// `binary`. Only two integer literals have a known result, and only when each
/// integer type can hold them: `256u8` is `0` when the lint allows it.
pub fn comparison(binary: &ast::BinExpr, replacement: &str) -> Option<Reason> {
    const LARGEST: u128 = i8::MAX as u128;
    let (left, right) = (integer(&binary.lhs()?)?, integer(&binary.rhs()?)?);
    if left.max(right) > LARGEST {
        return None;
    }
    let result = |operator: &str| {
        Some(match operator {
            "==" => left == right,
            "!=" => left != right,
            "<" => left < right,
            "<=" => left <= right,
            ">" => left > right,
            ">=" => left >= right,
            _ => return None,
        })
    };
    let original = result(binary.op_token()?.text())?;
    (result(replacement)? == original).then_some(Reason::ProvenComparison)
}

/// The reason why the constant `replacement` does not change a guard.
pub fn guard(condition: &ast::Expr, replacement: &str) -> Option<Reason> {
    let ast::Expr::Literal(literal) = condition else {
        return None;
    };
    (literal.syntax().text() == replacement).then_some(Reason::LiteralTruth)
}

/// For each arm: the reason why the match gives the same result without it.
///
/// The value of the deleted arm goes to one of the next arms. Each of them, up to
/// the first `_`, must then have the same body and no guard, and no name of a
/// pattern can reach that body.
pub fn deleted_arms(arms: &[ast::MatchArm]) -> Vec<Option<Reason>> {
    let mut reasons = vec![None; arms.len()];
    // The one body of the arms after the current one, up to the first `_`.
    let mut next_body: Option<SyntaxText> = None;
    for (arm, reason) in arms.iter().zip(&mut reasons).rev() {
        let body = arm
            .expr()
            .filter(is_plain_value)
            .filter(|_| arm.guard().is_none() && !binds_a_name(arm))
            .map(|body| body.syntax().text());
        let is_same = body.is_some() && body == next_body;
        *reason = is_same.then_some(Reason::SameArm);
        // A `cfg` can remove the arm that takes the value.
        next_body = body.filter(|_| {
            let is_last = matches!(arm.pat(), Some(ast::Pat::WildcardPat(_)));
            arm.attrs().next().is_none() && (is_last || is_same)
        });
    }
    reasons
}

/// True when the text of the expression alone gives its value. A call, an operator
/// or an index can see the line of its own code, for example through
/// `#[track_caller]` or a panic message.
fn is_plain_value(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Literal(_) | ast::Expr::ContinueExpr(_) => true,
        ast::Expr::PathExpr(path) => path
            .syntax()
            .descendants()
            .all(|node| !ast::GenericArgList::can_cast(node.kind())),
        ast::Expr::PrefixExpr(prefix) => {
            prefix.op_token().map(|token| token.kind()) == Some(SyntaxKind::MINUS)
                && matches!(prefix.expr(), Some(ast::Expr::Literal(_)))
        }
        ast::Expr::ParenExpr(paren) => paren.expr().is_some_and(|inner| is_plain_value(&inner)),
        ast::Expr::RefExpr(reference) => {
            reference.expr().is_some_and(|inner| is_plain_value(&inner))
        }
        ast::Expr::TupleExpr(tuple) => tuple.fields().all(|field| is_plain_value(&field)),
        ast::Expr::ReturnExpr(value) => value.expr().is_none_or(|inner| is_plain_value(&inner)),
        ast::Expr::BreakExpr(value) => value.expr().is_none_or(|inner| is_plain_value(&inner)),
        ast::Expr::BlockExpr(block) => {
            block.modifier().is_none()
                && block.attrs().next().is_none()
                && block.stmt_list().is_some_and(|list| {
                    list.statements().next().is_none()
                        && list.tail_expr().is_none_or(|tail| is_plain_value(&tail))
                })
        }
        _ => false,
    }
}

/// True when the pattern can bind a name. `None` is the only name that is surely no
/// binding: `Some(V)` binds `V` when no constant has the name.
fn binds_a_name(arm: &ast::MatchArm) -> bool {
    arm.pat().is_none_or(|pat| {
        pat.syntax().descendants().any(|node| {
            node.kind() == SyntaxKind::MACRO_CALL
                || ast::IdentPat::cast(node).is_some_and(|ident| {
                    ident.pat().is_some() || ident.name().is_none_or(|name| name.text() != "None")
                })
        })
    })
}

/// The value of an integer literal, also inside parentheses.
fn integer(expr: &ast::Expr) -> Option<u128> {
    match expr {
        ast::Expr::ParenExpr(paren) => integer(&paren.expr()?),
        ast::Expr::Literal(token) if literal(expr) == Some(Primitive::Integer) => {
            match token.kind() {
                LiteralKind::IntNumber(number) => number.value().ok(),
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_integer(expr: &ast::Expr, value: u128) -> bool {
    integer(expr) == Some(value)
}

fn is_float_one(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::ParenExpr(paren) => paren.expr().is_some_and(|inner| is_float_one(&inner)),
        ast::Expr::Literal(token) => match token.kind() {
            LiteralKind::FloatNumber(number) => number.value_string().trim_end_matches('0') == "1.",
            LiteralKind::IntNumber(number) => {
                literal(expr) == Some(Primitive::Float) && number.value().is_ok_and(|v| v == 1)
            }
            _ => false,
        },
        _ => false,
    }
}
