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
//! Each token becomes a hash of its class and, unless the mode blinds the
//! class, its text. `strict` and `mild` keep every text. `weak` blinds string
//! and character literals. `semantic` also blinds names, lifetimes and numbers.
//! Keywords and punctuation are never blinded.

use ra_ap_syntax::{NodeOrToken, SyntaxKind, SyntaxNode, SyntaxToken, WalkEvent};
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

const fn blinds(mode: Mode, class: Class) -> bool {
    matches!(
        (mode, class),
        (Mode::Weak, Class::Text) | (Mode::Semantic, Class::Name | Class::Text | Class::Number)
    )
}

/// The hash of one token in `mode`.
fn token_hash(mode: Mode, kind: SyntaxKind, text: &str) -> u64 {
    let class = class(kind);
    let tag: u8 = match class {
        Class::Name => 1,
        Class::Text => 2,
        Class::Number => 3,
        Class::Other => 4,
    };
    if blinds(mode, class) {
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

/// State for a single-pass walk collecting tokens and test line counts.
struct WalkState<'a> {
    index: &'a LineIndex<'a>,
    outer_test: Option<SyntaxNode>,
    test_line_count: u32,
    covered: u32,
}

impl WalkState<'_> {
    fn enter_node(&mut self, node: SyntaxNode, ignore_imports: bool) -> bool {
        let skip = ignore_imports && is_import(&node);
        if self.outer_test.is_none() && is_test_item(&node) {
            add_test_lines(
                self.index,
                &node,
                &mut self.test_line_count,
                &mut self.covered,
            );
            if !skip {
                self.outer_test = Some(node);
            }
        }
        skip
    }
}

/// The tokens and test line count of the tree below `root`, in one AST walk.
pub fn tokens_and_test_lines(
    root: &SyntaxNode,
    index: &LineIndex<'_>,
    mode: Mode,
    ignore_imports: bool,
) -> (Vec<Token>, u32) {
    let mut found = Vec::new();
    let mut cursor = index.cursor();
    let mut state = WalkState {
        index,
        outer_test: None,
        test_line_count: 0,
        covered: 0,
    };
    let mut walk = root.preorder_with_tokens();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(node)) => {
                if state.enter_node(node, ignore_imports) {
                    walk.skip_subtree();
                }
            }
            WalkEvent::Enter(NodeOrToken::Token(token)) => {
                found.extend(token_at(
                    &token,
                    &mut cursor,
                    mode,
                    state.outer_test.is_some(),
                ));
            }
            WalkEvent::Leave(NodeOrToken::Node(node)) => {
                if state.outer_test.as_ref() == Some(&node) {
                    state.outer_test = None;
                }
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
    tokens_and_test_lines(root, index, mode, ignore_imports).0
}

/// True for a `use` item or an `extern crate` item.
fn is_import(node: &SyntaxNode) -> bool {
    matches!(node.kind(), SyntaxKind::USE | SyntaxKind::EXTERN_CRATE)
}

/// The token for a lexical token, or `None` for a space or a comment. `test`
/// is true inside a test item.
fn token_at(
    token: &SyntaxToken,
    cursor: &mut LineCursor<'_>,
    mode: Mode,
    test: bool,
) -> Option<Token> {
    if is_space_or_comment(token.kind()) {
        return None;
    }
    let range = token.text_range();
    let (line, column) = cursor.position(range.start());
    let (end_line, end_column) = cursor.position(range.end());
    Some(Token::new(
        token_hash(mode, token.kind(), token.text()),
        line,
        column,
        end_line,
        end_column,
        test,
    ))
}

#[cfg(test)]
mod tests {
    use ra_ap_syntax::AstNode;

    use super::*;
    use crate::parse::{Edition, with_parsed};

    fn hashes(source: &str, mode: Mode, ignore_imports: bool) -> Vec<u64> {
        with_parsed(source, Edition::Edition2024, |file, text| {
            tokens(file.syntax(), &LineIndex::new(text), mode, ignore_imports)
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
            let (found, lines) = tokens_and_test_lines(file.syntax(), &index, Mode::Mild, true);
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
        let plain = hashes("fn a() { b(1) }", Mode::Mild, true);
        let spaced = hashes("/// doc\nfn a ( ) {\n  // c\n  b( 1 )\n}", Mode::Mild, true);
        assert_eq!(plain, spaced);
        assert_eq!(plain.len(), 10);
    }

    #[test]
    fn imports_are_left_out_only_with_the_setting() {
        assert_eq!(hashes("use a::b;", Mode::Mild, true).len(), 0);
        assert_eq!(hashes("extern crate a;", Mode::Mild, true).len(), 0);
        assert_eq!(hashes("use a::b;", Mode::Mild, false).len(), 5);
    }

    #[test]
    fn each_mode_blinds_its_classes() {
        let a = "fn a() { b(\"x\", 1) }";
        let b = "fn c() { d(\"y\", 2) }";
        assert_ne!(hashes(a, Mode::Mild, true), hashes(b, Mode::Mild, true));
        assert_ne!(hashes(a, Mode::Weak, true), hashes(b, Mode::Weak, true));
        assert_eq!(
            hashes(a, Mode::Semantic, true),
            hashes(b, Mode::Semantic, true)
        );
        let c = "fn a() { b(\"y\", 1) }";
        assert_eq!(hashes(a, Mode::Weak, true), hashes(c, Mode::Weak, true));
        assert_ne!(hashes(a, Mode::Strict, true), hashes(c, Mode::Strict, true));
    }

    #[test]
    fn keywords_stay_visible_in_semantic_mode() {
        let a = "fn a() -> bool { true }";
        let b = "fn a() -> bool { false }";
        assert_ne!(
            hashes(a, Mode::Semantic, true),
            hashes(b, Mode::Semantic, true)
        );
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
                token_hash(Mode::Mild, SyntaxKind::IDENT, &text),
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
