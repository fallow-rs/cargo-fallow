//! The primitive type of an operand, when the syntax of its file gives it.
//!
//! An operator of a primitive type has no overload. Each doubt gives no type: a
//! declaration, an import or a macro call that can give a name another meaning.

use std::cell::OnceCell;

use ra_ap_syntax::ast::{self, HasAttrs, HasName, LiteralKind};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};

/// The groups of primitive types whose operators have no overload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primitive {
    /// Each integer type.
    Integer,
    /// `f32` and `f64`.
    Float,
}

/// The types of the operands of one file.
pub struct Types {
    file: SyntaxNode,
    /// The declarations of the file. Most files have no operand that needs them.
    names: OnceCell<Names>,
}

/// The declarations of a file that can change the meaning of a name.
#[derive(Default)]
struct Names {
    /// The names that the file declares as a type or a generic parameter, or that
    /// an import has.
    declared: FxHashSet<String>,
    /// The items of the file, of each inline module and of each block, by the range
    /// of the list.
    scopes: FxHashMap<TextRange, Scope>,
    /// The names that a pattern of a function binds, by the range of the function.
    variables: FxHashMap<TextRange, FxHashSet<String>>,
    /// The names of the constants, of the structs and of the imports.
    constants: FxHashSet<String>,
    /// The functions with a glob import in a block, by the range of the function. The
    /// import can hide a variable.
    globs: FxHashSet<TextRange>,
}

/// The items of one list that can hide a name around it.
#[derive(Default)]
struct Scope {
    /// True when the list has a glob import or a macro call in the place of an item.
    /// Each of them can bring any name.
    opaque: bool,
    items: FxHashSet<String>,
}

impl Types {
    /// The types of the operands in `file`.
    pub fn new(file: &SyntaxNode) -> Self {
        Self {
            file: file.clone(),
            names: OnceCell::new(),
        }
    }

    /// The primitive type of an expression, or `None` when the syntax does not give
    /// it.
    pub fn of(&self, expr: &ast::Expr) -> Option<Primitive> {
        match expr {
            ast::Expr::ParenExpr(paren) => self.of(&paren.expr()?),
            ast::Expr::CastExpr(cast) => self.named(&cast.ty()?),
            ast::Expr::Literal(_) => literal(expr),
            ast::Expr::PrefixExpr(prefix) if prefix.op_token()?.kind() == SyntaxKind::MINUS => {
                self.of(&prefix.expr()?)
            }
            ast::Expr::BinExpr(binary) => {
                let arithmetic = matches!(binary.op_kind()?, ast::BinaryOp::ArithOp(_));
                let (left, right) = (self.of(&binary.lhs()?)?, self.of(&binary.rhs()?)?);
                (arithmetic && left == right).then_some(left)
            }
            ast::Expr::PathExpr(path) => {
                let name = path.path()?.as_single_name_ref()?;
                self.binding(path.syntax(), plain(name.text()))
            }
            _ => None,
        }
    }

    /// True when `path` is `self` or a variable of its function. A constant from a
    /// macro call or from a glob import of the module is not visible here.
    pub fn is_variable(&self, path: &ast::PathExpr) -> bool {
        let Some(name) = path.path().and_then(|path| path.as_single_name_ref()) else {
            return false;
        };
        let name = plain(name.text());
        if name == "self" {
            return true;
        }
        let Some(function) = path.syntax().ancestors().find_map(ast::Fn::cast) else {
            return false;
        };
        let (range, names) = (function.syntax().text_range(), self.names());
        let is_bound = |variables: &FxHashSet<String>| variables.contains(name);
        !self.is_constant(name)
            && !names.globs.contains(&range)
            && names.variables.get(&range).is_some_and(is_bound)
    }

    /// True when a pattern with only `name` can be a constant or a unit struct and not
    /// a new variable.
    pub fn is_constant(&self, name: &str) -> bool {
        let name = plain(name);
        name.contains(char::is_uppercase) || self.names().constants.contains(name)
    }

    fn names(&self) -> &Names {
        self.names.get_or_init(|| Names::read(&self.file))
    }

