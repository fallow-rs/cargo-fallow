//! The normalized token stream of a file.
//!
//! The stream comes from the tokens of the parsed tree, so it is the same
//! stream that the other checks see. Whitespace and comments, also doc
//! comments, are not tokens. With `ignore-imports`, the tokens of `use` items
//! and `extern crate` items are left out.
//!
//! Each token has a `test` flag: true inside an item with a test attribute,
//! for example `#[cfg(test)]` or `#[test]`. `production = true` leaves these
//! tokens out.
//!
//! Each token becomes a hash of its class and, unless the mode normalizes the
//! class, its text. `exact` keeps every text (with optional string blinding
//! via `ignore-string-values`). `structural` renames local bindings
//! consistently per function while keeping API names and literals intact.
//! `loose` blinds names, lifetimes, strings and numbers. Keywords and
//! punctuation are never blinded.

use ra_ap_syntax::{NodeOrToken, SyntaxKind, SyntaxNode, SyntaxToken, WalkEvent};
use rustc_hash::FxHashMap;
use xxhash_rust::xxh3::{Xxh3, xxh3_64};

use crate::attrs::{AttrClass, attributes_of};
use crate::structure::config::Mode;
use crate::structure::source::{LineCursor, LineIndex, is_space_or_comment};

/// Bit 31 of `column_and_test` marks a token inside a test item.
const TEST_BIT: u32 = 1 << 31;

/// One token of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    /// The hash of the normalized token.
    pub hash: u64,
    /// The first line. It starts at 1.
    pub line: u32,
    /// The first column (bits 0..31, starting at 1) and the test flag (bit 31).
    column_and_test: u32,
    /// The last line.
    pub end_line: u32,
    /// The column after the last character.
    pub end_column: u32,
}

impl Token {
    /// Builds a token from its hash, span and test flag.
    pub const fn new(
        hash: u64,
        line: u32,
        column: u32,
        end_line: u32,
        end_column: u32,
        test: bool,
    ) -> Self {
        let flag = if test { TEST_BIT } else { 0 };
        let clamped = if column < !TEST_BIT {
            column
        } else {
            !TEST_BIT
        };
        Self {
            hash,
            line,
            column_and_test: clamped | flag,
            end_line,
            end_column,
        }
    }

    /// The first column. It starts at 1.
    pub const fn column(self) -> u32 {
        self.column_and_test & !TEST_BIT
    }

    /// True inside an item with a test attribute.
    pub const fn is_test(self) -> bool {
        (self.column_and_test & TEST_BIT) != 0
    }

    /// A copy of this token with `hash` and its test flag cleared.
    pub const fn as_barrier(self, hash: u64) -> Self {
        Self {
            hash,
            column_and_test: self.column_and_test & !TEST_BIT,
            ..self
        }
    }
}

/// True for a node with a test attribute, for example `#[cfg(test)]`,
/// `#[test]` or `#[cfg_attr(test, test)]`.
pub fn is_test_item(node: &SyntaxNode) -> bool {
    attributes_of(node) == AttrClass::Test
}

/// The number of lines with a part of a test item below `root`. A line counts
/// once, also when two test items share it.
#[cfg(test)]
pub fn test_lines(root: &SyntaxNode, index: &LineIndex<'_>) -> u32 {
    let mut ranges = Vec::new();
    let mut walk = root.preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if is_test_item(&node) {
            let range = node.text_range();
            ranges.push((
                index.position(range.start()).0,
                index.position(range.end()).0,
            ));
            walk.skip_subtree();
        }
    }
    ranges.sort_unstable();
    let (mut lines, mut covered) = (0, 0);
    for (first, last) in ranges {
        let first = first.max(covered + 1);
        if last >= first {
            lines += last - first + 1;
            covered = last;
        }
    }
    lines
}

/// The class of a token for the normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Name,
    Text,
    Number,
    Other,
}

const fn class(kind: SyntaxKind) -> Class {
    match kind {
        SyntaxKind::IDENT | SyntaxKind::LIFETIME_IDENT => Class::Name,
        SyntaxKind::STRING
        | SyntaxKind::BYTE_STRING
        | SyntaxKind::C_STRING
        | SyntaxKind::CHAR
        | SyntaxKind::BYTE => Class::Text,
        SyntaxKind::INT_NUMBER | SyntaxKind::FLOAT_NUMBER => Class::Number,
        _ => Class::Other,
    }
}

