//! The form of the switch of an operator, so that the switch does not change the
//! code around it.
//!
//! The compiler converts the value of each arm of a `match` to one type, and it
//! drops the temporary values of an arm at the end of the arm. The first can select
//! another implementation of an operator around the switch. The second can end a
//! borrow or run a `drop` too early. A rebuild has no such change.

use std::ops::Range;

use ra_ap_syntax::ast::{self, HasLoopBody, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};

use crate::mutation::operand_types::{Types, is_macro_call};
use crate::mutation::sites::range_of;
use crate::parse::Edition;

/// The names that hold the operands or condition in a switch.
pub const LEFT: &str = "__fallow_left";
pub const RIGHT: &str = "__fallow_right";
pub const COND: &str = "__fallow_cond";

/// How a switch keeps the code around it the same.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SwitchForm {
    /// Each arm holds the expression.
    #[default]
    Plain,
    /// Each arm holds a tuple with the expression, because the operators of the arms
    /// can have different result types. The compiler does not convert a tuple. The
    /// build fails when the types differ, and the mutant gets a rebuild.
    Tuple,
    /// A condition evaluated once before the switch, so a multiline literal or
    /// macro call inside it keeps its line numbers.
    Condition,
    /// A comparison with a temporary value that must live longer than an arm, or
    /// with a multiline literal or macro call. The switch borrows the operands
    /// before it selects an arm, as the comparison does. Each replacement uses the
    /// trait of the original operator, so it cannot select another type for an
    /// operand.
    Operands {
        /// The range of the left operand.
        left: Range<usize>,
        /// The range of the operator.
        operator: Range<usize>,
        /// The range of the right operand.
        right: Range<usize>,
    },
    /// A site that cannot keep its line count in a schema switch and runs as a
    /// rebuild instead.
    Rebuild,
}

impl SwitchForm {
    /// True when the site can compile inside the schema build.
    pub const fn in_schema(&self) -> bool {
        !matches!(self, Self::Rebuild)
    }

    /// The same form with each offset changed by `at`.
    pub fn map_offsets(self, at: impl Fn(usize) -> usize) -> Self {
        let map = |range: Range<usize>| at(range.start)..at(range.end);
        match self {
            Self::Operands {
                left,
                operator,
                right,
            } => Self::Operands {
                left: map(left),
                operator: map(operator),
                right: map(right),
            },
            other => other,
        }
    }
}

/// The form of the switch around a binary expression, or `None` when no switch gives
/// the same code as a rebuild.
pub fn binary(expr: &ast::BinExpr, types: &Types, edition: Edition) -> Option<SwitchForm> {
    let (left, right) = (expr.lhs()?, expr.rhs()?);
    let kind = expr.op_kind()?;
    let single_eval = needs_single_eval(expr.syntax());
    let (form, reads_place) = match kind {
        // Rust drops the temporary values of each operand at the end of the operand.
        // Short-circuiting prevents evaluating the right operand before the switch,
        // so a logical operator that cannot flatten safely runs as a rebuild.
        ast::BinaryOp::LogicOp(_) => {
            return Some(if single_eval {
                SwitchForm::Rebuild
            } else {
                SwitchForm::Plain
            });
        }
        ast::BinaryOp::ArithOp(_) => (SwitchForm::Tuple, false),
        ast::BinaryOp::CmpOp(_) | ast::BinaryOp::Assignment { .. } => (SwitchForm::Plain, true),
    };
    let is_comparison = matches!(kind, ast::BinaryOp::CmpOp(_));
    if !single_eval
        && (ends_temporaries(expr.syntax(), form == SwitchForm::Tuple, types, edition)
            || !(has_temporary(&left, reads_place, types)
                || has_temporary(&right, is_comparison, types)))
    {
        return Some(form);
    }
    // A new arithmetic operator can select another type for an operand, and the arms
    // would share that type. The left operand of an assignment is a place.
    if !is_comparison {
        return None;
    }
    let operator = expr.op_token()?.text_range();
    Some(SwitchForm::Operands {
        left: range_of(left.syntax()),
        operator: usize::from(operator.start())..usize::from(operator.end()),
        right: range_of(right.syntax()),
    })
}

