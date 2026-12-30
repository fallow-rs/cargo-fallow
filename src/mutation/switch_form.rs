//! The form of the switch of an operator, so that the switch does not change the
//! code around it.
//!
//! The compiler converts the value of each arm of a `match` to one type, and it
//! drops the temporary values of an arm at the end of the arm. The first can select
//! another implementation of an operator around the switch. The second can end a
//! borrow or run a `drop` too early. A rebuild has no such change.

use std::ops::Range;

use ra_ap_syntax::ast::{self, HasArgList, HasLoopBody, LiteralKind};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};

use crate::mutation::operand_types::{Types, is_macro_call};
use crate::mutation::sites::range_of;
use crate::parse::Edition;

/// The parts of a switch that keep the code around it the same.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchForm {
    /// The operators of the arms can have different result types. Each arm then holds
    /// a tuple, because the compiler does not convert a tuple. The build fails when
    /// the types differ, and the mutant gets a rebuild.
    pub exact_type: bool,
    /// The operands, when a temporary value in one of them must live longer than an
    /// arm. The switch then evaluates them before it selects an arm.
    pub operands: Option<Operands>,
}

/// The parts of an operator expression, as byte ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operands {
    /// The left operand of a binary operator.
    pub left: Option<Operand>,
    /// The operator token.
    pub operator: Range<usize>,
    /// The right operand, or the only operand of a unary operator.
    pub right: Operand,
    /// The operator reads its operands through references, as each comparison does.
    pub by_reference: bool,
}

/// One operand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operand {
    /// The range of the operand.
    pub range: Range<usize>,
    /// A literal stays in the arms, so the lints of the compiler can read its value.
    pub is_literal: bool,
}

impl Operand {
    fn new(expr: &ast::Expr) -> Self {
        Self {
            range: range_of(expr.syntax()),
            is_literal: matches!(expr, ast::Expr::Literal(_)),
        }
    }
}

/// The names that hold the operands in a switch.
const LEFT: &str = "__fallow_left";
const RIGHT: &str = "__fallow_right";

impl Operands {
    /// The operands that the switch evaluates first, each with its name.
    pub fn evaluated(&self) -> impl Iterator<Item = (&Operand, &'static str)> {
        let left = self.left.iter().map(|left| (left, LEFT));
        left.chain([(&self.right, RIGHT)])
            .filter(|(operand, _)| !operand.is_literal)
    }

    /// The expression of an arm with `operator`.
    pub fn render(&self, original: &str, operator: &str) -> String {
        let text = |operand: &Operand, name: &str| match (operand.is_literal, self.by_reference) {
            (true, _) => original[operand.range.clone()].to_owned(),
            (false, true) => format!("*{name}"),
            (false, false) => name.to_owned(),
        };
        let right = text(&self.right, RIGHT);
        self.left.as_ref().map_or_else(
            || format!("{operator}{right}"),
            |left| format!("{} {operator} {right}", text(left, LEFT)),
        )
    }
}

impl SwitchForm {
    /// The text after the expression of an arm.
    pub const fn arm_end(&self) -> &'static str {
        if self.exact_type { ",)" } else { ")" }
    }

    /// The same form with each offset changed by `at`.
    pub fn map_offsets(mut self, at: impl Fn(usize) -> usize) -> Self {
        if let Some(operands) = &mut self.operands {
            let left = operands.left.as_mut().map(|left| &mut left.range);
            for range in [&mut operands.operator, &mut operands.right.range]
                .into_iter()
                .chain(left)
            {
                *range = at(range.start)..at(range.end);
            }
        }
        self
    }
}

