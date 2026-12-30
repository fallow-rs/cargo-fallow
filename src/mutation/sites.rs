//! Finds the mutation sites of one source file.
//!
//! The operators of this walk are type-safe by construction, because each
//! replacement uses the same trait or the same `bool` operands as the original.
//! The schema also holds the sites of the other operators, from
//! [`crate::mutation::rewrites::schema_sites`]. The module
//! skips each place where a runtime switch cannot compile or where a mutant has
//! no use: constant contexts, patterns, attributes and test code. The parser
//! leaves macro bodies and macro arguments as token trees, so they contain no
//! expression nodes and need no skip rule.

use std::collections::BTreeMap;
use std::ops::Range;

use ra_ap_syntax::ast::{self, HasAttrs, HasName};
use ra_ap_syntax::{AstNode, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken};

use crate::attrs::{AttrClass, applied_bodies, attributes_of, plain_name};
use crate::graph::is_builtin_attribute;
use crate::modules::ModuleDecl;
use crate::mutation::equivalent::{self, Reason};
use crate::mutation::id::{IdInput, mutant_id};
use crate::mutation::operand_types::Types;
use crate::mutation::switch_form::{self, SwitchForm};
use crate::parse::{Edition, ParseOutcome, strip_byte_order_mark, with_parsed};

/// The shape of a mutation site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A binary expression. The mutants replace the operator.
    Binary {
        /// The original offset where the left operand ends.
        lhs_end: usize,
        /// The original offset where the operator starts.
        operator_start: usize,
        /// The original offset where the right operand starts.
        rhs_start: usize,
    },
    /// The condition of an `if` or a `while`. The mutant negates it.
    Condition,
    /// An expression where each mutant replaces the original range `start..end`
    /// with its text. A rebuild operator gets this shape when its mutant is an
    /// expression of the same kind: an arithmetic operator, a unary operator or a
    /// match guard.
    Splice {
        /// The first original byte that the mutant replaces.
        start: usize,
        /// The original byte after the last byte that the mutant replaces.
        end: usize,
    },
    /// The body block of a function. Each mutant replaces the whole block.
    Block,
    /// A match arm. The mutant deletes the arm: the arm gets a guard that is false
    /// when the mutant is active, so the value goes on to the next arm.
    ArmGuard {
        /// The original offset where the pattern ends.
        pattern_end: usize,
        /// The original range of the condition of the guard of the arm.
        guard: Option<(usize, usize)>,
    },
}

/// One mutant of a site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mutant {
    /// The stable id. It does not change when unrelated code moves.
    pub id: u64,
    /// The replacement operator, or [`NEGATE`].
    pub replacement: &'static str,
    /// The operator name of the report.
    pub operator: &'static str,
    /// The replacement text of a mutant of a rebuild operator. It replaces the
    /// range [`Site::origin`].
    pub text: Option<String>,
    /// A replacement can bind more or less tightly than the other at this site.
    pub group: Option<Group>,
    /// Why the mutant cannot change a result, when the syntax proves it.
    pub equivalent: Option<Reason>,
}

impl Mutant {
    /// The new operator of a mutant that replaces an operator. The text of a shift
    /// can also hold the left operand in parentheses.
    pub fn operator_text(&self) -> &str {
        self.text.as_deref().map_or(self.replacement, |text| {
            text.rsplit(' ').next().unwrap_or(text)
        })
    }
}

/// The replacement text of a negated condition.
pub const NEGATE: &str = "!";

/// One place in a source file with one or more mutants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The whole expression, as a byte range of the original source.
    pub range: Range<usize>,
    /// The shape of the site.
    pub shape: Shape,
    /// The parts of the switch that keep the code around it the same.
    pub form: SwitchForm,
    /// The mutants of the site.
    pub mutants: Vec<Mutant>,
    /// The items around the site, as [`item_of`] gives them.
    pub item: String,
    /// True when a `cfg` attribute other than `cfg(test)` is on an enclosing
    /// item. Then the build can skip the site, and no compile checks it.
    pub under_cfg: bool,
    /// The original range that a mutant of a rebuild operator replaces. The report,
    /// the line data and `--in-diff` use this range.
    pub origin: Option<Range<usize>>,
}

impl Site {
    /// The range that the report and the line data use.
    pub fn report_range(&self) -> &Range<usize> {
        self.origin.as_ref().unwrap_or(&self.range)
    }
}

/// The number of operators that the walk leaves out, by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Skipped {
    /// A constant context or a pattern.
    pub const_context: u32,
    /// Test code.
    pub test_code: u32,
    /// A `let` chain.
    pub let_chain: u32,
    /// Operator tokens in macro arguments and macro bodies, outside test code.
    pub macro_tokens: u32,
}

/// The result of the walk over one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSites {
    /// The sites, sorted by start offset, outer sites first.
    pub sites: Vec<Site>,
    /// The operators that the walk left out.
    pub skipped: Skipped,
    /// The modules that the file declares with `mod name;`.
    pub modules: Vec<ModuleDecl>,
    /// The test code of the file: each outermost item with a test attribute, as a
    /// byte range of the original source, sorted. A test executes these lines
    /// itself, so they are not lines that it tests.
    pub test_code: Vec<Range<usize>>,
}

/// Finds the sites of one file.
///
/// `file_key` is part of each mutant id: use a path relative to the workspace
/// root, so the id does not depend on the checkout.
pub fn find_sites(
    source: &str,
    edition: Edition,
    file_key: &str,
) -> Result<FileSites, ParseOutcome> {
    let offsets = OffsetMap::new(source);
    with_parsed(source, edition, |file, text| {
        let mut walk = Walk {
            offsets: &offsets,
            types: Types::new(file.syntax()),
            edition,
            found: FileSites::default(),
            pending: Vec::new(),
        };
        walk.file(file);
        walk.finish(text, file_key)
    })
}