const fn blinds(mode: Mode, class: Class, ignore_string_values: bool) -> bool {
    match mode {
        Mode::Exact | Mode::Structural => ignore_string_values && matches!(class, Class::Text),
        Mode::Loose => matches!(class, Class::Name | Class::Text | Class::Number),
    }
}

/// The hash of one token in `mode`.
fn token_hash(
    mode: Mode,
    ignore_string_values: bool,
    kind: SyntaxKind,
    text: &str,
    local_slot: Option<u32>,
) -> u64 {
    if let Some(slot) = local_slot {
        let mut buf = [0_u8; 5];
        buf[0] = 5;
        buf[1..5].copy_from_slice(&slot.to_le_bytes());
        return xxh3_64(&buf);
    }
    let class = class(kind);
    let tag: u8 = match class {
        Class::Name => 1,
        Class::Text => 2,
        Class::Number => 3,
        Class::Other => 4,
    };
    if blinds(mode, class, ignore_string_values) {
        return xxh3_64(&[tag]);
    }
    let bytes = text.as_bytes();
    if bytes.len() < 128 {
        let mut buf = [0_u8; 128];
        buf[0] = tag;
        buf[1..=bytes.len()].copy_from_slice(bytes);
        return xxh3_64(&buf[..=bytes.len()]);
    }
    let mut hasher = Xxh3::new();
    hasher.update(&[tag]);
    hasher.update(bytes);
    hasher.digest()
}

/// Per-scope local binding table for `Mode::Structural`.
#[derive(Default)]
struct LocalScope {
    bindings: FxHashMap<String, u32>,
}

impl LocalScope {
    fn declare(&mut self, name: &str, next_slot: &mut u32) -> u32 {
        if let Some(&slot) = self.bindings.get(name) {
            return slot;
        }
        let slot = *next_slot;
        *next_slot += 1;
        self.bindings.insert(name.to_owned(), slot);
        slot
    }

    fn lookup(&self, name: &str) -> Option<u32> {
        self.bindings.get(name).copied()
    }
}

/// True when an `IDENT_PAT` identifier introduces a local binding rather than
/// matching an uppercase constant or unit enum variant (e.g. `None`, `MAX`).
fn is_local_binding_pat(token: &SyntaxToken) -> bool {
    let text = token.text();
    if text
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_lowercase() || ch == '_')
    {
        return true;
    }
    // An uppercase identifier is still a local binding when qualified with
    // `mut` or `ref`, or when it is a function/closure parameter or `let`/`for`
    // binding (never a match-arm unit variant).
    let Some(name_node) = token.parent() else {
        return false;
    };
    let Some(pat_node) = name_node.parent() else {
        return false;
    };
    let has_binding_modifier = pat_node
        .children_with_tokens()
        .any(|child| matches!(child.kind(), SyntaxKind::MUT_KW | SyntaxKind::REF_KW));
    has_binding_modifier
        || pat_node.parent().is_some_and(|parent| {
            matches!(
                parent.kind(),
                SyntaxKind::PARAM | SyntaxKind::LET_STMT | SyntaxKind::FOR_EXPR
            )
        })
}

/// True when an `IDENT` token is an unqualified local variable reference in an
/// expression (not a struct field name, method name, type name, or qualified
/// path segment).
fn is_local_var_ref(token: &SyntaxToken) -> bool {
    let Some(name_ref) = token.parent() else {
        return false;
    };
    if name_ref.kind() != SyntaxKind::NAME_REF {
        return false;
    }
    let Some(segment) = name_ref.parent() else {
        return false;
    };
    if segment.kind() != SyntaxKind::PATH_SEGMENT {
        return false;
    }
    let Some(path) = segment.parent() else {
        return false;
    };
    if path.kind() != SyntaxKind::PATH {
        return false;
    }
    // Qualified paths (`a::b`, `::a`) refer to module/type/associated items,
    // never to a local variable.
    let has_qualifier = path
        .children_with_tokens()
        .any(|child| child.kind() == SyntaxKind::COLON2);
    if has_qualifier {
        return false;
    }
    let Some(path_expr) = path.parent() else {
        return false;
    };
    if path_expr.kind() != SyntaxKind::PATH_EXPR {
        return false;
    }
    // Shorthand struct fields (`Shape { width }`) fix the field name in the
    // type's API, so renaming the local would change the field name.
    path_expr
        .parent()
        .is_none_or(|parent| parent.kind() != SyntaxKind::RECORD_EXPR_FIELD)
}

