//! The profile of a function: the counts that the similarity search compares.
//!
//! A profile has two parts. The `shape` counts the control flow and the
//! operations, with one label for each way to write the same step: a `for`
//! loop and `.map(..)`, an `if` and a `match`, `a < b` and `b > a`, `x += y`
//! and `x = x + y`. Steps that do not change the result, such as a `let` for
//! an intermediate value, a borrow, `.clone()` or a log line, have no label.
//! The `words` count the names that the function uses from other code: the
//! functions, the methods, the fields, the types, the macros and the literals.
//! The name of the function and the names of its variables are in neither part,
//! so a rename does not change the profile.

use std::collections::BTreeMap;

use ra_ap_syntax::ast::{self, ArithOp, BinaryOp, CmpOp, HasArgList, HasName, LogicOp, Ordering};
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind, SyntaxNode, WalkEvent};
use rustc_hash::FxHashMap;
use xxhash_rust::xxh3::xxh3_64;

use crate::attrs::{AttrClass, attr_body, classify};
use crate::structure::dupes::tokens::is_test_item;
use crate::structure::source::{LineIndex, is_space_or_comment};

/// The profile of one function.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    /// The name, with the type or the trait of its block: `Type::name`.
    pub name: String,
    /// The number of functions before this one in the file with the same name. Two
    /// modules or `impl` blocks of one file can have a function with one name.
    pub copy: u32,
    /// The trait and the name of a function in an `impl Trait for Type` block.
    pub trait_method: Option<String>,
    /// The one-based line of the name.
    pub line: u32,
    /// The one-based first line, without the attributes and the comments.
    pub start_line: u32,
    /// The one-based last line.
    pub end_line: u32,
    /// The steps, with the steps around them.
    pub shape: FxHashMap<u64, u32>,
    /// The names from other code.
    pub words: BTreeMap<String, u32>,
}

/// The profiles of the functions of a file with at least `min_tokens` tokens in
/// the body. A function in test code has none.
pub fn profiles_of(file: &SyntaxNode, index: &LineIndex<'_>, min_tokens: u32) -> Vec<Profile> {
    let mut found = Vec::new();
    // The copies count before `min_tokens` removes a function, so the option does
    // not change the id of a pair.
    let mut copies: FxHashMap<String, u32> = FxHashMap::default();
    let mut walk = file.preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if (ast::Item::can_cast(node.kind()) && is_test_item(&node)) || is_test_list(&node) {
            walk.skip_subtree();
            continue;
        }
        let Some(function) = ast::Fn::cast(node) else {
            continue;
        };
        let Some(name) = function.name() else {
            continue;
        };
        let (owner, trait_name) = owner_of(function.syntax());
        let own_name = name.text().to_string();
        let full_name =
            owner.map_or_else(|| own_name.clone(), |owner| format!("{owner}::{own_name}"));
        let count = copies.entry(full_name.clone()).or_default();
        let copy = *count;
        *count += 1;
        if let Some(profile) = profile(&function, index, min_tokens) {
            found.push(Profile {
                trait_method: trait_name.map(|name| format!("{name}::{own_name}")),
                name: full_name,
                copy,
                ..profile
            });
        }
    }
    found
}

/// True for the items of a module with an inner attribute `#![cfg(test)]`.
fn is_test_list(node: &SyntaxNode) -> bool {
    ast::ItemList::can_cast(node.kind())
        && node
            .children()
            .filter_map(ast::Attr::cast)
            .any(|attr| classify(&attr_body(&attr)) == AttrClass::Test)
}

/// The profile of a function without its name.
fn profile(function: &ast::Fn, index: &LineIndex<'_>, min_tokens: u32) -> Option<Profile> {
    let body = function.body()?;
    let tokens = body
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !is_space_or_comment(token.kind()))
        .count();
    let tokens = u32::try_from(tokens).unwrap_or(u32::MAX);
    if tokens < min_tokens {
        return None;
    }
    let name = function.name()?;
    let mut reader = Reader::default();
    if let Some(params) = function.param_list() {
        reader.type_words(params.syntax());
    }
    if let Some(result) = function.ret_type() {
        reader.type_words(result.syntax());
    }
    for child in body.syntax().children() {
        reader.step(&child, 0, 0);
    }
    let start = function.fn_token().map_or_else(
        || name.syntax().text_range().start(),
        |token| token.text_range().start(),
    );
    Some(Profile {
        line: index.position(name.syntax().text_range().start()).0,
        start_line: index.position(start).0,
        end_line: index.end_line(function.syntax().text_range().end()),
        shape: reader.shape,
        words: reader.words,
        ..Profile::default()
    })
}