/// The form of the switch around a binary expression, or `None` when no switch keeps
/// the life of its temporary values.
pub fn binary(expr: &ast::BinExpr, types: &Types, edition: Edition) -> Option<SwitchForm> {
    let (left, right) = (expr.lhs()?, expr.rhs()?);
    let (by_reference, is_assignment) = match expr.op_kind()? {
        // Rust drops the temporary values of each operand at the end of the operand.
        ast::BinaryOp::LogicOp(_) => return Some(SwitchForm::default()),
        ast::BinaryOp::CmpOp(_) => (true, false),
        ast::BinaryOp::ArithOp(_) => (false, false),
        ast::BinaryOp::Assignment { .. } => (false, true),
    };
    let exact_type = !by_reference && !is_assignment;
    let has_temporary = has_temporary(&left, by_reference || is_assignment, types)
        || has_temporary(&right, by_reference, types);
    if !has_temporary || ends_temporaries(expr.syntax(), exact_type, edition) {
        return Some(SwitchForm {
            exact_type,
            operands: None,
        });
    }
    // The left operand of an assignment is a place, and the type gives the order of
    // the two operands. So no switch can evaluate them first. A comparison and its
    // replacement use one trait, so they select one type for each operand.
    let has_own_types = [&left, &right]
        .into_iter()
        .all(|operand| matches!(operand, ast::Expr::Literal(_)) || has_own_type(operand));
    if is_assignment || !(by_reference || has_own_types) {
        return None;
    }
    Some(SwitchForm {
        exact_type,
        operands: Some(Operands {
            left: Some(Operand::new(&left)),
            operator: token_range(&expr.op_token()?),
            right: Operand::new(&right),
            by_reference,
        }),
    })
}

/// The form of the switch around a unary operator, or `None` when no switch gives the
/// same code as a rebuild.
pub fn prefix(expr: &ast::PrefixExpr, types: &Types, edition: Edition) -> Option<SwitchForm> {
    let operand = expr.expr()?;
    // Without the operator, the code around it uses the operand in its place. An arm
    // moves or copies the operand out of that place.
    if is_place(&operand) && is_used_in_place(expr.syntax()) && types.of(&operand).is_none() {
        return None;
    }
    let needs_operands =
        has_temporary(&operand, false, types) && !ends_temporaries(expr.syntax(), true, edition);
    if needs_operands && !has_own_type(&operand) {
        return None;
    }
    let operands = if needs_operands {
        Some(Operands {
            left: None,
            operator: token_range(&expr.op_token()?),
            right: Operand::new(&operand),
            by_reference: false,
        })
    } else {
        None
    };
    Some(SwitchForm {
        exact_type: true,
        operands,
    })
}

fn token_range(token: &ra_ap_syntax::SyntaxToken) -> Range<usize> {
    let range = token.text_range();
    usize::from(range.start())..usize::from(range.end())
}

/// True when `expr` can make a temporary value with a `drop`. `is_borrowed` tells
/// that the code around `expr` reads it through a reference. A value of `expr` is
/// then a temporary too. Each doubt gives `true`.
fn has_temporary(expr: &ast::Expr, is_borrowed: bool, types: &Types) -> bool {
    let part = |part: Option<ast::Expr>, is_borrowed| {
        part.is_none_or(|part| has_temporary(&part, is_borrowed, types))
    };
    let is_value = || is_borrowed && types.of(expr).is_none();
    match expr {
        ast::Expr::Literal(_) => false,
        // A borrow of a constant makes a new value.
        ast::Expr::PathExpr(path) => is_borrowed && !types.is_variable(path),
        ast::Expr::ParenExpr(paren) => part(paren.expr(), is_borrowed),
        ast::Expr::CastExpr(cast) => part(cast.expr(), false),
        ast::Expr::FieldExpr(field) => part(field.expr(), true),
        ast::Expr::RefExpr(reference) => part(reference.expr(), true),
        ast::Expr::IndexExpr(index) => part(index.base(), true) || part(index.index(), false),
        ast::Expr::PrefixExpr(prefix) => match prefix.op_kind() {
            Some(ast::UnaryOp::Deref) => part(prefix.expr(), true),
            _ => is_value() || part(prefix.expr(), false),
        },
        ast::Expr::BinExpr(binary) => {
            let is_borrowed = match binary.op_kind() {
                // Rust drops the temporary values of each operand at its end.
                Some(ast::BinaryOp::LogicOp(_)) => return false,
                Some(ast::BinaryOp::CmpOp(_)) => true,
                Some(ast::BinaryOp::ArithOp(_)) if !is_value() => false,
                _ => return true,
            };
            part(binary.lhs(), is_borrowed) || part(binary.rhs(), is_borrowed)
        }
        _ => true,
    }
}

/// The functions of the standard library with a result type that the code around the
/// call selects.
const OPEN_RESULTS: [&str; 9] = [
    "collect", "default", "from", "into", "parse", "product", "sum", "try_from", "try_into",
];

