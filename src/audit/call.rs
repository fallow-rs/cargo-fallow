//! The call at the place of a finding, to tell two calls on one line apart.

use ra_ap_parser::{Edition, LexedStr, SyntaxKind};

/// A call and the expression in front of it, as tokens. A comment, a space and
/// a trailing comma do not count.
#[derive(PartialEq, Eq)]
pub(super) struct Call {
    /// For example `a[0]` in `a[0].unwrap()`.
    pub receiver: String,
    /// For example `.unwrap()`.
    pub text: String,
}

struct Token {
    start: usize,
    end: usize,
    kind: SyntaxKind,
}

/// The tokens of a file, without spaces and comments.
pub(super) struct Tokens(Vec<Token>);

impl Tokens {
    pub fn new(text: &str) -> Self {
        let lexed = LexedStr::new(Edition::CURRENT, text);
        let tokens = (0..lexed.len()).filter_map(|index| {
            let kind = lexed.kind(index);
            let start = lexed.text_start(index);
            let skipped = matches!(
                kind,
                SyntaxKind::WHITESPACE | SyntaxKind::COMMENT | SyntaxKind::EOF
            );
            (!skipped).then(|| Token {
                start,
                end: start + lexed.text(index).len(),
                kind,
            })
        });
        Self(tokens.collect())
    }

    /// The call that starts at the byte `offset` of `text`.
    pub fn call(&self, text: &str, offset: usize) -> Option<Call> {
        let at = self.0.partition_point(|token| token.start < offset);
        self.0.get(at)?;
        Some(Call {
            receiver: self.join(text, self.receiver(text, at), at),
            text: self.join(text, at, self.end(at)),
        })
    }

    fn kind(&self, index: usize) -> Option<SyntaxKind> {
        self.0.get(index).map(|token| token.kind)
    }

    fn join(&self, text: &str, from: usize, to: usize) -> String {
        let mut joined = String::new();
        for index in from..to {
            let trailing = self.kind(index) == Some(SyntaxKind::COMMA)
                && index + 1 < to
                && self.kind(index + 1).is_some_and(closes);
            if !trailing {
                let token = &self.0[index];
                joined.push_str(&text[token.start..token.end]);
                joined.push(' ');
            }
        }
        joined
    }

    /// The index after the first pair of brackets from `at` on, or after the
    /// expression when it has no such pair.
    fn end(&self, at: usize) -> usize {
        let mut depth = 0_usize;
        let mut index = at;
        while let Some(kind) = self.kind(index) {
            let before = index.checked_sub(1).and_then(|index| self.kind(index));
            let macro_call = index > at && before == Some(SyntaxKind::BANG);
            if kind == SyntaxKind::L_ANGLE && before == Some(SyntaxKind::COLON) {
                index = self.type_arguments_end(index);
                continue;
            }
            match kind {
                SyntaxKind::COMMA | SyntaxKind::SEMICOLON if depth == 0 => return index,
                SyntaxKind::L_CURLY if depth == 0 && !macro_call => return index,
                kind if opens(kind) => depth += 1,
                kind if closes(kind) && depth == 0 => return index,
                kind if closes(kind) && depth == 1 => return index + 1,
                kind if closes(kind) => depth -= 1,
                _ => {}
            }
            index += 1;
        }
        index
    }

    /// The index after the type arguments that start at `open`.
    fn type_arguments_end(&self, open: usize) -> usize {
        let mut depth = 0_usize;
        for (index, token) in self.0.iter().enumerate().skip(open) {
            match token.kind {
                SyntaxKind::L_ANGLE => depth += 1,
                // The `>` of `->` closes nothing.
                SyntaxKind::R_ANGLE if self.0[index - 1].kind == SyntaxKind::MINUS => {}
                SyntaxKind::R_ANGLE if depth == 1 => return index + 1,
                SyntaxKind::R_ANGLE => depth -= 1,
                _ => {}
            }
        }
        self.0.len()
    }

    /// The index where the expression in front of `at` starts: names, field
    /// accesses, calls with their type arguments, and indexes.
    fn receiver(&self, text: &str, at: usize) -> usize {
        let mut start = at;
        while let Some(part) = self.part_before(text, start) {
            start = part;
        }
        start
    }