/// State for a single-pass walk collecting tokens and test line counts.
struct WalkState<'a> {
    index: &'a LineIndex<'a>,
    outer_test: Option<SyntaxNode>,
    test_line_count: u32,
    covered: u32,
    /// Stack of `(node, scope)` for `Mode::Structural` consistent local
    /// identifier renaming.
    local_scopes: Vec<(SyntaxNode, LocalScope)>,
    /// Monotonic slot counter shared across nested closures inside a function
    /// so outer locals and closure parameters never collide.
    next_slot: u32,
    /// True when the walk is inside an `IDENT_PAT` node that declares a local
    /// binding.
    in_ident_pat: usize,
    /// Previous non-trivia token kind, to skip member accesses (`.foo`) and
    /// qualified path segments (`a::b`).
    prev_kind: Option<SyntaxKind>,
}

impl WalkState<'_> {
    fn enter_node(&mut self, node: SyntaxNode, ignore_imports: bool, structural: bool) -> bool {
        let skip = ignore_imports && is_import(&node);
        if self.outer_test.is_none() && is_test_item(&node) {
            add_test_lines(
                self.index,
                &node,
                &mut self.test_line_count,
                &mut self.covered,
            );
            if !skip {
                self.outer_test = Some(node.clone());
            }
        }
        if !skip && structural {
            match node.kind() {
                SyntaxKind::FN => {
                    if self.local_scopes.is_empty() {
                        self.next_slot = 0;
                    }
                    self.local_scopes.push((node, LocalScope::default()));
                }
                SyntaxKind::CLOSURE_EXPR => {
                    self.local_scopes.push((node, LocalScope::default()));
                }
                SyntaxKind::IDENT_PAT => {
                    self.in_ident_pat += 1;
                }
                _ => {}
            }
        }
        skip
    }

    fn leave_node(&mut self, node: &SyntaxNode, structural: bool) {
        if self.outer_test.as_ref() == Some(node) {
            self.outer_test = None;
        }
        if structural {
            if node.kind() == SyntaxKind::IDENT_PAT {
                self.in_ident_pat = self.in_ident_pat.saturating_sub(1);
            }
            if self
                .local_scopes
                .last()
                .is_some_and(|(scope_node, _)| scope_node == node)
            {
                self.local_scopes.pop();
            }
        }
    }

    fn local_slot(&mut self, token: &SyntaxToken) -> Option<u32> {
        if token.kind() != SyntaxKind::IDENT || self.local_scopes.is_empty() {
            return None;
        }
        let text = token.text();
        if self.in_ident_pat > 0 {
            if !is_local_binding_pat(token) {
                return None;
            }
            let next_slot = &mut self.next_slot;
            return self
                .local_scopes
                .last_mut()
                .map(|(_, scope)| scope.declare(text, next_slot));
        }
        if matches!(self.prev_kind, Some(SyntaxKind::DOT | SyntaxKind::COLON2))
            || !is_local_var_ref(token)
        {
            return None;
        }
        for (_, scope) in self.local_scopes.iter().rev() {
            if let Some(slot) = scope.lookup(text) {
                return Some(slot);
            }
        }
        None
    }
}

/// The tokens and test line count of the tree below `root`, in one AST walk.
pub fn tokens_and_test_lines(
    root: &SyntaxNode,
    index: &LineIndex<'_>,
    mode: Mode,
    ignore_imports: bool,
    ignore_string_values: bool,
) -> (Vec<Token>, u32) {
    let mut found = Vec::new();
    let mut cursor = index.cursor();
    let structural = mode == Mode::Structural;
    let mut state = WalkState {
        index,
        outer_test: None,
        test_line_count: 0,
        covered: 0,
        local_scopes: Vec::new(),
        next_slot: 0,
        in_ident_pat: 0,
        prev_kind: None,
    };
    let mut walk = root.preorder_with_tokens();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(node)) => {
                if state.enter_node(node, ignore_imports, structural) {
                    walk.skip_subtree();
                }
            }
            WalkEvent::Enter(NodeOrToken::Token(token)) => {
                if !is_space_or_comment(token.kind()) {
                    let local_slot = if structural {
                        state.local_slot(&token)
                    } else {
                        None
                    };
                    state.prev_kind = Some(token.kind());
                    found.push(token_at(
                        &token,
                        &mut cursor,
                        mode,
                        ignore_string_values,
                        local_slot,
                        state.outer_test.is_some(),
                    ));
                }
            }
            WalkEvent::Leave(NodeOrToken::Node(node)) => {
                state.leave_node(&node, structural);
            }
            WalkEvent::Leave(NodeOrToken::Token(_)) => {}
        }
    }
    (found, state.test_line_count)
}