/// True when the operator around `expr` does not select the type of `expr`. The arms of
/// a switch share the type of an operand that the switch evaluates first, but in a
/// rebuild the new operator can select another type. For example, `Some(1)` can be an
/// `Option<u8>` for one operator and an `Option<i32>` for another. Each doubt gives
/// `false`.
fn has_own_type(expr: &ast::Expr) -> bool {
    let part = |part: Option<ast::Expr>| part.is_some_and(|part| has_own_type(&part));
    let is_closed = |name: Option<ast::NameRef>, args: Option<ast::ArgList>| {
        name.is_some_and(|name| {
            name.text()
                .starts_with(|c: char| c == '_' || c.is_lowercase())
                && !OPEN_RESULTS.contains(&name.text())
        }) && args.is_some_and(|args| !has_open_literal(args.syntax()))
    };
    match expr {
        ast::Expr::Literal(_) => !has_open_literal(expr.syntax()),
        ast::Expr::PathExpr(path) => {
            let name = path.path().and_then(|path| path.segment()?.name_ref());
            name.is_some_and(|name| name.text() != "None")
        }
        ast::Expr::CastExpr(cast) => cast.ty().is_some_and(|ty| {
            let mut parts = ty.syntax().descendants();
            !parts.any(|part| ast::InferType::can_cast(part.kind()))
        }),
        ast::Expr::ParenExpr(paren) => part(paren.expr()),
        ast::Expr::RefExpr(reference) => part(reference.expr()),
        ast::Expr::PrefixExpr(prefix) => part(prefix.expr()),
        ast::Expr::FieldExpr(field) => part(field.expr()),
        ast::Expr::IndexExpr(index) => part(index.base()),
        ast::Expr::TryExpr(attempt) => part(attempt.expr()),
        ast::Expr::AwaitExpr(future) => part(future.expr()),
        ast::Expr::BinExpr(binary) => operator_has_own_type(binary),
        ast::Expr::MethodCallExpr(call) => {
            part(call.receiver()) && is_closed(call.name_ref(), call.arg_list())
        }
        ast::Expr::CallExpr(call) => match call.expr() {
            Some(ast::Expr::PathExpr(path)) => is_closed(
                path.path().and_then(|path| path.segment()?.name_ref()),
                call.arg_list(),
            ),
            _ => false,
        },
        _ => false,
    }
}

/// The rule of [`has_own_type`] for the result of a binary operator.
fn operator_has_own_type(binary: &ast::BinExpr) -> bool {
    let (Some(left), Some(right)) = (binary.lhs(), binary.rhs()) else {
        return false;
    };
    match binary.op_kind() {
        // The result is a `bool`.
        Some(ast::BinaryOp::LogicOp(_) | ast::BinaryOp::CmpOp(_)) => true,
        // The type of the count of a shift is not the type of the result.
        Some(ast::BinaryOp::ArithOp(ast::ArithOp::Shl | ast::ArithOp::Shr)) => has_own_type(&left),
        Some(ast::BinaryOp::ArithOp(_)) => {
            let (own_left, own_right) = (has_own_type(&left), has_own_type(&right));
            let is_literal = |expr| matches!(expr, ast::Expr::Literal(_));
            (own_left && (own_right || is_literal(right))) || (own_right && is_literal(left))
        }
        Some(ast::BinaryOp::Assignment { .. }) | None => false,
    }
}

/// True when `node` has a number with no type suffix.
fn has_open_literal(node: &SyntaxNode) -> bool {
    node.descendants()
        .filter_map(ast::Literal::cast)
        .any(|literal| match literal.kind() {
            LiteralKind::IntNumber(number) => number.suffix().is_none(),
            LiteralKind::FloatNumber(number) => number.suffix().is_none(),
            _ => false,
        })
}

/// True when `expr` names a place in memory and not a new value.
fn is_place(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::ParenExpr(paren) => paren.expr().is_some_and(|inner| is_place(&inner)),
        ast::Expr::PrefixExpr(prefix) => prefix.op_kind() == Some(ast::UnaryOp::Deref),
        ast::Expr::PathExpr(_) | ast::Expr::FieldExpr(_) | ast::Expr::IndexExpr(_) => true,
        _ => false,
    }
}