/// The range of each outermost function in the original source, sorted. A source
/// that does not parse gives no range.
pub fn function_ranges(source: &str, edition: Edition) -> Vec<Range<usize>> {
    let offsets = OffsetMap::new(source);
    with_parsed(source, edition, |file, _| {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for function in file.syntax().descendants().filter_map(ast::Fn::cast) {
            let range = range_of(function.syntax());
            let range = offsets.original(range.start)..offsets.original(range.end);
            if ranges.last().is_none_or(|last| last.end <= range.start) {
                ranges.push(range);
            }
        }
        ranges
    })
    .unwrap_or_default()
}

/// The range of each item with an attribute that can be a macro, in the original
/// source. A source that does not parse gives no range.
pub fn attribute_macro_ranges(source: &str, edition: Edition) -> Vec<Range<usize>> {
    let offsets = OffsetMap::new(source);
    let can_be_macro = |body: &String| {
        let path = body.split(['(', '=']).next().unwrap_or(body);
        !is_builtin_attribute(path)
    };
    with_parsed(source, edition, |file, _| {
        file.syntax()
            .descendants()
            .filter_map(ast::Item::cast)
            .filter(|item| {
                item.attrs()
                    .any(|attr| applied_bodies(&attr).iter().any(can_be_macro))
            })
            .map(|item| {
                let range = range_of(item.syntax());
                offsets.original(range.start)..offsets.original(range.end)
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Maps an offset in the normalized text to an offset in the original source.
/// The normalized text has no byte order mark and has LF line endings.
pub struct OffsetMap {
    /// The length of the byte order mark of the original source.
    mark: usize,
    /// The normalized offset of the line feed of each CRLF.
    crlf: Vec<usize>,
}

impl OffsetMap {
    /// Reads the line endings of the original source.
    pub fn new(original: &str) -> Self {
        let mark = original.len() - strip_byte_order_mark(original).len();
        let crlf = original
            .match_indices("\r\n")
            .enumerate()
            .map(|(removed, (offset, _))| offset - removed - mark)
            .collect();
        Self { mark, crlf }
    }

    /// The original offset of a normalized offset.
    pub fn original(&self, normalized: usize) -> usize {
        normalized
            + self.mark
            + self
                .crlf
                .partition_point(|&line_feed| line_feed < normalized)
    }
}

/// A site before the sort and before its mutants have ids.
struct Pending {
    /// The range in the normalized text.
    range: Range<usize>,
    /// The shape with offsets in the original source.
    shape: Shape,
    /// The form of the switch with offsets in the original source.
    form: SwitchForm,
    replacements: &'static [&'static str],
    /// The proof for each replacement, or an empty list.
    equivalent: Vec<Option<Reason>>,
    group: Option<Group>,
    under_cfg: bool,
    /// The enclosing items, as in [`scope_of`].
    scope: String,
    /// The enclosing items, as in [`item_of`].
    item: String,
}

struct Walk<'a> {
    offsets: &'a OffsetMap,
    types: Types,
    edition: Edition,
    found: FileSites,
    pending: Vec<Pending>,
}

impl Walk<'_> {
    fn file(&mut self, file: &SourceFile) {
        for element in file.syntax().descendants_with_tokens() {
            match element {
                NodeOrToken::Node(node) => self.node(&node),
                NodeOrToken::Token(token) => self.macro_token(&token),
            }
        }
    }

    /// Counts an operator in a token tree. A token tree holds the single
    /// characters of an operator as separate tokens.
    fn macro_token(&mut self, token: &SyntaxToken) {
        let Some(parent) = token.parent() else {
            return;
        };
        let is_operator = parent.kind() == SyntaxKind::TOKEN_TREE
            && token
                .next_token()
                .is_some_and(|next| starts_operator(token.kind(), next.kind()));
        if is_operator && matches!(context_of(&parent), Context::Mutable { .. }) {
            self.found.skipped.macro_tokens += 1;
        }
    }

    fn node(&mut self, node: &SyntaxNode) {
        self.test_code(node);
        if let Some(binary) = ast::BinExpr::cast(node.clone()) {
            self.binary(&binary);
        } else if let Some(if_expr) = ast::IfExpr::cast(node.clone()) {
            if let Some(condition) = if_expr.condition() {
                self.condition(&condition);
            }
        } else if let Some(while_expr) = ast::WhileExpr::cast(node.clone()) {
            if let Some(condition) = while_expr.condition() {
                self.condition(&condition);
            }
        } else if let Some(module) = ast::Module::cast(node.clone()) {
            self.module(&module);
        }
    }

    fn binary(&mut self, binary: &ast::BinExpr) {
        let Some(token) = binary.op_token() else {
            return;
        };
        let Some(replacements) = swaps(token.kind()) else {
            return;
        };
        let (Some(lhs), Some(rhs)) = (binary.lhs(), binary.rhs()) else {
            return;
        };
        let Some(under_cfg) = self.allowed(binary.syntax()) else {
            return;
        };
        if matches!(token.kind(), SyntaxKind::AMP2 | SyntaxKind::PIPE2)
            && (has_chain_let(&lhs) || has_chain_let(&rhs))
        {
            self.found.skipped.let_chain += 1;
            return;
        }
        let Some(form) = switch_form::binary(binary, &self.types, self.edition) else {
            return;
        };
        let original = |offset| self.offsets.original(usize::from(offset));
        self.pending.push(Pending {
            range: range_of(binary.syntax()),
            shape: Shape::Binary {
                lhs_end: original(lhs.syntax().text_range().end()),
                operator_start: original(token.text_range().start()),
                rhs_start: original(rhs.syntax().text_range().start()),
            },
            form: form.map_offsets(|offset| self.offsets.original(offset)),
            replacements,
            equivalent: replacements
                .iter()
                .map(|replacement| equivalent::comparison(binary, replacement))
                .collect(),
            group: grouping(binary.syntax(), replacements[0]),
            under_cfg,
            scope: scope_of(binary.syntax()),
            item: item_of(binary.syntax()),
        });
    }

    fn condition(&mut self, condition: &ast::Expr) {
        let Some(under_cfg) = self.allowed(condition.syntax()) else {
            return;
        };
        // `!(a == b)` is the mutant `a != b`, and `!(a < b)` is the mutant
        // `a >= b` for a total order. A second copy adds a run and inflates the
        // score.
        if is_comparison(condition) {
            return;
        }
        if has_chain_let(condition) {
            self.found.skipped.let_chain += 1;
            return;
        }
        self.pending.push(Pending {
            range: range_of(condition.syntax()),
            shape: Shape::Condition,
            form: SwitchForm::default(),
            replacements: &[NEGATE],
            equivalent: Vec::new(),
            group: None,
            under_cfg,
            scope: scope_of(condition.syntax()),
            item: item_of(condition.syntax()),
        });
    }

    /// Keeps the range of a test item. The walk is in preorder, so an item inside
    /// the last kept range is part of it.
    fn test_code(&mut self, node: &SyntaxNode) {
        if attributes_of(node) != AttrClass::Test {
            return;
        }
        let range = range_of(node);
        let range = self.offsets.original(range.start)..self.offsets.original(range.end);
        if self
            .found
            .test_code
            .last()
            .is_some_and(|last| last.end >= range.end)
        {
            return;
        }
        self.found.test_code.push(range);
    }

    /// The `under_cfg` flag of a node that can hold a site, or `None` after a
    /// count of the skip reason.
    fn allowed(&mut self, node: &SyntaxNode) -> Option<bool> {
        match context_of(node) {
            Context::Mutable { under_cfg } => Some(under_cfg),
            Context::Constant => {
                self.found.skipped.const_context += 1;
                None
            }
            Context::Test => {
                self.found.skipped.test_code += 1;
                None
            }
        }
    }

    fn module(&mut self, module: &ast::Module) {
        if module.semicolon_token().is_none() {
            return;
        }
        let Context::Mutable { under_cfg } = context_of(module.syntax()) else {
            return;
        };
        let Some(name) = module.name() else {
            return;
        };
        let mut inline_path: Vec<String> = module
            .syntax()
            .ancestors()
            .skip(1)
            .filter_map(ast::Module::cast)
            .filter_map(|outer| outer.name())
            .map(|outer| plain_name(&outer))
            .collect();
        inline_path.reverse();
        let decl = ModuleDecl {
            name: plain_name(&name),
            inline_path,
            inline_folder: None,
            path_attr: None,
            under_cfg,
            cfg_off: under_cfg,
            test_only: false,
        };
        // Test code gets no mutants, so the walk skips a test-only file.
        self.found.modules.extend(
            decl.for_module(module)
                .into_iter()
                .filter(|decl| !decl.test_only),
        );
    }

    fn finish(mut self, text: &str, file_key: &str) -> FileSites {
        // Two sites with one range are a condition and its binary expression.
        // The condition is the outer one, because its arm negates the whole.
        self.pending.sort_by_key(|site| {
            (
                site.range.start,
                std::cmp::Reverse(site.range.end),
                matches!(site.shape, Shape::Binary { .. }),
            )
        });
        let mut occurrences: BTreeMap<(&str, &str), u32> = BTreeMap::new();
        for site in &self.pending {
            let site_text = text.get(site.range.clone()).unwrap_or_default();
            let occurrence = occurrences.entry((&site.scope, site_text)).or_default();
            let mutants = site
                .replacements
                .iter()
                .enumerate()
                .map(|(index, &replacement)| {
                    let operator = operator_name(replacement);
                    Mutant {
                        id: mutant_id(IdInput {
                            file: file_key,
                            scope: &site.scope,
                            site_text,
                            occurrence: *occurrence,
                            operator,
                            replacement,
                        }),
                        replacement,
                        operator,
                        text: None,
                        group: site.group,
                        equivalent: site.equivalent.get(index).copied().flatten(),
                    }
                })
                .collect();
            *occurrence += 1;
            self.found.sites.push(Site {
                range: self.offsets.original(site.range.start)
                    ..self.offsets.original(site.range.end),
                shape: site.shape,
                form: site.form.clone(),
                mutants,
                item: site.item.clone(),
                under_cfg: site.under_cfg,
                origin: None,
            });
        }
        self.found
    }
}

/// The inline modules, traits, impl blocks and functions around a node, outermost first.
/// A mutant id holds this text, so a new site with the same text in another function does
/// not change the id. A change of this text changes each saved id.
pub fn scope_of(node: &SyntaxNode) -> String {
    enclosing_items(node, |item| {
        let compact = |ty: Option<ast::Type>| -> String {
            ty.map_or_else(String::new, |ty| ty.syntax().text().to_string())
                .split_whitespace()
                .collect()
        };
        format!(
            "impl {} for {}",
            compact(item.trait_()),
            compact(item.self_ty())
        )
    })
}

/// The items of [`scope_of`] for the report, in the form of the source: `impl Clock for
/// Fake/fn now`, or `impl Fake/fn new` for an impl block without a trait.
pub fn item_of(node: &SyntaxNode) -> String {
    enclosing_items(node, |item| {
        let target = item.self_ty().map_or_else(String::new, |ty| type_text(&ty));
        item.trait_().map_or_else(
            || format!("impl {target}"),
            |of| format!("impl {} for {target}", type_text(&of)),
        )
    })
}

/// The text of a type on one line, without comments. One space replaces each run of
/// whitespace.
fn type_text(ty: &ast::Type) -> String {
    let mut text = String::new();
    for token in ty
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
    {
        if token.kind().is_trivia() {
            text.push(' ');
        } else {
            text.push_str(token.text());
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The items around a node, outermost first. `block` writes an impl block.
fn enclosing_items(node: &SyntaxNode, block: fn(&ast::Impl) -> String) -> String {
    let mut parts: Vec<String> = node
        .ancestors()
        .filter_map(|ancestor| {
            if let Some(item) = ast::Fn::cast(ancestor.clone()) {
                return Some(format!("fn {}", plain_name(&item.name()?)));
            }
            if let Some(item) = ast::Module::cast(ancestor.clone()) {
                return Some(format!("mod {}", plain_name(&item.name()?)));
            }
            if let Some(item) = ast::Trait::cast(ancestor.clone()) {
                return Some(format!("trait {}", plain_name(&item.name()?)));
            }
            Some(block(&ast::Impl::cast(ancestor)?))
        })
        .collect();
    parts.reverse();
    parts.join("/")
}

/// The text range of a node as a byte range.
pub fn range_of(node: &SyntaxNode) -> Range<usize> {
    let range = node.text_range();
    usize::from(range.start())..usize::from(range.end())
}

/// Parentheses that keep the operands of a binary expression intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// A looser operator needs the same boundary as the arm of a switch.
    Expression,
    /// A tighter operator can take part of a compound operand.
    Operands,
}

impl Group {
    pub fn render(self, left: &str, operator: &str, right: &str) -> String {
        match self {
            Self::Expression => format!("({left}{operator}{right})"),
            Self::Operands => {
                let left = left.trim_end_matches([' ', '\t']);
                let right = right.trim_start_matches([' ', '\t']);
                format!("({left}) {operator} ({right})")
            }
        }
    }
}

/// Keep `a - (b + c)` for the inner swap in `a - b * c` and
/// `a / (b * c)` for the outer swap. A slash next to `*` can start a comment.
pub fn grouping(node: &SyntaxNode, replacement: &str) -> Option<Group> {
    if matches!(replacement, "*" | "/" | "&")
        && node.children_with_tokens().any(|child| {
            matches!(
                child.kind(),
                SyntaxKind::BIN_EXPR
                    | SyntaxKind::PREFIX_EXPR
                    | SyntaxKind::REF_EXPR
                    | SyntaxKind::COMMENT
            )
        })
    {
        return Some(Group::Operands);
    }
    let outer = node.parent().and_then(ast::BinExpr::cast)?.op_token()?;
    let group = match replacement {
        "||" => matches!(outer.kind(), SyntaxKind::AMP2 | SyntaxKind::PIPE2),
        "|" => matches!(
            outer.kind(),
            SyntaxKind::AMP | SyntaxKind::CARET | SyntaxKind::PIPE
        ),
        "^" => matches!(outer.kind(), SyntaxKind::AMP | SyntaxKind::CARET),
        "+" => matches!(
            outer.kind(),
            SyntaxKind::PLUS
                | SyntaxKind::MINUS
                | SyntaxKind::STAR
                | SyntaxKind::SLASH
                | SyntaxKind::PERCENT
        ),
        _ => false,
    };
    group.then_some(Group::Expression)
}

/// The replacements of a binary operator, or `None` when it has no mutant.
const fn swaps(kind: SyntaxKind) -> Option<&'static [&'static str]> {
    Some(match kind {
        SyntaxKind::AMP2 => &["||"],
        SyntaxKind::PIPE2 => &["&&"],
        SyntaxKind::EQ2 => &["!="],
        SyntaxKind::NEQ => &["=="],
        SyntaxKind::L_ANGLE => &["<=", ">="],
        SyntaxKind::LTEQ => &["<", ">"],
        SyntaxKind::R_ANGLE => &[">=", "<="],
        SyntaxKind::GTEQ => &[">", "<"],
        _ => return None,
    })
}

/// True for the two characters of an operator with a mutant. A lone `<` or `>`
/// in a token tree can be a generic bracket, so it does not count.
const fn starts_operator(first: SyntaxKind, second: SyntaxKind) -> bool {
    matches!(
        (first, second),
        (SyntaxKind::AMP, SyntaxKind::AMP)
            | (SyntaxKind::PIPE, SyntaxKind::PIPE)
            | (
                SyntaxKind::EQ | SyntaxKind::BANG | SyntaxKind::L_ANGLE | SyntaxKind::R_ANGLE,
                SyntaxKind::EQ
            )
    )
}

/// True when the expression is a `let`, or a chain with a `let` at its top.
pub fn has_chain_let(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::LetExpr(_) => true,
        ast::Expr::BinExpr(binary) => {
            binary.lhs().is_some_and(|lhs| has_chain_let(&lhs))
                || binary.rhs().is_some_and(|rhs| has_chain_let(&rhs))
        }
        ast::Expr::ParenExpr(paren) => paren.expr().is_some_and(|inner| has_chain_let(&inner)),
        _ => false,
    }
}

/// What the enclosing nodes allow for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Context {
    /// A site can go here.
    Mutable { under_cfg: bool },
    /// The compiler evaluates this code, or the code is not an expression.
    Constant,
    /// Test code, compiled only for tests.
    Test,
}

/// Reads the enclosing nodes of `node`, and `node` itself.
fn context_of(node: &SyntaxNode) -> Context {
    let (mut constant, mut under_cfg, mut closure) = (false, false, false);
    let mut child: Option<SyntaxNode> = None;
    for ancestor in node.ancestors() {
        match attributes_of(&ancestor) {
            AttrClass::Test => return Context::Test,
            AttrClass::Cfg => under_cfg = true,
            AttrClass::Other => {}
        }
        if is_non_runtime_node(&ancestor, child.as_ref()) {
            constant = true;
        } else {
            closure = closure || is_closure_body(&ancestor, child.as_ref());
            constant = constant || (!closure && is_const_eval_node(&ancestor));
        }
        child = Some(ancestor);
    }
    if constant {
        Context::Constant
    } else {
        Context::Mutable { under_cfg }
    }
}

/// Reads only the attributes of the enclosing nodes: `None` in test code, else
/// the `under_cfg` flag. A rebuild can mutate a constant context, so this
/// function does not look at those nodes.
pub fn attr_context(node: &SyntaxNode) -> Option<bool> {
    let mut under_cfg = false;
    for ancestor in node.ancestors() {
        match attributes_of(&ancestor) {
            AttrClass::Test => return None,
            AttrClass::Cfg => under_cfg = true,
            AttrClass::Other => {}
        }
    }
    Some(under_cfg)
}

/// True when `node` or an enclosing node is a constant context. The compiler can
/// evaluate the code there, so a test can see a change that no test process
/// executes. The body of a closure is not: the compiler does not call a closure,
/// also when the closure is in a `const` or a `static`, as in a table of tests.
pub fn in_constant_context(node: &SyntaxNode) -> bool {
    let mut child: Option<SyntaxNode> = None;
    let mut closure = false;
    for ancestor in node.ancestors() {
        if is_non_runtime_node(&ancestor, child.as_ref()) {
            return true;
        }
        if !closure && is_const_eval_node(&ancestor) {
            return true;
        }
        closure = closure || is_closure_body(&ancestor, child.as_ref());
        child = Some(ancestor);
    }
    false
}

/// True when `child` is the body of the closure `node`. Code there runs only when
/// a process calls the closure, so it is no constant context. A `const` closure
/// can run at compile time, so the walk goes past it to what encloses it.
fn is_closure_body(node: &SyntaxNode, child: Option<&SyntaxNode>) -> bool {
    ast::ClosureExpr::cast(node.clone())
        .filter(|closure| closure.const_token().is_none())
        .and_then(|closure| closure.body())
        .is_some_and(|body| Some(body.syntax()) == child)
}

/// True when `node` cannot yield a runtime closure value, such as a pattern,
/// type, attribute, const generic argument, enum discriminant or array length.
fn is_non_runtime_node(node: &SyntaxNode, child: Option<&SyntaxNode>) -> bool {
    let kind = node.kind();
    if ast::Pat::can_cast(kind) {
        return true;
    }
    match kind {
        SyntaxKind::CONST_ARG
        | SyntaxKind::CONST_PARAM
        | SyntaxKind::ARRAY_TYPE
        | SyntaxKind::VARIANT
        | SyntaxKind::ATTR => true,
        SyntaxKind::ARRAY_EXPR => {
            ast::ArrayExpr::cast(node.clone()).is_some_and(|array| in_repeat_length(&array, child))
        }
        _ => false,
    }
}

/// True when `node` is a constant evaluation container that can hold a runtime
/// closure value: `const`, `static`, `const fn` or `const {}`.
fn is_const_eval_node(node: &SyntaxNode) -> bool {
    match node.kind() {
        SyntaxKind::CONST | SyntaxKind::STATIC => true,
        SyntaxKind::FN => ast::Fn::cast(node.clone()).is_some_and(|f| f.const_token().is_some()),
        SyntaxKind::BLOCK_EXPR => {
            ast::BlockExpr::cast(node.clone()).is_some_and(|b| b.const_token().is_some())
        }
        _ => false,
    }
}

/// True when `child` is the length of a `[value; length]` expression.
fn in_repeat_length(array: &ast::ArrayExpr, child: Option<&SyntaxNode>) -> bool {
    let Some(child) = child else {
        return false;
    };
    array.semicolon_token().is_some()
        && array
            .exprs()
            .nth(1)
            .is_some_and(|length| length.syntax() == child)
}

/// The operator name of a replacement.
fn operator_name(replacement: &str) -> &'static str {
    match replacement {
        NEGATE => "negate-condition",
        "&&" | "||" => "logical-operator",
        _ => "relational-operator",
    }
}