/// The form of the switch around a condition expression.
pub fn condition(expr: &ast::Expr) -> SwitchForm {
    if needs_single_eval(expr.syntax()) {
        SwitchForm::Condition
    } else {
        SwitchForm::Plain
    }
}

/// The form of the switch around a unary operator, or `None` when no switch gives the
/// same code as a rebuild.
pub fn prefix(expr: &ast::PrefixExpr, types: &Types, edition: Edition) -> Option<SwitchForm> {
    if needs_single_eval(expr.syntax()) {
        return None;
    }
    let operand = expr.expr()?;
    // Without the operator, the code around it uses the operand in its place. An arm
    // moves or copies the operand out of that place.
    let leaves_place = is_place(&operand) && is_used_in_place(expr.syntax(), types);
    let keeps_temporaries = ends_temporaries(expr.syntax(), true, types, edition)
        || !has_temporary(&operand, false, types);
    (keeps_temporaries && !leaves_place).then_some(SwitchForm::Tuple)
}

/// True when `node` cannot be flattened into a single-line mutant arm without
/// changing string values, macro line numbers, or line doc comment syntax.
fn needs_single_eval(node: &SyntaxNode) -> bool {
    has_multiline_literal(node) || has_multiline_macro(node) || has_line_doc_comment(node)
}

/// True when any non-trivia token inside `node` spans more than one line, such as
/// a multiline string or raw string literal.
fn has_multiline_literal(node: &SyntaxNode) -> bool {
    node.descendants_with_tokens()
        .filter_map(ra_ap_syntax::NodeOrToken::into_token)
        .any(|token| !token.kind().is_trivia() && token.text().contains('\n'))
}

/// True when `node` spans more than one line and contains a macro call, such as
/// `line!()`, whose value can depend on its line in each arm.
fn has_multiline_macro(node: &SyntaxNode) -> bool {
    node.text().contains_char('\n')
        && node
            .descendants()
            .any(|child| child.kind() == SyntaxKind::MACRO_CALL)
}

/// True when `node` contains a line doc comment (`///` or `//!`), which needs a
/// trailing line break to avoid commenting out the rest of a switch arm.
fn has_line_doc_comment(node: &SyntaxNode) -> bool {
    node.descendants_with_tokens()
        .filter_map(ra_ap_syntax::NodeOrToken::into_token)
        .any(|token| is_line_doc_comment(token.text()))
}

/// True for a Rust outer (`///`) or inner (`//!`) line doc comment.
pub fn is_line_doc_comment(text: &str) -> bool {
    (text.starts_with("///") && !text.starts_with("////")) || text.starts_with("//!")
}

/// True when `expr` can make a temporary value with a `drop`. `is_borrowed` tells
/// that the code around `expr` reads it through a reference. A value of `expr` is
/// then a temporary too. Each doubt gives `true`.
fn has_temporary(expr: &ast::Expr, is_borrowed: bool, types: &Types) -> bool {
    if is_borrowed && is_new_value(expr, types) {
        return true;
    }
    let part = |part: Option<ast::Expr>, is_borrowed| {
        part.is_none_or(|part| has_temporary(&part, is_borrowed, types))
    };
    match expr {
        ast::Expr::Literal(_) | ast::Expr::PathExpr(_) => false,
        ast::Expr::ParenExpr(paren) => part(paren.expr(), is_borrowed),
        ast::Expr::CastExpr(cast) => part(cast.expr(), false),
        ast::Expr::FieldExpr(field) => part(field.expr(), true),
        ast::Expr::RefExpr(reference) => part(reference.expr(), true),
        ast::Expr::IndexExpr(index) => part(index.base(), true) || part(index.index(), false),
        ast::Expr::PrefixExpr(prefix) => {
            let is_deref = prefix.op_kind() == Some(ast::UnaryOp::Deref);
            part(prefix.expr(), is_deref)
        }
        ast::Expr::BinExpr(binary) => {
            let is_borrowed = match binary.op_kind() {
                // Rust drops the temporary values of each operand at its end.
                Some(ast::BinaryOp::LogicOp(_)) => return false,
                Some(ast::BinaryOp::CmpOp(_)) => true,
                Some(ast::BinaryOp::ArithOp(_)) => false,
                _ => return true,
            };
            part(binary.lhs(), is_borrowed) || part(binary.rhs(), is_borrowed)
        }
        _ => true,
    }
}