/// True when the code around `expr` can use a place without a move or a copy.
fn is_used_in_place(expr: &SyntaxNode) -> bool {
    let Some(node) = expr.ancestors().find(
        |node| !matches!(node.parent(), Some(parent) if ast::ParenExpr::can_cast(parent.kind())),
    ) else {
        return false;
    };
    let Some(parent) = node.parent() else {
        return false;
    };
    let moves = match parent.kind() {
        SyntaxKind::ARG_LIST
        | SyntaxKind::ARRAY_EXPR
        | SyntaxKind::CAST_EXPR
        | SyntaxKind::CLOSURE_EXPR
        | SyntaxKind::EXPR_STMT
        | SyntaxKind::IF_EXPR
        | SyntaxKind::MATCH_ARM
        | SyntaxKind::MATCH_GUARD
        | SyntaxKind::RECORD_EXPR_FIELD
        | SyntaxKind::RETURN_EXPR
        | SyntaxKind::STMT_LIST
        | SyntaxKind::TUPLE_EXPR
        | SyntaxKind::WHILE_EXPR => true,
        SyntaxKind::LET_STMT => binds_value(parent),
        SyntaxKind::PREFIX_EXPR => ast::PrefixExpr::cast(parent)
            .is_some_and(|prefix| prefix.op_kind() != Some(ast::UnaryOp::Deref)),
        SyntaxKind::BIN_EXPR => {
            ast::BinExpr::cast(parent).is_some_and(|binary| match binary.op_kind() {
                Some(ast::BinaryOp::CmpOp(_)) | None => false,
                // `_ = x` leaves `x` in its place.
                Some(ast::BinaryOp::Assignment { op: None }) => {
                    binary.lhs().is_some_and(|left| is_place(&left))
                }
                Some(_) => true,
            })
        }
        _ => false,
    };
    !moves
}

/// True for a `let` that moves its value into one variable.
fn binds_value(statement: SyntaxNode) -> bool {
    matches!(
        ast::LetStmt::cast(statement).and_then(|binding| binding.pat()),
        Some(ast::Pat::IdentPat(name)) if name.ref_token().is_none() && name.pat().is_none()
    )
}

