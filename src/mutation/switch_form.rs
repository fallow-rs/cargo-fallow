//! The form of the switch of an operator, so that the switch does not change the
//! code around it.
//!
//! The compiler converts the value of each arm of a `match` to one type, and it
//! drops the temporary values of an arm at the end of the arm. The first can select
//! another implementation of an operator around the switch. The second can end a
//! borrow or run a `drop` too early. A rebuild has no such change.

use std::ops::Range;

use ra_ap_syntax::ast::{self, HasLoopBody};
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
    // the two operands. So no switch can evaluate them first.
    if is_assignment {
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

/// The form of the switch around a unary operator.
pub fn prefix(expr: &ast::PrefixExpr, types: &Types, edition: Edition) -> Option<SwitchForm> {
    let operand = expr.expr()?;
    let needs_operands =
        has_temporary(&operand, false, types) && !ends_temporaries(expr.syntax(), true, edition);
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
        ast::Expr::PathExpr(path) => {
            let name = path.path().and_then(|path| path.segment()?.name_ref());
            is_borrowed
                && name.is_none_or(|name| {
                    name.text()
                        .trim_start_matches("r#")
                        .starts_with(char::is_uppercase)
                })
        }
        ast::Expr::ParenExpr(paren) => part(paren.expr(), is_borrowed),
        ast::Expr::CastExpr(cast) => part(cast.expr(), false),
        ast::Expr::FieldExpr(field) => part(field.expr(), true),
        ast::Expr::RefExpr(reference) => part(reference.expr(), true),
        ast::Expr::IndexExpr(index) => part(index.base(), true) || part(index.index(), false),
        ast::Expr::PrefixExpr(prefix) => match prefix.op_kind() {
            Some(ast::UnaryOp::Deref) => part(prefix.expr(), true),
            _ => is_value() || part(prefix.expr(), false),
        },
        ast::Expr::BinExpr(binary) => match binary.op_kind() {
            Some(ast::BinaryOp::LogicOp(_)) => false,
            Some(ast::BinaryOp::CmpOp(_)) => part(binary.lhs(), true) || part(binary.rhs(), true),
            Some(ast::BinaryOp::ArithOp(_)) => {
                is_value() || part(binary.lhs(), false) || part(binary.rhs(), false)
            }
            Some(ast::BinaryOp::Assignment { .. }) | None => true,
        },
        _ => true,
    }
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
                return !can_drop
                    || matches!(
                        ast::LetStmt::cast(parent).and_then(|binding| binding.pat()),
                        Some(ast::Pat::IdentPat(name))
                            if name.ref_token().is_none() && name.pat().is_none()
                    );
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
        let source = format!("fn f() {{ {body} }}");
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