/// True when the expression is a comparison, also inside parentheses.
fn is_comparison(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::BinExpr(binary) => binary.op_token().is_some_and(|token| {
            matches!(
                token.kind(),
                SyntaxKind::EQ2
                    | SyntaxKind::NEQ
                    | SyntaxKind::L_ANGLE
                    | SyntaxKind::LTEQ
                    | SyntaxKind::R_ANGLE
                    | SyntaxKind::GTEQ
            )
        }),
        ast::Expr::ParenExpr(paren) => paren.expr().is_some_and(|inner| is_comparison(&inner)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDITION: Edition = Edition::Edition2021;

    fn file(source: &str) -> FileSites {
        match find_sites(source, EDITION, "src/lib.rs") {
            Ok(found) => found,
            Err(outcome) => panic!("the source must parse: {outcome:?}"),
        }
    }

    /// The text of each site with its replacements.
    fn found(source: &str) -> Vec<(String, Vec<&'static str>)> {
        file(source)
            .sites
            .iter()
            .map(|site| {
                (
                    source[site.range.clone()].to_owned(),
                    site.mutants.iter().map(|m| m.replacement).collect(),
                )
            })
            .collect()
    }

    fn in_fn(body: &str) -> String {
        format!("fn f(a: bool, b: bool) -> bool {{ {body} }}")
    }

    fn assert_no_sites(source: &str) {
        assert_eq!(found(source), Vec::new(), "{source}");
    }

    #[test]
    fn each_operator_has_its_swaps() {
        for (op, swaps) in [
            ("&&", vec!["||"]),
            ("||", vec!["&&"]),
            ("==", vec!["!="]),
            ("!=", vec!["=="]),
            ("<", vec!["<=", ">="]),
            ("<=", vec!["<", ">"]),
            (">", vec![">=", "<="]),
            (">=", vec![">", "<"]),
        ] {
            let expr = format!("a {op} b");
            let source = in_fn(&expr);
            assert_eq!(found(&source), vec![(expr, swaps)], "{op}");
        }
    }

    #[test]
    fn other_binary_operators_have_no_site() {
        assert_no_sites("fn f(a: u8, b: u8) -> u8 { a + b - a * b / 2 % 3 ^ 1 | 2 & 3 << 1 >> 2 }");
        assert_no_sites("fn f(mut a: u8) { a = 1; a += 1; a >>= 1; }");
    }

    #[test]
    fn if_and_while_conditions_are_negated() {
        assert_eq!(
            found("fn f(a: bool) { if a {} while a {} }"),
            vec![
                ("a".to_owned(), vec![NEGATE]),
                ("a".to_owned(), vec![NEGATE])
            ]
        );
    }

    #[test]
    fn condition_comes_before_the_binary_site_at_the_same_range() {
        assert_eq!(
            found("fn f(a: bool, b: bool) { if a && b {} }"),
            vec![
                ("a && b".to_owned(), vec![NEGATE]),
                ("a && b".to_owned(), vec!["||"])
            ]
        );
    }

    #[test]
    fn negation_of_a_comparison_is_not_a_second_mutant() {
        for source in [
            "fn f(a: u8, b: u8) { if a == b {} }",
            "fn f(a: u8, b: u8) { if (a == b) {} }",
            "fn f(a: u8, b: u8) { while a < b {} }",
        ] {
            let sites = found(source);
            assert_eq!(sites.len(), 1, "{source}");
            assert!(!sites[0].1.contains(&NEGATE), "{source}");
        }
    }

    #[test]
    fn nested_sites_are_sorted_outer_first() {
        let names: Vec<String> = found(&in_fn("a == b && b != a"))
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert_eq!(names, ["a == b && b != a", "a == b", "b != a"]);
    }

    #[test]
    fn constant_contexts_have_no_site() {
        for source in [
            "const C: bool = 1 == 2;",
            "static S: bool = 1 < 2;",
            "const fn f(a: bool) -> bool { if a { a && a } else { a } }",
            "fn f() -> bool { const { 1 == 2 } }",
            "fn f() { let _ = [0_u8; if 1 == 2 { 1 } else { 2 }]; }",
            "type T = [u8; (1 < 2) as usize];",
            "enum E { A = (1 == 2) as isize }",
            "struct G<const B: bool>; type H = G<{ 1 == 2 }>;",
            "struct D<const B: bool = { 1 == 2 }>;",
            "impl X { const C: bool = 1 == 2; }",
        ] {
            assert_no_sites(source);
            assert!(file(source).skipped.const_context > 0, "{source}");
        }
    }

    #[test]
    fn a_closure_body_in_a_constant_context_is_runtime_code() {
        assert_eq!(
            found("const F: fn(bool, bool) -> bool = |a, b| a || b;"),
            vec![("a || b".to_owned(), vec!["&&"])]
        );
        assert_eq!(
            found("static T: &[(&str, fn(u8) -> bool)] = &[(\"x\", |x| { x > 1 })];"),
            vec![("x > 1".to_owned(), vec![">=", "<="])]
        );
        // A constant inside the body, the code around the closure, a const
        // closure, and a closure in a non-runtime container stay constant.
        for source in [
            "const F: fn() -> bool = || { const C: bool = 1 == 2; C };",
            "const N: usize = if 1 == 2 { (|| 0)() } else { 1 };",
            "const F: fn(bool, bool) -> bool = const |a, b| a || b;",
            "fn f() { let _ = [0_u8; { let _ = || 1 == 2; 1 }]; }",
            "fn f(x: u8) { match x { const { let _ = || 1 == 2; 0 } => {} _ => {} } }",
        ] {
            assert_no_sites(source);
            assert!(file(source).skipped.const_context > 0, "{source}");
        }
    }

    #[test]
    fn repeat_value_is_a_site_but_its_length_is_not() {
        assert_eq!(
            found("fn f(a: u8) { let _ = [a == 1; 1 + 2 * (3 > 2) as usize]; }"),
            vec![("a == 1".to_owned(), vec!["!="])]
        );
    }

    #[test]
    fn macro_arguments_and_bodies_have_no_site_and_are_counted() {
        let source = "macro_rules! m { () => { 1 == 2 } }\n\
                      fn f(a: u8) { assert!(a == 1 && a != 2); }";
        assert_no_sites(source);
        assert_eq!(file(source).skipped.macro_tokens, 4);
    }

    #[test]
    fn attribute_arguments_have_no_site() {
        assert_no_sites("#[doc = a == b] fn f() {}");
    }

    #[test]
    fn test_code_has_no_site() {
        for source in [
            "#[test] fn t() { let _ = 1 == 2; }",
            "#[tokio::test] async fn t() { let _ = 1 == 2; }",
            "#[cfg(test)] mod tests { fn g() { let _ = 1 == 2; } }",
            "#[cfg(all(test, unix))] fn g() { let _ = 1 == 2; }",
        ] {
            assert_no_sites(source);
            assert_eq!(file(source).skipped.test_code, 1, "{source}");
        }
    }

    #[test]
    fn test_code_is_each_outermost_test_item() {
        let source = "\u{feff}fn f() {}\r\n#[cfg(test)] mod tests {\r\n#[test] fn t() {}\r\n}\r\n#[test] fn u() {}\r\n";
        let found = file(source);
        let texts: Vec<&str> = found
            .test_code
            .iter()
            .map(|range| &source[range.clone()])
            .collect();
        assert_eq!(
            texts,
            [
                "#[cfg(test)] mod tests {\r\n#[test] fn t() {}\r\n}",
                "#[test] fn u() {}"
            ]
        );
        assert!(file("#[cfg(not(test))] fn g() {}").test_code.is_empty());
    }

    #[test]
    fn test_code_covers_inner_cfg_test_and_macro_test_attributes() {
        let whole_file = "#![cfg(test)]\nfn helper() {}\n#[test] fn t() {}\n";
        let found = file(whole_file);
        let texts: Vec<&str> = found
            .test_code
            .iter()
            .map(|range| &whole_file[range.clone()])
            .collect();
        assert_eq!(texts, [whole_file]);

        let inline = "fn prod() {}\nmod tests {\n    #![cfg(test)]\n    #[tokio::test]\n    async fn t() {}\n}\n";
        let found = file(inline);
        let texts: Vec<&str> = found
            .test_code
            .iter()
            .map(|range| &inline[range.clone()])
            .collect();
        assert_eq!(
            texts,
            ["{\n    #![cfg(test)]\n    #[tokio::test]\n    async fn t() {}\n}"]
        );

        let attrs = "#[cfg(all(test, unix))] fn a() {}\n#[tokio::test] async fn b() {}\n";
        let found = file(attrs);
        let texts: Vec<&str> = found
            .test_code
            .iter()
            .map(|range| &attrs[range.clone()])
            .collect();
        assert_eq!(
            texts,
            [
                "#[cfg(all(test, unix))] fn a() {}",
                "#[tokio::test] async fn b() {}",
            ]
        );
    }

    #[test]
    fn cfg_not_test_is_a_site_under_cfg() {
        let found = file("#[cfg(not(test))] fn g() -> bool { 1 == 2 }");
        assert_eq!(found.sites.len(), 1);
        assert!(found.sites[0].under_cfg);
        assert!(!file(&in_fn("a == b")).sites[0].under_cfg);
    }

    #[test]
    fn let_chain_keeps_comparisons_but_not_its_own_operators() {
        let source = "fn f(a: Option<u8>) { if let Some(x) = a && x == 1 {} }";
        assert_eq!(found(source), vec![("x == 1".to_owned(), vec!["!="])]);
        assert_eq!(file(source).skipped.let_chain, 2);
    }

    #[test]
    fn if_let_condition_is_not_negated() {
        assert_no_sites("fn f(a: Option<u8>) { if let Some(_) = a {} while let Some(_) = a {} }");
    }

    #[test]
    fn let_inside_a_nested_block_does_not_stop_the_condition() {
        let source = "fn f(a: Option<u8>) { if { if let Some(_) = a { true } else { false } } {} }";
        let texts: Vec<String> = found(source).into_iter().map(|(text, _)| text).collect();
        assert_eq!(texts.len(), 1);
        assert!(texts[0].starts_with("{ if let"));
    }

    #[test]
    fn ids_do_not_change_when_unrelated_code_moves() {
        let ids = |source: &str| -> Vec<u64> {
            file(source)
                .sites
                .iter()
                .flat_map(|site| site.mutants.iter().map(|m| m.id))
                .collect()
        };
        let first = ids("fn f(a: u8) -> bool { a == 1 }");
        let moved = ids("fn g() {}\n\nfn f(a: u8) -> bool { a  ==  1 }\n");
        assert_eq!(first.len(), 1);
        assert_ne!(first[0], 0);
        assert_eq!(ids("fn g() {}\nfn f(a: u8) -> bool { a == 1 }"), first);
        assert_ne!(moved, first, "the id reads the site text");
    }

    #[test]
    fn the_item_names_an_impl_block_as_the_source_writes_it() {
        for (block, item) in [
            ("impl A", "impl A/fn f"),
            ("impl T<'a> for &'a\n    A", "impl T<'a> for &'a A/fn f"),
            (
                "impl T for A<u8, // width\n    /* height */ u8>",
                "impl T for A<u8, u8>/fn f",
            ),
            (
                "impl A<{ \"a\nb\".len() }>",
                "impl A<{ \"a b\".len() }>/fn f",
            ),
        ] {
            let source = format!("{block} {{ fn f(&self) -> bool {{ self.0 == 1 }} }}");
            assert_eq!(file(&source).sites[0].item, item);
        }
    }

    #[test]
    fn ids_differ_by_file_by_replacement_and_by_occurrence() {
        let source = "fn f(a: u8) -> (bool, bool) { (a < 1, a < 1) }";
        let sites = file(source).sites;
        let ids: Vec<u64> = sites
            .iter()
            .flat_map(|site| site.mutants.iter().map(|m| m.id))
            .collect();
        assert_eq!(ids.len(), 4);
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 4);
        let Ok(other) = find_sites(source, EDITION, "src/other.rs") else {
            panic!("the source parses");
        };
        assert_ne!(other.sites[0].mutants[0].id, ids[0]);
    }

    /// The id of a mutant stays when other code changes.
    #[test]
    fn an_id_does_not_depend_on_the_sites_of_other_functions() {
        let ids = |source: &str, function: &str| -> Vec<u64> {
            let found = file(source);
            let start = source.find(function).unwrap_or(0);
            let end = start + source[start..].find('}').unwrap_or(0);
            found
                .sites
                .iter()
                .filter(|site| (start..end).contains(&site.range.start))
                .flat_map(|site| site.mutants.iter().map(|mutant| mutant.id))
                .collect()
        };
        let base = "fn a(x: u8) -> bool { x > 0 }\nfn b(x: u8) -> bool { x > 0 }\n";
        let (a, b) = (ids(base, "fn a"), ids(base, "fn b"));
        assert_ne!(a, b);
        let added = format!("fn z(x: u8) -> bool {{ x > 0 }}\n{base}");
        assert_eq!(ids(&added, "fn a"), a);
        assert_eq!(ids(&added, "fn b"), b);
        let edited = "fn a(x: u8) -> bool { x>0 }\nfn b(x: u8) -> bool { x > 0 }\n";
        assert_eq!(ids(edited, "fn b"), b);
        assert!(
            !ids(edited, "fn a")
                .iter()
                .any(|id| a.contains(id) || b.contains(id))
        );
    }

    #[test]
    fn crlf_offsets_map_back_to_the_original_bytes() {
        let source = "fn f(a: u8) -> bool {\r\n    let _ = \"x\r\ny\";\r\n    a == 1\r\n}\r\n";
        let sites = file(source).sites;
        assert_eq!(&source[sites[0].range.clone()], "a == 1");
        let Shape::Binary {
            lhs_end, rhs_start, ..
        } = sites[0].shape
        else {
            panic!("a binary site");
        };
        assert_eq!(&source[lhs_end..rhs_start], " == ");
    }

    #[test]
    fn each_test_only_condition_is_test_code() {
        for attr in [
            "#[cfg(test)]",
            "#[cfg(all(test, not(miri)))]",
            "#[cfg(all(not(miri), test))]",
            "#[cfg(any(test, doctest))]",
            "#[cfg(doctest)]",
            "#[cfg_attr(test, rstest)]",
            "#[cfg_attr(all(test, unix), tokio::test)]",
            "#[rstest]",
            "#[tokio::test(flavor = \"current_thread\")]",
            "#[test_case(1)]",
            "#[bench]",
            "#[test::bench]",
        ] {
            let source = format!("{attr}\nfn f(a: u8) -> bool {{ a == 1 }}\n");
            assert!(file(&source).sites.is_empty(), "{attr}");
        }
    }

    #[test]
    fn a_condition_that_holds_outside_tests_is_not_test_code() {
        for attr in [
            "#[cfg(not(test))]",
            "#[cfg(any(test, feature = \"x\"))]",
            "#[cfg(unix)]",
            "#[cfg_attr(test, derive(Clone))]",
            "#[cfg_attr(unix, rstest)]",
            "#[attest]",
            "#[m::bench]",
            "#[gpui::bench]",
        ] {
            let source = format!("{attr}\nfn f(a: u8) -> bool {{ a == 1 }}\n");
            assert!(!file(&source).sites.is_empty(), "{attr}");
        }
    }

    #[test]
    fn a_byte_order_mark_moves_each_offset() {
        let source = "\u{feff}fn f() -> bool {\r\n    1 == 2\r\n}\r\n";
        let sites = file(source).sites;
        assert_eq!(&source[sites[0].range.clone()], "1 == 2");
    }

    #[test]
    fn crlf_and_lf_give_the_same_ids() {
        let lf = file("fn f(a: u8) -> bool {\n    a\n    == 1\n}\n");
        let crlf = file("fn f(a: u8) -> bool {\r\n    a\r\n    == 1\r\n}\r\n");
        assert_eq!(lf.sites[0].mutants, crlf.sites[0].mutants);
    }

    #[test]
    fn parse_error_is_returned() {
        assert!(matches!(
            find_sites("fn f( {", EDITION, "src/lib.rs"),
            Err(ParseOutcome::Failed { .. })
        ));
    }

    #[test]
    fn outlined_modules_are_listed() {
        let source = "mod a;\n#[cfg(unix)] mod r#try;\n#[path = \"x/y.rs\"] mod z;\n\
                      #[cfg(test)] mod tests;\nmod inline { mod nested; }\nmod other {}\n";
        let modules = file(source).modules;
        let names: Vec<(&str, bool, Option<&str>, usize)> = modules
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.under_cfg,
                    m.path_attr.as_deref(),
                    m.inline_path.len(),
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("a", false, None, 0),
                ("try", true, None, 0),
                ("z", false, Some("x/y.rs"), 0),
                ("nested", false, None, 1),
            ]
        );
    }

    #[test]
    fn each_cfg_attr_path_of_a_module_is_a_declaration_under_cfg() {
        let source = "#[cfg_attr(unix, path = \"plat/unix.rs\")]\n\
                      #[cfg_attr(windows, path = \"plat/windows.rs\")]\nmod platform;\n";
        let modules = file(source).modules;
        let found: Vec<(Option<&str>, bool, bool)> = modules
            .iter()
            .map(|m| (m.path_attr.as_deref(), m.under_cfg, m.cfg_off))
            .collect();
        assert_eq!(
            found,
            [
                (None, true, true),
                (Some("plat/unix.rs"), true, true),
                (Some("plat/windows.rs"), true, true),
            ]
        );
    }

    #[test]
    fn a_cfg_attr_test_path_of_a_module_is_not_a_declaration() {
        let source = "#[cfg_attr(test, path = \"mock.rs\")]\n\
                      #[cfg_attr(unix, cfg_attr(test, path = \"mock_unix.rs\"))]\nmod imp;\n";
        let modules = file(source).modules;
        let found: Vec<Option<&str>> = modules.iter().map(|m| m.path_attr.as_deref()).collect();
        assert_eq!(found, [None]);
    }
}