    fn named(&self, ty: &ast::Type) -> Option<Primitive> {
        let ast::Type::PathType(path) = ty else {
            return None;
        };
        let name = path.path()?.as_single_name_ref()?;
        let primitive = match name.text() {
            "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64"
            | "i128" | "isize" => Primitive::Integer,
            "f32" | "f64" => Primitive::Float,
            _ => return None,
        };
        let names = self.names();
        let is_redefined = names.declared.contains(name.text())
            || ty
                .syntax()
                .ancestors()
                .any(|node| names.scope(&node).is_some_and(|scope| scope.opaque));
        (!is_redefined).then_some(primitive)
    }

    /// The type of the variable `name` at `place`: the type annotation of the nearest
    /// `let` or parameter, or the type of its literal or cast. Each other place that
    /// can bind the name hides the type.
    fn binding(&self, place: &SyntaxNode, name: &str) -> Option<Primitive> {
        let mut child = place.clone();
        for ancestor in place.ancestors().skip(1) {
            if let Some(function) = ast::Fn::cast(ancestor.clone()) {
                return self.param(&function, name);
            }
            if ast::StmtList::can_cast(ancestor.kind()) {
                // An item is in scope in its whole block, also before its line.
                let scope = self.names().scope(&ancestor);
                if scope.is_some_and(|scope| scope.opaque || scope.items.contains(name)) {
                    return None;
                }
                let statements =
                    std::iter::successors(child.prev_sibling(), SyntaxNode::prev_sibling);
                let binding = statements
                    .filter_map(ast::LetStmt::cast)
                    .find(|binding| binding.pat().is_some_and(|pat| names(pat.syntax(), name)));
                if let Some(binding) = binding {
                    return self.local(&binding, name);
                }
            } else if ast::Item::can_cast(ancestor.kind())
                || (ancestor.kind() != SyntaxKind::LET_STMT
                    && binds_beside(&ancestor, &child, name))
            {
                return None;
            }
            child = ancestor;
        }
        None
    }

    fn param(&self, function: &ast::Fn, name: &str) -> Option<Primitive> {
        let param = function
            .param_list()?
            .params()
            .find(|param| param.pat().is_some_and(|pat| names(pat.syntax(), name)))?;
        if param.attrs().next().is_some() || !is_plain(&param.pat()?, name) {
            return None;
        }
        self.named(&param.ty()?)
    }

    fn local(&self, binding: &ast::LetStmt, name: &str) -> Option<Primitive> {
        // A `cfg` can remove the `let`, and then an earlier one gives the type.
        if binding.attrs().next().is_some() || !is_plain(&binding.pat()?, name) {
            return None;
        }
        if let Some(ty) = binding.ty() {
            return self.named(&ty);
        }
        match binding.initializer()? {
            ast::Expr::CastExpr(cast) => self.named(&cast.ty()?),
            value @ ast::Expr::Literal(_) => literal(&value),
            _ => None,
        }
    }
}

impl Names {
    fn read(file: &SyntaxNode) -> Self {
        let mut names = Self::default();
        for node in file.descendants() {
            if is_scope(&node) {
                names.scopes.insert(node.text_range(), Scope::read(&node));
            }
            names.read_values(&node);
        }
        // Macro tokens have no tree, so the token before a name tells a declaration.
        let mut after_keyword = false;
        for token in file
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| !token.kind().is_trivia())
        {
            let is_declared = || {
                let in_tree = |node: SyntaxNode| {
                    ast::Name::can_cast(node.kind())
                        || node.ancestors().any(|node| ast::Use::can_cast(node.kind()))
                };
                after_keyword || token.parent().is_some_and(in_tree)
            };
            if token.kind() == SyntaxKind::IDENT && is_declared() {
                names.declared.insert(plain(token.text()).to_owned());
            }
            after_keyword = matches!(
                token.kind(),
                SyntaxKind::TYPE_KW
                    | SyntaxKind::STRUCT_KW
                    | SyntaxKind::ENUM_KW
                    | SyntaxKind::UNION_KW
            );
        }
        names
    }

    /// Reads a node that declares a variable or a constant.
    fn read_values(&mut self, node: &SyntaxNode) {
        let function = || {
            let function = node.ancestors().find_map(ast::Fn::cast)?;
            Some(function.syntax().text_range())
        };
        let text = |name: ast::Name| plain(name.text()).to_owned();
        if let Some(pat) = ast::IdentPat::cast(node.clone()) {
            if let (Some(name), Some(range)) = (pat.name(), function()) {
                self.variables.entry(range).or_default().insert(text(name));
            }
        } else if matches!(
            node.kind(),
            SyntaxKind::CONST | SyntaxKind::STATIC | SyntaxKind::STRUCT
        ) {
            self.constants
                .extend(node.children().find_map(ast::Name::cast).map(text));
        } else if ast::Use::can_cast(node.kind()) {
            for token in node
                .descendants_with_tokens()
                .filter_map(|element| element.into_token())
            {
                match token.kind() {
                    SyntaxKind::STAR => self.globs.extend(function()),
                    SyntaxKind::IDENT => {
                        self.constants.insert(plain(token.text()).to_owned());
                    }
                    _ => {}
                }
            }
        }
    }

    fn scope(&self, node: &SyntaxNode) -> Option<&Scope> {
        is_scope(node)
            .then(|| self.scopes.get(&node.text_range()))
            .flatten()
    }
}