/// True when Rust drops the temporary values of `expr` directly after `expr`, so the
/// end of an arm is the same place. `can_drop` tells that the value of `expr` can have
/// a `drop` itself.
fn ends_temporaries(expr: &SyntaxNode, can_drop: bool, edition: Edition) -> bool {
    let mut node = expr.clone();
    while let Some(parent) = node.parent() {
        match parent.kind() {
            SyntaxKind::PAREN_EXPR => node = parent,
            SyntaxKind::BIN_EXPR => {
                return ast::BinExpr::cast(parent)
                    .and_then(|binary| binary.op_kind())
                    .is_some_and(|kind| matches!(kind, ast::BinaryOp::LogicOp(_)));
            }
            SyntaxKind::IF_EXPR
            | SyntaxKind::WHILE_EXPR
            | SyntaxKind::LOOP_EXPR
            | SyntaxKind::MATCH_GUARD
            | SyntaxKind::MATCH_ARM
            | SyntaxKind::CLOSURE_EXPR
            | SyntaxKind::FN => return true,
            SyntaxKind::FOR_EXPR => {
                return ast::ForExpr::cast(parent)
                    .and_then(|each| each.loop_body())
                    .is_some_and(|body| *body.syntax() == node);
            }
            // Rust drops a value with no name before the temporary values.
            SyntaxKind::EXPR_STMT => return !can_drop,
            SyntaxKind::LET_STMT => {
                return !can_drop || binds_value(parent);
            }
            // The last expression of a block. Before the 2024 edition, its temporary
            // values live longer than the variables of the block.
            SyntaxKind::STMT_LIST => {
                if edition >= Edition::Edition2024 {
                    return true;
                }
                let has_variable = parent
                    .children()
                    .any(|child| ast::LetStmt::can_cast(child.kind()) || is_macro_call(&child));
                let block = parent.parent().and_then(ast::BlockExpr::cast);
                match block.filter(|block| !has_variable && block.modifier().is_none()) {
                    Some(block) => node = block.syntax().clone(),
                    None => return false,
                }
            }
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::rewrites::find_rewrites;
    use crate::mutation::sites::find_sites;

    /// `plain`, `operands` or `rebuild` for the first operator in the body of a function.
    fn form_of(body: &str, edition: Edition) -> &'static str {
        let source = format!("fn f(a: A, b: B, c: C, v: V) {{ {body} }}");
        let (Ok(found), Ok(rewrites)) = (
            find_sites(&source, edition, "src/lib.rs"),
            find_rewrites(&source, edition, "src/lib.rs"),
        ) else {
            panic!("the source parses: {source}");
        };
        let site = found.sites.first().map(|site| Some(&site.form));
        let rewrite = rewrites
            .rewrites
            .iter()
            .find(|rewrite| rewrite.operator != "return-value")
            .map(|rewrite| rewrite.schema.as_ref().map(|schema| &schema.form));
        match site.or(rewrite) {
            Some(Some(SwitchForm { operands: None, .. })) => "plain",
            Some(Some(_)) => "operands",
            Some(None) => "rebuild",
            None => panic!("no operator: {source}"),
        }
    }

    #[test]
    fn a_temporary_value_that_outlives_an_arm_selects_the_form() {
        for (body, form) in [
            // No operand has a temporary value.
            ("g(a.b + c[1], h())", "plain"),
            ("g(*a == b as u8, h())", "plain"),
            // The code around the operator can see the end of a temporary value.
            ("g(a.b() + 1, h())", "operands"),
            ("g(a.b() == 1, h())", "operands"),
            ("g(-a.b(), h())", "operands"),
            ("g(a == EMPTY, h())", "operands"),
            ("g(a == empty, h())", "operands"),
            ("g(a == m::empty, h())", "operands"),
            ("match a.b() + 1 { _ => h() }", "operands"),
            ("for _ in a.b() + 1 {}", "operands"),
            ("let _ = a.b() + 1;", "operands"),
            ("let r = &(a.b() + 1);", "operands"),
            // The temporary values end directly after the operator.
            ("let x = a.b() + 1;", "plain"),
            ("if a.b() == 1 {}", "plain"),
            ("for _ in x { a.b() + 1 }", "plain"),
            ("let g = |x| (a.b() + x);", "plain"),
            ("*a.b() += 1;", "plain"),
            ("g(*a.b() += 1, h())", "rebuild"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), form, "{body}");
        }
    }

    #[test]
    fn an_operator_that_can_select_the_type_of_an_operand_needs_a_rebuild() {
        for (body, form) in [
            ("g(a | Some(1), h())", "rebuild"),
            ("g(a.b() + c.into(), h())", "rebuild"),
            ("g(a.b() + c.d(1), h())", "rebuild"),
            ("g(-a.b().sum(), h())", "rebuild"),
            ("g(a.b() | (1 << c), h())", "rebuild"),
            ("g(a.b() | (c << 1), h())", "operands"),
            ("g(a.b() | (c + 1), h())", "operands"),
            ("g(a.b()? + c.d(1_u8), h())", "operands"),
            ("g(a.b() + (c.into() as u8), h())", "operands"),
            ("g(a.b() + d::e(c), h())", "operands"),
            // Each comparison uses the same trait as its replacement.
            ("g(a == Some(1), h())", "operands"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), form, "{body}");
        }
    }

    #[test]
    fn a_deleted_unary_operator_can_leave_a_place() {
        for (body, form) in [
            ("let _ = !v;", "rebuild"),
            ("match -(v.a) { _ => {} }", "rebuild"),
            ("(-v).abs();", "rebuild"),
            ("g(&!*v);", "rebuild"),
            ("g(*!v);", "rebuild"),
            ("(!v)();", "rebuild"),
            ("_ = !v;", "rebuild"),
            ("v.a = !v.a;", "plain"),
            ("let x = !v;", "plain"),
            ("g(-v);", "plain"),
            ("let v = 1_i8; (-v).abs();", "plain"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), form, "{body}");
        }
    }

    #[test]
    fn the_end_of_a_block_depends_on_its_variables_and_the_edition() {
        for (body, before, since) in [
            ("a.b() + 1", "plain", "plain"),
            ("let x = h(); a.b() + 1", "operands", "plain"),
            ("let x = h(); *a.b() += 1", "rebuild", "plain"),
            ("m!(); a.b() + 1", "operands", "plain"),
            ("g({ a.b() + 1 }, h())", "operands", "plain"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), before, "{body}");
            assert_eq!(form_of(body, Edition::Edition2024), since, "{body}");
        }
    }
}