/// Adds the lines of an outermost test item in preorder to the running count.
fn add_test_lines(
    index: &LineIndex<'_>,
    node: &SyntaxNode,
    test_line_count: &mut u32,
    covered: &mut u32,
) {
    let range = node.text_range();
    let first = index.position(range.start()).0.max(*covered + 1);
    let last = index.position(range.end()).0;
    if last >= first {
        *test_line_count += last - first + 1;
        *covered = last;
    }
}

/// The tokens of the tree below `root`.
#[cfg(test)]
pub fn tokens(
    root: &SyntaxNode,
    index: &LineIndex<'_>,
    mode: Mode,
    ignore_imports: bool,
) -> Vec<Token> {
    tokens_and_test_lines(root, index, mode, ignore_imports, false).0
}

/// True for a `use` item or an `extern crate` item.
fn is_import(node: &SyntaxNode) -> bool {
    matches!(node.kind(), SyntaxKind::USE | SyntaxKind::EXTERN_CRATE)
}

/// The token for a non-trivia lexical token. `test` is true inside a test item.
fn token_at(
    token: &SyntaxToken,
    cursor: &mut LineCursor<'_>,
    mode: Mode,
    ignore_string_values: bool,
    local_slot: Option<u32>,
    test: bool,
) -> Token {
    let range = token.text_range();
    let (line, column) = cursor.position(range.start());
    let (end_line, end_column) = cursor.position(range.end());
    Token::new(
        token_hash(
            mode,
            ignore_string_values,
            token.kind(),
            token.text(),
            local_slot,
        ),
        line,
        column,
        end_line,
        end_column,
        test,
    )
}

#[cfg(test)]
mod tests {
    use ra_ap_syntax::AstNode;

    use super::*;
    use crate::parse::{Edition, with_parsed};

    fn hashes(source: &str, mode: Mode, ignore_imports: bool) -> Vec<u64> {
        hashes_with(source, mode, ignore_imports, false)
    }

    fn hashes_with(
        source: &str,
        mode: Mode,
        ignore_imports: bool,
        ignore_string_values: bool,
    ) -> Vec<u64> {
        with_parsed(source, Edition::Edition2024, |file, text| {
            tokens_and_test_lines(
                file.syntax(),
                &LineIndex::new(text),
                mode,
                ignore_imports,
                ignore_string_values,
            )
            .0
            .into_iter()
            .map(|token| token.hash)
            .collect()
        })
        .unwrap_or_default()
    }

    /// The number of test tokens, all tokens and the test lines of `source`.
    fn test_parts(source: &str) -> (usize, usize, u32) {
        with_parsed(source, Edition::Edition2024, |file, text| {
            let index = LineIndex::new(text);
            let (found, lines) =
                tokens_and_test_lines(file.syntax(), &index, Mode::Exact, true, false);
            assert_eq!(lines, test_lines(file.syntax(), &index));
            (
                found.iter().filter(|token| token.is_test()).count(),
                found.len(),
                lines,
            )
        })
        .unwrap_or_default()
    }

    #[test]
    fn only_a_test_attribute_makes_test_tokens() {
        for production in [
            "#[cfg(not(test))]\nfn a() {}\n",
            "#[cfg(any(test, feature = \"x\"))]\nfn a() {}\n",
            "#[cfg(feature = \"x\")]\nfn a() {}\n",
        ] {
            assert_eq!(test_parts(production).0, 0, "{production}");
        }
        for test in [
            "#[cfg(all(test, unix))]\nfn a() {}\n",
            "#[cfg_attr(test, test)]\nfn a() {}\n",
            "#[tokio::test]\nasync fn a() {}\n",
        ] {
            let (tests, all, lines) = test_parts(test);
            assert_eq!((tests, lines), (all, 2), "{test}");
        }
    }

