//! `insecure-randomness`: a predictable generator makes a secret.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode};

use crate::attrs::plain_name;
use crate::security::Rule;
use crate::security::flow::{Flow, arguments, variable};
use crate::security::names::{Rank, rank, words};
use crate::security::scan::{Candidate, DigestUse, Scan};
use crate::security::value::{Generator, Value};

/// Checks a node that gives a value to a name, or that a function returns.
pub fn leave(
    scan: &mut Scan<'_>,
    flow: &Flow<'_>,
    function: &str,
    node: &SyntaxNode,
    body: &SyntaxNode,
) {
    if let Some((name, value)) = named_value(node) {
        named(scan, flow, &name, value, node);
    } else if generates(function)
        && let Some(value) = result_of(node, body)
    {
        let at = value.syntax().clone();
        named(scan, flow, function, Some(value), &at);
    }
}

/// The name and the value of a `let`, a field or an assignment to a field.
fn named_value(node: &SyntaxNode) -> Option<(String, Option<ast::Expr>)> {
    if let Some(statement) = ast::LetStmt::cast(node.clone()) {
        let Some(ast::Pat::IdentPat(ident)) = statement.pat() else {
            return None;
        };
        return Some((plain_name(&ident.name()?), statement.initializer()));
    }
    if let Some(field) = ast::RecordExprField::cast(node.clone()) {
        return Some((field.field_name()?.text().to_string(), field.expr()));
    }
    let bin = ast::BinExpr::cast(node.clone())?;
    let Some(ast::BinaryOp::Assignment { .. }) = bin.op_kind() else {
        return None;
    };
    let Some(ast::Expr::FieldExpr(field)) = bin.lhs() else {
        return None;
    };
    Some((field.name_ref()?.text().to_string(), bin.rhs()))
}

/// The value that a function gives back at `node`: a `return`, or the end of
/// its body.
fn result_of(node: &SyntaxNode, body: &SyntaxNode) -> Option<ast::Expr> {
    if let Some(returned) = ast::ReturnExpr::cast(node.clone()) {
        return returned.expr();
    }
    if node != body {
        return None;
    }
    ast::BlockExpr::cast(node.clone())?.stmt_list()?.tail_expr()
}

/// True for a function that makes a new value, for example `generate_token`.
fn generates(function: &str) -> bool {
    words(function).iter().any(|word| {
        matches!(
            word.as_str(),
            "generate" | "gen" | "new" | "create" | "random" | "make" | "rand"
        )
    })
}

/// Reports a predictable value under a name that says that it is a secret.
fn named(
    scan: &mut Scan<'_>,
    flow: &Flow<'_>,
    name: &str,
    value: Option<ast::Expr>,
    place: &SyntaxNode,
) {
    let rank = secret_rank(name);
    if rank == Rank::None {
        return;
    }
    let Some(value) = value else {
        return;
    };
    if let Some(generator) = flow.eval(&value).weak_random {
        report(scan, name, rank, &generator, place);
    }
}

/// The rank of a generated value. A function name such as
/// `generate_random_password` says how it makes the value.
fn secret_rank(name: &str) -> Rank {
    let kept: Vec<String> = words(name)
        .into_iter()
        .filter(|word| word != "random" && word != "rand")
        .collect();
    let generator = words(name).iter().any(|word| word == "rng");
    if generator {
        Rank::None
    } else {
        rank(&kept.join("_"))
    }
}

fn report(scan: &mut Scan<'_>, name: &str, rank: Rank, generator: &Generator, place: &SyntaxNode) {
    scan.found.push(Candidate {
        rule: Rule::InsecureRandomness,
        high: rank == Rank::Secret && generator.predictable,
        at: crate::attrs::start_after_comments(place),
        subject: name.to_owned(),
        message: format!(
            "`{name}` comes from `{}`, and a person can predict the output.",
            generator.name
        ),
        origin: None,
        digest: DigestUse::default(),
        library: None,
    });
}

/// Checks `rng.fill_bytes(&mut buffer)`, and records where the buffer got its
/// value.
pub fn fill(scan: &mut Scan<'_>, flow: &mut Flow<'_>, call: &ast::MethodCallExpr) {
    let fills = call
        .name_ref()
        .is_some_and(|name| matches!(name.text(), "fill" | "fill_bytes" | "try_fill"));
    let Some(target) = arguments(call).into_iter().next().filter(|_| fills) else {
        return;
    };
    let Some(generator) = call
        .receiver()
        .and_then(|receiver| flow.eval(&receiver).weak_random)
    else {
        return;
    };
    if let Some(name) = variable(&target) {
        let rank = secret_rank(&name);
        if rank != Rank::None {
            report(scan, &name, rank, &generator, call.syntax());
        }
    }
    flow.update(&target, |value| Value {
        weak_random: Some(generator.clone()),
        ..value
    });
}