/// True when a borrow of `expr` makes a temporary value that can have a `drop`.
fn is_new_value(expr: &ast::Expr, types: &Types) -> bool {
    match expr {
        // A borrow of a constant makes a new value.
        ast::Expr::PathExpr(path) => !types.is_variable(path),
        // A cast can also convert a smart pointer, as in `x as Rc<[u8]>`.
        ast::Expr::CastExpr(_) => types.of(expr).is_none(),
        ast::Expr::PrefixExpr(prefix) => prefix.op_kind() != Some(ast::UnaryOp::Deref),
        ast::Expr::BinExpr(binary) => {
            matches!(binary.op_kind(), Some(ast::BinaryOp::ArithOp(_)))
        }
        _ => false,
    }
}

fn without_parentheses(mut expr: ast::Expr) -> Option<ast::Expr> {
    while let ast::Expr::ParenExpr(paren) = expr {
        expr = paren.expr()?;
    }
    Some(expr)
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
fn is_used_in_place(expr: &SyntaxNode, types: &Types) -> bool {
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
        SyntaxKind::LET_STMT => binds_value(parent, types),
        SyntaxKind::PREFIX_EXPR => ast::PrefixExpr::cast(parent)
            .is_some_and(|prefix| prefix.op_kind() != Some(ast::UnaryOp::Deref)),
        SyntaxKind::BIN_EXPR => {
            ast::BinExpr::cast(parent).is_some_and(|binary| match binary.op_kind() {
                Some(ast::BinaryOp::CmpOp(_)) | None => false,
                // `_ = x` and `Unit = x` leave `x` in its place.
                Some(ast::BinaryOp::Assignment { op: None }) => {
                    match binary.lhs().and_then(without_parentheses) {
                        Some(ast::Expr::PathExpr(path)) => types.is_variable(&path),
                        left => left.is_some_and(|left| is_place(&left)),
                    }
                }
                Some(_) => true,
            })
        }
        _ => false,
    };
    !moves
}

/// True for a `let` that moves its value into one variable.
fn binds_value(statement: SyntaxNode, types: &Types) -> bool {
    matches!(
        ast::LetStmt::cast(statement).and_then(|binding| binding.pat()),
        Some(ast::Pat::IdentPat(name)) if name.ref_token().is_none()
                && name.pat().is_none()
                && name.name().is_some_and(|name| !types.is_constant(name.text()))
    )
}

