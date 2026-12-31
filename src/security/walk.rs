//! The walk over the code of a function that keeps the values of a [`Flow`]: the
//! scopes, the branches, the names and the writes. The scan of a body and the
//! value of a closure use the same walk.

use ra_ap_syntax::ast;
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode, WalkEvent};

use crate::security::commands;
use crate::security::flow::{Exit, Flow, assign, leaves, read_into};
use crate::security::places::borrowed;
use crate::security::value::Value;
use crate::structure::cfg::{Attribute, is_removed};

/// Applies the code in `node` to the variables of `flow`.
pub fn run(flow: &mut Flow<'_>, node: &SyntaxNode) {
    let mut skipped = None;
    let mut walk = node.preorder();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(node) if is_skipped(&node) => {
                walk.skip_subtree();
                skipped = Some(node);
            }
            WalkEvent::Enter(node) => enter(flow, &node),
            // The walk also leaves a node that it skips.
            WalkEvent::Leave(node) if skipped.as_ref() == Some(&node) => skipped = None,
            WalkEvent::Leave(node) => {
                if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
                    read_into(flow, &call);
                } else if let Some(call) = ast::CallExpr::cast(node.clone()) {
                    replace(flow, &call);
                }
                bind_after(flow, &node, None);
                leave(flow, &node);
            }
        }
    }
}

/// True for a nested function, which has its own variables, and for code that is
/// in no production build.
pub fn is_skipped(node: &SyntaxNode) -> bool {
    let is_definition = matches!(
        node.kind(),
        SyntaxKind::FN | SyntaxKind::MACRO_RULES | SyntaxKind::MACRO_DEF
    );
    is_definition || is_removed(node)
}

/// Reads a call of `mem::take`, `mem::replace` or `mem::swap`.
pub fn replace(flow: &mut Flow<'_>, call: &ast::CallExpr) {
    let replaced = flow.replaced(call);
    if replaced.is_empty() {
        return;
    }
    flow.record(&ast::Expr::CallExpr(call.clone()));
    for place in &replaced {
        flow.update(place, Value::overwritten);
    }
}

/// True for a node whose variables end with it.
fn is_scope(node: &SyntaxNode) -> bool {
    use SyntaxKind as K;
    matches!(
        node.kind(),
        K::BLOCK_EXPR | K::CLOSURE_EXPR | K::FOR_EXPR | K::IF_EXPR | K::MATCH_ARM | K::WHILE_EXPR
    ) || (node.kind() == K::EXPR_STMT && is_in_some_builds(node))
}

/// Opens the scope of a node, and binds the names that its code can use from
/// the start: the parameters of a closure and the patterns of a match arm and
/// of a `for` loop.
pub fn enter(flow: &mut Flow<'_>, node: &SyntaxNode) {
    if let Some(path) = ast::PathExpr::cast(node.clone()) {
        flow.read_use(&path);
    } else if let Some(call) = ast::MacroCall::cast(node.clone()) {
        flow.read_macro(&call);
    }
    if ast::MatchArmList::can_cast(node.kind()) {
        // Each arm sees the value from before the first arm.
        let found = node.parent().and_then(ast::MatchExpr::cast);
        if let Some(value) = found.and_then(|found| found.expr()) {
            flow.record(&value);
        }
        return;
    }
    if ast::IfExpr::can_cast(node.kind()) || ast::MatchExpr::can_cast(node.kind()) {
        flow.fork();
    }
    if runs_later(node) {
        flow.enter_body();
    }
    open_scope(flow, node);
}

/// Opens the scope of a node with the names and the facts that its code has.
fn open_scope(flow: &mut Flow<'_>, node: &SyntaxNode) {
    let bound = if let Some(closure) = ast::ClosureExpr::cast(node.clone()) {
        let input = flow.closure_input(&closure);
        flow.open();
        flow.bind_params(&closure, &input);
        return;
    } else if let Some(arm) = ast::MatchArm::cast(node.clone()) {
        let found = node.ancestors().find_map(ast::MatchExpr::cast);
        arm.pat().zip(found.and_then(|found| found.expr()))
    } else if ast::BlockExpr::can_cast(node.kind()) {
        // The body of a loop has the names, and the iterable has not.
        node.parent()
            .and_then(ast::ForExpr::cast)
            .and_then(|found| found.pat().zip(found.iterable()))
    } else {
        None
    };
    let bound = bound.map(|(pat, expr)| {
        let value = flow.eval(&expr);
        (pat, expr, value)
    });
    if is_scope(node) {
        if !is_closure_body(node) {
            flow.take_lent();
        }
        flow.open();
    }
    if let Some((pat, expr, value)) = bound {
        flow.bind_to(&pat, Some(&expr), &value);
    }
    let branch = node.parent().and_then(ast::IfExpr::cast);
    let is_then = |branch: &ast::IfExpr| {
        let then = branch.then_branch();
        then.is_some_and(|then| then.syntax() == node)
    };
    if let Some(condition) = branch.filter(is_then).and_then(|found| found.condition()) {
        flow.assume(&condition);
    }
}

/// Closes the scope of a node. The names of an `if let` end with its first
/// block, and the `else` does not see them.
pub fn leave(flow: &mut Flow<'_>, node: &SyntaxNode) {
    if let Some(branch) = ast::IfExpr::cast(node.clone()) {
        flow.join(branch.else_branch().is_none());
    } else if ast::MatchExpr::can_cast(node.kind()) {
        flow.join(false);
    }
    let ends_statement =
        ast::LetStmt::can_cast(node.kind()) || ast::ExprStmt::can_cast(node.kind());
    if ends_statement || (is_scope(node) && !is_closure_body(node)) {
        flow.take_lent();
    }
    if !is_scope(node) {
        return;
    }
    flow.close(exit_of(node));
    if runs_later(node) {
        flow.leave_body();
    }
    let is_then = node
        .parent()
        .and_then(ast::IfExpr::cast)
        .and_then(|branch| branch.then_branch())
        .is_some_and(|block| block.syntax() == node);
    if is_then {
        flow.end_names();
    }
}