    #[test]
    fn an_inner_test_attribute_makes_each_token_a_test_token() {
        let (tests, all, _) = test_parts("#![cfg(test)]\nfn a() {}\n");
        assert_eq!(tests, all);
    }

    #[test]
    fn two_test_items_on_one_line_count_the_line_once() {
        let source = "fn p() {}\n#[test] fn a() {} #[test] fn b() {}\nfn q() {}\n";
        assert_eq!(test_parts(source).2, 1);
    }

    #[test]
    fn comments_and_whitespace_are_not_tokens() {
        let plain = hashes("fn a() { b(1) }", Mode::Exact, true);
        let spaced = hashes(
            "/// doc\nfn a ( ) {\n  // c\n  b( 1 )\n}",
            Mode::Exact,
            true,
        );
        assert_eq!(plain, spaced);
        assert_eq!(plain.len(), 10);
    }

    #[test]
    fn imports_are_left_out_only_with_the_setting() {
        assert_eq!(hashes("use a::b;", Mode::Exact, true).len(), 0);
        assert_eq!(hashes("extern crate a;", Mode::Exact, true).len(), 0);
        assert_eq!(hashes("use a::b;", Mode::Exact, false).len(), 5);
    }

    #[test]
    fn each_mode_normalizes_its_classes() {
        let a = "fn f(x: i32) -> i32 { let y = x + 1; b(y, \"x\") }";
        let b = "fn f(p: i32) -> i32 { let q = p + 1; b(q, \"x\") }";
        let inconsistent = "fn f(p: i32) -> i32 { let q = q + 1; b(q, \"x\") }";
        let diff_api = "fn f(p: i32) -> i32 { let q = p + 1; c(q, \"x\") }";
        let diff_str = "fn f(x: i32) -> i32 { let y = x + 1; b(y, \"y\") }";

        assert_ne!(hashes(a, Mode::Exact, true), hashes(b, Mode::Exact, true));
        assert_eq!(
            hashes(a, Mode::Structural, true),
            hashes(b, Mode::Structural, true)
        );
        assert_ne!(
            hashes(a, Mode::Structural, true),
            hashes(inconsistent, Mode::Structural, true)
        );
        assert_ne!(
            hashes(a, Mode::Structural, true),
            hashes(diff_api, Mode::Structural, true)
        );
        assert_ne!(
            hashes(a, Mode::Structural, true),
            hashes(diff_str, Mode::Structural, true)
        );
        assert_eq!(
            hashes_with(a, Mode::Exact, true, true),
            hashes_with(diff_str, Mode::Exact, true, true)
        );
        assert_eq!(
            hashes(a, Mode::Loose, true),
            hashes(diff_api, Mode::Loose, true)
        );
        assert_eq!(
            hashes(a, Mode::Loose, true),
            hashes(diff_str, Mode::Loose, true)
        );
    }

    #[test]
    fn keywords_stay_visible_in_loose_mode() {
        let a = "fn a() -> bool { true }";
        let b = "fn a() -> bool { false }";
        assert_ne!(hashes(a, Mode::Loose, true), hashes(b, Mode::Loose, true));
    }

    #[test]
    fn token_is_compact_and_long_token_hash_matches_single_slice() {
        assert_eq!(std::mem::size_of::<Token>(), 24);
        let tok = Token::new(42, 10, 77, 10, 80, true);
        assert_eq!(tok.column(), 77);
        assert!(tok.is_test());
        let barrier = tok.as_barrier(99);
        assert_eq!(barrier.hash, 99);
        assert_eq!(barrier.column(), 77);
        assert!(!barrier.is_test());
        for len in [126, 127, 128, 200] {
            let text = "a".repeat(len);
            let mut expected = Vec::with_capacity(text.len() + 1);
            expected.push(1);
            expected.extend_from_slice(text.as_bytes());
            assert_eq!(
                token_hash(Mode::Exact, false, SyntaxKind::IDENT, &text, None),
                xxh3_64(&expected),
                "len={len}"
            );
        }
    }

    #[test]
    fn test_import_counts_test_lines_when_imports_are_ignored() {
        let source = "fn a() {}\n#[cfg(test)]\nuse foo::bar;\nfn b() {}\n";
        let (tests, _, lines) = test_parts(source);
        assert_eq!(tests, 0);
        assert_eq!(lines, 2);
    }
}