impl Scope {
    fn read(list: &SyntaxNode) -> Self {
        let mut scope = Self::default();
        for child in list.children() {
            if is_macro_call(&child) {
                scope.opaque = true;
            } else if ast::Use::can_cast(child.kind()) {
                for part in child
                    .descendants_with_tokens()
                    .filter_map(|part| part.into_token())
                {
                    match part.kind() {
                        SyntaxKind::STAR => scope.opaque = true,
                        SyntaxKind::IDENT => {
                            scope.items.insert(plain(part.text()).to_owned());
                        }
                        _ => {}
                    }
                }
            } else if ast::Item::can_cast(child.kind())
                && let Some(name) = child.children().find_map(ast::Name::cast)
            {
                scope.items.insert(plain(name.text()).to_owned());
            }
        }
        scope
    }
}

fn is_scope(node: &SyntaxNode) -> bool {
    ast::SourceFile::can_cast(node.kind())
        || ast::ItemList::can_cast(node.kind())
        || ast::StmtList::can_cast(node.kind())
}

/// True when the child of a list is a macro call. It can expand to an item or to a
/// `let` of each name. A call inside another expression cannot.
pub fn is_macro_call(child: &SyntaxNode) -> bool {
    let is_call =
        |node: &SyntaxNode| matches!(node.kind(), SyntaxKind::MACRO_CALL | SyntaxKind::MACRO_EXPR);
    is_call(child)
        || (ast::ExprStmt::can_cast(child.kind()) && child.children().any(|n| is_call(&n)))
}

pub fn literal(expr: &ast::Expr) -> Option<Primitive> {
    let ast::Expr::Literal(literal) = expr else {
        return None;
    };
    match literal.kind() {
        // `1f32` has the token of an integer.
        LiteralKind::IntNumber(number) => Some(match number.suffix() {
            Some("f32" | "f64") => Primitive::Float,
            _ => Primitive::Integer,
        }),
        LiteralKind::FloatNumber(_) => Some(Primitive::Float),
        _ => None,
    }
}

/// True for the pattern `name` or `mut name`.
fn is_plain(pat: &ast::Pat, name: &str) -> bool {
    matches!(pat, ast::Pat::IdentPat(ident)
        if ident.ref_token().is_none()
            && ident.pat().is_none()
            && ident.name().is_some_and(|own| plain(own.text()) == name))
}

/// True when a pattern under `node` can bind `name`.
fn names(node: &SyntaxNode, name: &str) -> bool {
    node.descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .any(|token| token.kind() == SyntaxKind::IDENT && plain(token.text()) == name)
}

/// True when a pattern of `node`, outside `child`, can bind `name` for `child`: a
/// match arm, a closure, a `for` loop, or a `let` in a condition.
fn binds_beside(node: &SyntaxNode, child: &SyntaxNode, name: &str) -> bool {
    node.children()
        .filter(|part| part != child)
        .flat_map(|part| part.descendants())
        .filter(|part| ast::Pat::can_cast(part.kind()) || ast::Param::can_cast(part.kind()))
        .any(|part| names(&part, name))
}

/// The name without the raw prefix: `r#x` and `x` are one name.
fn plain(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}