/// True when Rust drops the temporary values of `expr` directly after `expr`, so the
/// end of an arm is the same place. `can_drop` tells that the value of `expr` can have
/// a `drop` itself.
fn ends_temporaries(expr: &SyntaxNode, can_drop: bool, types: &Types, edition: Edition) -> bool {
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
                return !can_drop || binds_value(parent, types);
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

    /// The form of the first operator in the body of a function.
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
            Some(Some(SwitchForm::Operands { .. })) => "operands",
            Some(Some(SwitchForm::Condition)) => "condition",
            Some(Some(SwitchForm::Rebuild) | None) => "rebuild",
            Some(Some(_)) => "switch",
            None => panic!("no operator: {source}"),
        }
    }

    #[test]
    fn a_temporary_value_that_outlives_an_arm_selects_the_form() {
        for (body, form) in [
            // No operand has a temporary value.
            ("g(a.b + c[1], h())", "switch"),
            ("g(*a == b as u8, h())", "switch"),
            // The code around the operator can see the end of a temporary value.
            ("g(a.b() == 1, h())", "operands"),
            ("g(a as Rc<[u8]> == b, h())", "operands"),
            ("g(a == EMPTY, h())", "operands"),
            ("g(a == empty, h())", "operands"),
            ("g(a == m::empty, h())", "operands"),
            ("{ use m::x as a; g(a == b, h()) }", "operands"),
            ("{ use m::*; g(a == b, h()) }", "operands"),
            ("g(a.b() + 1, h())", "rebuild"),
            ("g(a | Some(b.c()), h())", "rebuild"),
            ("g(-a.b(), h())", "rebuild"),
            ("g(*a.b() += 1, h())", "rebuild"),
            ("match a.b() + 1 { _ => h() }", "rebuild"),
            ("for _ in a.b() + 1 {}", "rebuild"),
            ("let _ = a.b() + 1;", "rebuild"),
            ("let r = &(a.b() + 1);", "rebuild"),
            // The temporary values end directly after the operator.
            ("let x = a.b() + 1;", "switch"),
            ("if a.b() == 1 {}", "switch"),
            ("for _ in x { a.b() + 1 }", "switch"),
            ("let g = |x| (a.b() + x);", "switch"),
            ("*a.b() += 1;", "switch"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), form, "{body}");
        }
    }

    #[test]
    fn a_deleted_unary_operator_can_leave_a_place() {
        for (body, form) in [
            ("let _ = !v;", "rebuild"),
            ("let Unit = !v;", "rebuild"),
            ("Unit = !v;", "rebuild"),
            ("(Unit) = !v;", "rebuild"),
            ("struct unit; let unit = !v;", "rebuild"),
            ("_ = !v;", "rebuild"),
            ("let v = 1_i8; g(&mut -v);", "rebuild"),
            ("match -(v.a) { _ => {} }", "rebuild"),
            ("(-v).abs();", "rebuild"),
            ("g(&!*v);", "rebuild"),
            ("g(*!v);", "rebuild"),
            ("(!v)();", "rebuild"),
            ("let x = !v;", "switch"),
            ("v = !v;", "switch"),
            ("v.a = !v.a;", "switch"),
            ("g(-v);", "switch"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), form, "{body}");
        }
    }

    #[test]
    fn the_end_of_a_block_depends_on_its_variables_and_the_edition() {
        for (body, before, since) in [
            ("a.b() + 1", "switch", "switch"),
            ("let x = h(); a.b() + 1", "rebuild", "switch"),
            ("let x = h(); a.b() == 1", "operands", "switch"),
            ("m!(); a.b() + 1", "rebuild", "switch"),
            ("g({ a.b() + 1 }, h())", "rebuild", "switch"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), before, "{body}");
            assert_eq!(form_of(body, Edition::Edition2024), since, "{body}");
        }
    }

    #[test]
    fn multiline_literals_and_macros_select_line_preserving_forms() {
        for (body, form) in [
            ("let _ = a == r\"x\ny\";", "operands"),
            ("let _ = a +\n    1 > line!();", "operands"),
            ("let _ = a + \"x\ny\";", "rebuild"),
            ("let _ = a +\n    line!();", "rebuild"),
            ("let _ = !f(\"x\ny\");", "rebuild"),
            ("let _ = -\n    line!();", "rebuild"),
            ("let _ = a && f(\"x\ny\");", "rebuild"),
            ("let _ = a &&\n    line!() == 3;", "rebuild"),
            ("if f(r\"x\ny\") {}", "condition"),
            ("if a\n    && line!() > 0 {}", "condition"),
            (
                "let _ = {\n    /// doc\n    struct S;\n    a\n} == 1;",
                "operands",
            ),
            (
                "let _ = {\n    /// doc\n    struct S;\n    a\n} + 1;",
                "rebuild",
            ),
            ("let _ = {\n    //! inner\n    a\n} && b;", "rebuild"),
            ("if {\n    /// doc\n    struct S;\n    a\n} {}", "condition"),
        ] {
            assert_eq!(form_of(body, Edition::Edition2021), form, "{body}");
        }
    }
}
