//! The text around the place of a finding, to tell two calls on one line apart.

/// A source line with the place of a finding in it.
pub(super) struct Line {
    /// The characters without the indent and the space at the end.
    text: Vec<char>,
    /// The index of the character at the column.
    at: usize,
    /// The part of the expression in front of the column, for example `a[0]`
    /// in `a[0].unwrap()`.
    receiver: usize,
    /// The index after the call.
    end: usize,
}

impl PartialEq for Line {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.text == other.text
    }
}

impl Line {
    /// Reads `line`. The finding is at the character `column`, from 0. Nothing
    /// comes back for an empty line.
    pub fn new(line: &str, column: usize) -> Option<Self> {
        let indent = line.chars().take_while(|ch| ch.is_whitespace()).count();
        let text: Vec<char> = line.trim().chars().collect();
        if text.is_empty() {
            return None;
        }
        let at = column.saturating_sub(indent).min(text.len());
        let code = without_literals(&text);
        Some(Self {
            receiver: receiver(&code, at),
            end: call_end(&code, at),
            text,
            at,
        })
    }

    /// How much the two places have in common: the same call, then the same
    /// receiver, then the number of equal characters next to the column.
    pub fn likeness(&self, other: &Self) -> (bool, bool, usize) {
        let equal = |(a, b): &(&char, &char)| a == b;
        let after = self.text[self.at..].iter().zip(&other.text[other.at..]);
        let before = self.text[..self.at].iter().rev();
        let before = before.zip(other.text[..other.at].iter().rev());
        (
            self.text[self.at..self.end] == other.text[other.at..other.end],
            self.text[self.receiver..self.at] == other.text[other.receiver..other.at],
            after.take_while(equal).count() + before.take_while(equal).count(),
        )
    }
}

/// The text with `_` for each character of a string or a character literal, so
/// that a bracket in a literal does not count.
fn without_literals(text: &[char]) -> Vec<char> {
    let mut code = text.to_vec();
    let mut index = 0;
    while index < text.len() {
        let end = match text[index] {
            '"' => literal_end(text, index),
            // A lifetime has no quote at its end.
            '\'' if text.get(index + 1) == Some(&'\\') || text.get(index + 2) == Some(&'\'') => {
                literal_end(text, index)
            }
            _ => {
                index += 1;
                continue;
            }
        };
        code[index..end].fill('_');
        index = end;
    }
    code
}

/// The index after the literal that starts at `start`.
fn literal_end(text: &[char], start: usize) -> usize {
    let mut index = start + 1;
    while index < text.len() && text[index] != text[start] {
        index += if text[index] == '\\' { 2 } else { 1 };
    }
    (index + 1).min(text.len())
}

/// The index after the first pair of brackets from `at` on. A bracket that
/// closes an outer pair ends the call too.
fn call_end(code: &[char], at: usize) -> usize {
    let mut depth = 0_usize;
    for (index, ch) in code.iter().enumerate().skip(at) {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return index,
            ')' | ']' | '}' if depth == 1 => return index + 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    code.len()
}

/// The index where the expression in front of `at` starts: names, field
/// accesses, calls with their type arguments, and indexes.
fn receiver(code: &[char], at: usize) -> usize {
    let mut start = at;
    while let Some(last) = start.checked_sub(1) {
        let next = code.get(start);
        start = match code[last] {
            ')' | ']' => opening(code, last, &[')', ']'], &['(', '[']),
            '>' if next == Some(&'(') => opening(code, last, &['>'], &['<']),
            // The `!` of a macro call.
            '!' if matches!(next, Some('(' | '[')) => last,
            '_' | '.' | ':' | '?' => last,
            ch if ch.is_alphanumeric() => last,
            _ => return start,
        };
    }
    start
}

/// The index of the bracket that opens the pair that `last` closes, or 0.
fn opening(code: &[char], last: usize, close: &[char], open: &[char]) -> usize {
    let mut depth = 0_usize;
    for index in (0..=last).rev() {
        if close.contains(&code[index]) {
            depth += 1;
        } else if open.contains(&code[index]) {
            depth -= 1;
            if depth == 0 {
                return index;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The receiver and the call at the last `needle` of the line.
    fn parts(line: &str, needle: &str) -> Option<(String, String)> {
        let column = line[..line.rfind(needle)?].chars().count();
        let line = Line::new(line, column)?;
        let text = |from: usize, to: usize| line.text[from..to].iter().collect();
        Some((text(line.receiver, line.at), text(line.at, line.end)))
    }

    #[test]
    fn a_call_and_its_receiver_end_at_their_own_brackets() {
        for (line, needle, receiver, call) in [
            ("  x + b[0].unwrap() + 1", ".unwrap", "b[0]", ".unwrap()"),
            (
                "(1 + a.parse::<Vec<u8>>().unwrap())",
                ".unwrap",
                "a.parse::<Vec<u8>>()",
                ".unwrap()",
            ),
            (
                r#"[é.has("])"), b.has("] \")", ')')]"#,
                ".has",
                "b",
                r#".has("] \")", ')')"#,
            ),
            (
                "f(&'a str, vec![1](2).len())",
                ".len",
                "vec![1](2)",
                ".len()",
            ),
            ("(old_name)", "old_name", "", "old_name"),
        ] {
            let expected = Some((receiver.to_owned(), call.to_owned()));
            assert_eq!(parts(line, needle), expected, "{line}");
        }
    }
}