/// The type or the trait of the block that holds the function, and the trait of
/// an `impl Trait for Type` block.
fn owner_of(function: &SyntaxNode) -> (Option<String>, Option<String>) {
    let block = function
        .ancestors()
        .skip(1)
        .take_while(|node| !matches!(node.kind(), SyntaxKind::FN | SyntaxKind::MODULE))
        .find(|node| matches!(node.kind(), SyntaxKind::IMPL | SyntaxKind::TRAIT));
    let Some(block) = block else {
        return (None, None);
    };
    if let Some(block) = ast::Impl::cast(block.clone()) {
        let last = |ty: Option<ast::Type>| ty.and_then(|ty| last_name(ty.syntax()));
        return (last(block.self_ty()), last(block.trait_()));
    }
    let name = ast::Trait::cast(block)
        .and_then(|block| block.name())
        .map(|name| name.text().to_string());
    (name, None)
}

/// The last name of the first path in `node`.
fn last_name(node: &SyntaxNode) -> Option<String> {
    node.descendants()
        .find_map(ast::Path::cast)
        .and_then(|path| path.segment())
        .and_then(|segment| segment.name_ref())
        .map(|name| name.text().to_string())
}

/// What the walk does with one node.
enum Step {
    /// The node and its children have no label.
    Skip,
    /// The children take the place of the node.
    Through,
    /// The node is a step.
    Is(&'static str),
}

#[derive(Default)]
struct Reader {
    shape: FxHashMap<u64, u32>,
    words: BTreeMap<String, u32>,
}

impl Reader {
    /// Counts the steps of `node`. `parent` and `above` are the steps around it.
    fn step(&mut self, node: &SyntaxNode, parent: u64, above: u64) {
        let (parent, above) = match self.read(node) {
            Step::Skip => return,
            Step::Through => (parent, above),
            Step::Is(label) => {
                let own = xxh3_64(label.as_bytes());
                self.count(&[own]);
                self.count(&[parent, own]);
                self.count(&[above, parent, own]);
                (own, parent)
            }
        };
        for child in node.children() {
            self.step(&child, parent, above);
        }
    }

    fn count(&mut self, steps: &[u64]) {
        let bytes: Vec<u8> = steps.iter().flat_map(|step| step.to_le_bytes()).collect();
        *self.shape.entry(xxh3_64(&bytes)).or_default() += 1;
    }

    fn word(&mut self, word: &str) {
        if !word.is_empty() && !matches!(word, "self" | "Self" | "super" | "crate") {
            *self.words.entry(word.to_owned()).or_default() += 1;
        }
    }

    /// The names of the types below `node`.
    fn type_words(&mut self, node: &SyntaxNode) {
        for path in node.descendants().filter_map(ast::PathType::cast) {
            if let Some(name) = path
                .path()
                .and_then(|path| path.segment())
                .and_then(|segment| segment.name_ref())
            {
                self.word(name.text());
            }
        }
    }