    /// The index of the part of the same expression in front of `next`.
    fn part_before(&self, text: &str, next: usize) -> Option<usize> {
        let last = next.checked_sub(1)?;
        let kind = self.kind(last)?;
        let before = last.checked_sub(1).and_then(|index| self.kind(index));
        let follows = self.kind(next)?;
        let bracket = matches!(follows, SyntaxKind::L_PAREN | SyntaxKind::L_BRACK);
        let joined = bracket
            || matches!(
                follows,
                SyntaxKind::DOT | SyntaxKind::COLON | SyntaxKind::QUESTION | SyntaxKind::BANG
            );
        match kind {
            // Two dots are a range.
            SyntaxKind::DOT if before != Some(kind) && follows != kind => Some(last),
            // The lexer gives `::` as two tokens.
            SyntaxKind::COLON if before == Some(kind) => Some(last - 1),
            SyntaxKind::QUESTION if joined => Some(last),
            SyntaxKind::BANG if bracket => Some(last),
            SyntaxKind::R_PAREN | SyntaxKind::R_BRACK if joined => {
                self.opening(last, closes, opens)
            }
            SyntaxKind::R_ANGLE if joined => self.opening(
                last,
                |kind| kind == SyntaxKind::R_ANGLE,
                |kind| kind == SyntaxKind::L_ANGLE,
            ),
            _ if joined && self.is_name(text, last) => Some(last),
            // A path that starts with type arguments, for example in
            // `parse::<u8>`.
            _ if follows == SyntaxKind::L_ANGLE && kind == SyntaxKind::IDENT => Some(last),
            _ => None,
        }
    }

    /// True for a name or a literal, and false for a keyword such as `return`.
    fn is_name(&self, text: &str, index: usize) -> bool {
        let token = &self.0[index];
        token.kind == SyntaxKind::IDENT
            || token.kind.is_literal()
            || matches!(
                &text[token.start..token.end],
                "self" | "Self" | "super" | "crate" | "await"
            )
    }

    /// The index of the bracket that opens the pair that `last` closes.
    fn opening(
        &self,
        last: usize,
        closes: impl Fn(SyntaxKind) -> bool,
        opens: impl Fn(SyntaxKind) -> bool,
    ) -> Option<usize> {
        let mut depth = 0_usize;
        for index in (0..=last).rev() {
            let kind = self.0[index].kind;
            if closes(kind) {
                depth += 1;
            } else if opens(kind) {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
        }
        None
    }
}

const fn opens(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::L_PAREN | SyntaxKind::L_BRACK | SyntaxKind::L_CURLY
    )
}

const fn closes(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::R_PAREN | SyntaxKind::R_BRACK | SyntaxKind::R_CURLY
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The receiver and the call at the last `needle` of the text.
    fn parts(text: &str, needle: &str) -> Option<(String, String)> {
        let call = Tokens::new(text).call(text, text.rfind(needle)?)?;
        let plain = |text: &str| text.replace(' ', "");
        Some((plain(&call.receiver), plain(&call.text)))
    }

    #[test]
    fn a_call_and_its_receiver_end_at_their_own_brackets() {
        for (text, needle, receiver, call) in [
            (
                "return b[0] /* x */ .unwrap() + 1",
                ".unwrap",
                "b[0]",
                ".unwrap()",
            ),
            (
                "S { f: 1 + a.parse::<Vec<u8>>()?.unwrap(/* x */) }",
                ".unwrap",
                "a.parse::<Vec<u8>>()?",
                ".unwrap()",
            ),
            (
                "a.f(r#\"\"}]\"#), std::b(']').f(r#\"\",\"#,\n)",
                ".f",
                "std::b(']')",
                ".f(r#\"\",\"#)",
            ),
            ("g(&'a str, 0..vec![1].len())", ".len", "vec![1]", ".len()"),
            ("[a.parse, b.parse::<u8>()]", ".parse,", "a", ".parse"),
            (
                "[a.await.f::<A, B<C>>(1), 2]",
                ".f",
                "a.await",
                ".f::<A,B<C>>(1)",
            ),
            ("return env!(\"A\")", "env!", "", "env!(\"A\")"),
        ] {
            let expected = Some((receiver.to_owned(), call.to_owned()));
            assert_eq!(parts(text, needle), expected, "{text}");
        }
    }
}