/// True for a closure and an `async` block: a `return` leaves only that code,
/// and the function can end without it.
fn runs_later(node: &SyntaxNode) -> bool {
    ast::ClosureExpr::can_cast(node.kind())
        || ast::BlockExpr::cast(node.clone()).is_some_and(|block| block.async_token().is_some())
}

/// True for a closure and its block, which are a part of the statement around
/// them.
fn is_closure_body(node: &SyntaxNode) -> bool {
    let parent = node.parent().map(|parent| parent.kind());
    ast::ClosureExpr::can_cast(node.kind()) || parent.is_some_and(ast::ClosureExpr::can_cast)
}

/// True for the right side of `&&` and `||`.
fn is_short_circuit(node: &SyntaxNode) -> bool {
    let mut around = node.ancestors();
    let outer = around.find(|outer| {
        let parent = outer.parent().map(|parent| parent.kind());
        !parent.is_some_and(ast::ParenExpr::can_cast)
    });
    let bin = around.next().and_then(ast::BinExpr::cast);
    bin.is_some_and(|bin| {
        matches!(bin.op_kind(), Some(ast::BinaryOp::LogicOp(_)))
            && bin.rhs().map(|right| right.syntax().clone()) == outer
    })
}

/// How the code after a scope can come from it.
fn exit_of(node: &SyntaxNode) -> Exit {
    use SyntaxKind as K;
    let Some(parent) = node.parent() else {
        return Exit::Always;
    };
    let body = ast::MatchArm::cast(node.clone())
        .map_or_else(|| ast::Expr::cast(node.clone()), |arm| arm.expr());
    let returns = !runs_later(node) && body.is_some_and(|body| leaves(&body, false));
    let is_branch = ast::MatchArm::can_cast(node.kind())
        || ast::IfExpr::cast(parent.clone()).is_some_and(|branch| {
            branch
                .condition()
                .is_none_or(|condition| condition.syntax() != node)
        });
    let label = ast::BlockExpr::cast(node.clone()).and_then(|block| block.label());
    let can_skip = label.is_some()
        || is_in_some_builds(node)
        || runs_later(node)
        || is_short_circuit(node)
        || matches!(node.kind(), K::FOR_EXPR | K::WHILE_EXPR)
        || matches!(
            parent.kind(),
            K::FOR_EXPR | K::WHILE_EXPR | K::LOOP_EXPR | K::LET_ELSE
        );
    if is_branch {
        if returns { Exit::Never } else { Exit::Branch }
    } else if !can_skip {
        Exit::Always
    } else if returns {
        Exit::Never
    } else {
        Exit::Maybe
    }
}

/// True for a statement or an expression with a `cfg` attribute.
fn is_in_some_builds(node: &SyntaxNode) -> bool {
    // The parser gives the attribute to the first expression in the statement.
    let owner = node
        .first_token()
        .filter(|token| token.kind() == SyntaxKind::POUND)
        .and_then(|token| token.parent()?.parent());
    owner.is_some_and(|owner| {
        owner.children().filter_map(ast::Attr::cast).any(|attr| {
            Attribute::of(&attr)
                .and_then(Attribute::condition)
                .is_some()
        })
    })
}

/// Binds the names of a `let`, an `if let` and an assignment. `hasher` is the
/// hash object that a `let` names.
pub fn bind_after(flow: &mut Flow<'_>, node: &SyntaxNode, hasher: Option<usize>) {
    if let Some(statement) = ast::LetStmt::cast(node.clone()) {
        bind_let(flow, &statement, hasher);
    } else if let Some(condition) = ast::LetExpr::cast(node.clone()) {
        if let (Some(pat), Some(expr)) = (condition.pat(), condition.expr()) {
            let value = flow.eval(&expr);
            flow.take_lent();
            flow.bind_to(&pat, Some(&expr), &value);
        }
    } else if let Some(reference) = ast::RefExpr::cast(node.clone()) {
        // The function that gets `&mut value` can change the value.
        // For `let me = &mut *self`, see `Flow::bind_let`.
        let statement = reference.syntax().parent().and_then(ast::LetStmt::cast);
        let is_name = statement.is_some_and(|statement| borrowed(&statement).is_some());
        let writes = reference.mut_token().is_some() && !is_name;
        if let Some(inner) = reference.expr().filter(|_| writes) {
            flow.lend(&inner);
        }
    } else if let Some(statement) = ast::ExprStmt::cast(node.clone()) {
        if let Some(expr) = statement.expr() {
            commands::update(flow, &expr);
        }
    } else if let Some(bin) = ast::BinExpr::cast(node.clone()) {
        assign(flow, &bin);
    }
}

fn bind_let(flow: &mut Flow<'_>, statement: &ast::LetStmt, hasher: Option<usize>) {
    let value = statement.initializer().map_or_else(Value::unset, |expr| {
        let value = flow.eval(&expr);
        Value {
            hasher: hasher.or(value.hasher),
            shell: commands::shell_of(flow, &expr),
            ..value
        }
    });
    // The new name can hide a variable that the statement empties.
    flow.take_lent();
    flow.bind_let(statement, &value, !is_in_some_builds(statement.syntax()));
}