    fn read(&mut self, node: &SyntaxNode) -> Step {
        if let Some(label) = plain_label(node.kind()) {
            return Step::Is(label);
        }
        match node.kind() {
            SyntaxKind::FIELD_EXPR | SyntaxKind::RECORD_EXPR_FIELD => {
                self.name_ref_word(node);
                Step::Is("field")
            }
            SyntaxKind::RECORD_EXPR => {
                self.path_word(node);
                Step::Is("record")
            }
            SyntaxKind::CAST_EXPR => {
                self.type_words(node);
                Step::Is("cast")
            }
            SyntaxKind::METHOD_CALL_EXPR => self.method(node),
            SyntaxKind::CALL_EXPR => self.call(node),
            SyntaxKind::MACRO_CALL => self.macro_call(node),
            SyntaxKind::BIN_EXPR => ast::BinExpr::cast(node.clone())
                .and_then(|binary| binary.op_kind())
                .map_or(Step::Through, |operator| Step::Is(operator_label(operator))),
            SyntaxKind::PREFIX_EXPR => ast::PrefixExpr::cast(node.clone())
                .and_then(|prefix| prefix.op_kind())
                .filter(|operator| *operator == ast::UnaryOp::Neg)
                .map_or(Step::Through, |_| Step::Is("neg")),
            SyntaxKind::LITERAL => self.literal(node),
            SyntaxKind::PATH_EXPR => self.path(node),
            SyntaxKind::PATH_PAT | SyntaxKind::TUPLE_STRUCT_PAT | SyntaxKind::RECORD_PAT => {
                self.path_word(node);
                Step::Through
            }
            // An item in a body has its own profile, and a type or an attribute
            // is no step.
            kind if ast::Item::can_cast(kind) || ast::Type::can_cast(kind) => Step::Skip,
            SyntaxKind::ATTR | SyntaxKind::PATH | SyntaxKind::NAME | SyntaxKind::NAME_REF => {
                Step::Skip
            }
            _ => Step::Through,
        }
    }

    fn name_ref_word(&mut self, node: &SyntaxNode) {
        if let Some(name) = node.children().find_map(ast::NameRef::cast) {
            self.word(name.text());
        }
    }

    fn path_word(&mut self, node: &SyntaxNode) {
        let name = node
            .children()
            .find_map(ast::Path::cast)
            .and_then(|path| path.segment())
            .and_then(|segment| segment.name_ref());
        if let Some(name) = name {
            self.word(name.text());
        }
    }

    fn method(&mut self, node: &SyntaxNode) -> Step {
        let Some(name) = ast::MethodCallExpr::cast(node.clone()).and_then(|call| call.name_ref())
        else {
            return Step::Through;
        };
        let name = name.text();
        match name {
            "iter" | "into_iter" | "iter_mut" | "clone" | "cloned" | "copied" | "to_owned"
            | "to_string" | "as_ref" | "as_mut" | "as_str" | "as_slice" | "as_deref" | "borrow"
            | "borrow_mut" | "by_ref" | "into" | "collect" => Step::Through,
            "map" | "for_each" | "fold" | "try_for_each" | "try_fold" => Step::Is("loop"),
            "filter" | "then" | "then_some" | "unwrap_or" | "unwrap_or_else"
            | "unwrap_or_default" | "map_or" | "map_or_else" | "is_some_and" | "is_ok_and"
            | "and_then" | "or_else" | "map_err" | "ok_or" | "ok_or_else" => Step::Is("branch"),
            "sum" => Step::Is("+"),
            "product" => Step::Is("*"),
            "get" | "get_mut" => Step::Is("index"),
            _ => {
                self.word(name);
                Step::Is("call")
            }
        }
    }

    fn call(&mut self, node: &SyntaxNode) -> Step {
        let Some(call) = ast::CallExpr::cast(node.clone()) else {
            return Step::Through;
        };
        let callee = match call.expr() {
            Some(ast::Expr::PathExpr(callee)) => callee.path().and_then(|path| path.segment()),
            _ => None,
        };
        let Some(name) = callee.and_then(|segment| segment.name_ref()) else {
            return Step::Is("call");
        };
        let name = name.text();
        let label = match name {
            // A result that a function wraps is the same step as a plain one.
            "Some" | "Ok" => "value",
            "Err" => "error",
            _ => {
                self.word(name);
                "call"
            }
        };
        // The callee is the word, and only the arguments are steps in the call.
        let own = xxh3_64(label.as_bytes());
        self.count(&[own]);
        if let Some(arguments) = call.arg_list() {
            for argument in arguments.syntax().children() {
                self.step(&argument, own, 0);
            }
        }
        Step::Skip
    }

    fn macro_call(&mut self, node: &SyntaxNode) -> Step {
        let name = ast::MacroCall::cast(node.clone())
            .and_then(|call| call.path())
            .and_then(|path| path.segment())
            .and_then(|segment| segment.name_ref())
            .map_or_default(|name| name.text().to_string());
        if matches!(
            name.as_str(),
            "trace"
                | "debug"
                | "info"
                | "warn"
                | "error"
                | "log"
                | "dbg"
                | "print"
                | "println"
                | "eprint"
                | "eprintln"
                | "debug_assert"
                | "debug_assert_eq"
                | "debug_assert_ne"
        ) {
            return Step::Skip;
        }
        self.word(&name);
        // The tokens have no tree. A name after `.` or before `(` is a call.
        let tokens: Vec<_> = node
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|token| !is_space_or_comment(token.kind()))
            .collect();
        for (at, token) in tokens.iter().enumerate() {
            let kind_at = |at: usize| tokens.get(at).map(ra_ap_syntax::SyntaxToken::kind);
            let used = at > 0 && kind_at(at - 1) == Some(SyntaxKind::DOT)
                || kind_at(at + 1) == Some(SyntaxKind::L_PAREN);
            if token.kind() == SyntaxKind::IDENT && used {
                self.word(token.text());
            }
        }
        let own = xxh3_64(b"macro");
        self.count(&[own]);
        Step::Skip
    }

    fn literal(&mut self, node: &SyntaxNode) -> Step {
        let text = node.text().to_string();
        match text.as_str() {
            // These values are in most functions.
            "true" | "false" | "0" | "1" | "2" => {}
            _ => self.word(&text),
        }
        Step::Is("literal")
    }

    /// A path with one lower-case name is a variable. Another path names a
    /// constant, a type or a function of other code.
    fn path(&mut self, node: &SyntaxNode) -> Step {
        let path = node.children().find_map(ast::Path::cast);
        let qualified = path.as_ref().is_some_and(|path| path.qualifier().is_some());
        let name = path
            .and_then(|path| path.segment())
            .and_then(|segment| segment.name_ref())
            .map_or_default(|name| name.text().to_string());
        if name == "None" {
            return Step::Is("value");
        }
        if qualified || name.starts_with(char::is_uppercase) {
            self.word(&name);
            Step::Is("path")
        } else {
            Step::Is("variable")
        }
    }
}

/// The step of an expression whose kind alone tells it.
const fn plain_label(kind: SyntaxKind) -> Option<&'static str> {
    Some(match kind {
        SyntaxKind::IF_EXPR | SyntaxKind::MATCH_EXPR => "branch",
        SyntaxKind::FOR_EXPR | SyntaxKind::WHILE_EXPR | SyntaxKind::LOOP_EXPR => "loop",
        SyntaxKind::BREAK_EXPR | SyntaxKind::CONTINUE_EXPR => "jump",
        SyntaxKind::TRY_EXPR => "try",
        SyntaxKind::INDEX_EXPR => "index",
        SyntaxKind::RANGE_EXPR => "range",
        SyntaxKind::ARRAY_EXPR => "array",
        SyntaxKind::TUPLE_EXPR => "tuple",
        _ => return None,
    })
}

const fn operator_label(operator: BinaryOp) -> &'static str {
    match operator {
        BinaryOp::LogicOp(LogicOp::And | LogicOp::Or) => "logic",
        BinaryOp::CmpOp(CmpOp::Eq { .. }) => "==",
        // `a < b` and `b > a` are one step.
        BinaryOp::CmpOp(CmpOp::Ord {
            ordering: Ordering::Less | Ordering::Greater,
            ..
        }) => "<",
        BinaryOp::ArithOp(operator)
        | BinaryOp::Assignment {
            op: Some(operator), ..
        } => arithmetic_label(operator),
        BinaryOp::Assignment { op: None } => "=",
    }
}

const fn arithmetic_label(operator: ArithOp) -> &'static str {
    match operator {
        ArithOp::Add => "+",
        ArithOp::Mul => "*",
        ArithOp::Sub => "-",
        ArithOp::Div => "/",
        ArithOp::Rem => "%",
        ArithOp::Shl => "<<",
        ArithOp::Shr => ">>",
        ArithOp::BitXor => "^",
        ArithOp::BitOr => "|",
        ArithOp::BitAnd => "&",
    }
}
