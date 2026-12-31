//! `hardcoded-secret`: a credential in a string literal.
//!
//! A provider token has a fixed prefix, a fixed alphabet and a fixed length,
//! so the literal alone proves its kind. A random text under a secret name is
//! a candidate only. A report never shows the text.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxToken};
use rustc_hash::FxHashMap;

use crate::attrs::plain_name;
use crate::security::Rule;
use crate::security::names::{Rank, rank, words};
use crate::security::scan::{Candidate, DigestUse, Scan};
use crate::security::value::Text;

/// The format of one provider token: the text after `prefix` has at least
/// `min` and at most `max` characters of `alphabet`.
struct Provider {
    name: &'static str,
    prefix: &'static str,
    alphabet: fn(char) -> bool,
    min: usize,
    max: usize,
    /// True when the provider gives the token to applications that a person
    /// can read, so the token alone gives no access.
    public: bool,
}

const fn base62(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

const fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

const fn upper32(c: char) -> bool {
    matches!(c, 'A'..='Z' | '2'..='7')
}

const fn path(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-')
}

const fn dotted(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// One provider row.
const fn provider(
    name: &'static str,
    prefix: &'static str,
    alphabet: fn(char) -> bool,
    min: usize,
    max: usize,
) -> Provider {
    Provider {
        name,
        prefix,
        alphabet,
        min,
        max,
        public: false,
    }
}

/// A row for a token that a public client contains by design.
const fn public_provider(
    name: &'static str,
    prefix: &'static str,
    alphabet: fn(char) -> bool,
    length: usize,
) -> Provider {
    Provider {
        public: true,
        ..provider(name, prefix, alphabet, length, length)
    }
}

const PROVIDERS: [Provider; 24] = [
    provider("AWS access key", "AKIA", upper32, 16, 16),
    provider("AWS access key", "ASIA", upper32, 16, 16),
    provider("GitHub token", "ghp_", base62, 36, 36),
    provider("GitHub token", "gho_", base62, 36, 36),
    provider("GitHub token", "ghu_", base62, 36, 36),
    provider("GitHub token", "ghs_", base62, 36, 36),
    provider("GitHub token", "ghr_", base62, 36, 76),
    provider("GitHub token", "github_pat_", word, 82, 82),
    provider("GitLab token", "glpat-", word, 20, 60),
    public_provider("Google API key", "AIza", word, 35),
    public_provider("Google OAuth client secret", "GOCSPX-", word, 28),
    provider("Slack token", "xoxb-", word, 40, 90),
    provider("Slack token", "xoxp-", word, 40, 90),
    provider(
        "Slack webhook",
        "https://hooks.slack.com/services/T",
        path,
        40,
        60,
    ),
    provider(
        "Discord webhook",
        "https://discord.com/api/webhooks/",
        path,
        80,
        100,
    ),
    provider(
        "Discord webhook",
        "https://discordapp.com/api/webhooks/",
        path,
        80,
        100,
    ),
    provider("Stripe live key", "sk_live_", base62, 24, 120),
    provider("Stripe live key", "rk_live_", base62, 24, 120),
    provider("SendGrid key", "SG.", dotted, 66, 66),
    provider("npm token", "npm_", base62, 36, 36),
    provider("PyPI token", "pypi-AgEIcHlwaS5vcmc", word, 50, 300),
    provider("crates.io token", "cio", base62, 32, 32),
    provider("Hugging Face token", "hf_", base62, 34, 34),
    provider("Anthropic key", "sk-ant-api03-", word, 80, 110),
];

/// Checks one string literal.
pub fn literal(scan: &mut Scan<'_>, token: &SyntaxToken, text: &Text) {
    let found = if let Some(provider) = provider_token(&text.text) {
        let kind = provider.name;
        Some((
            !provider.public && !is_sample(token),
            kind.to_owned(),
            format!("The code contains a {kind}."),
        ))
    } else if has_private_key(&text.text) {
        let kind = "private key";
        Some((
            !is_sample(token),
            kind.to_owned(),
            format!("The code contains a {kind}."),
        ))
    } else if is_random(&text.text) {
        target_name(token).map(|name| {
            let message = format!("`{name}` has a fixed value that looks like a credential.");
            (false, name, message)
        })
    } else {
        None
    };
    if let Some((high, subject, message)) = found {
        scan.found.push(Candidate {
            rule: Rule::HardcodedSecret,
            high,
            at: text.at,
            subject,
            message,
            origin: None,
            digest: DigestUse::default(),
            library: None,
        });
    }
}

/// The provider whose token the text contains.
fn provider_token(text: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|provider| {
        text.match_indices(provider.prefix).any(|(at, _)| {
            let starts = !text[..at].ends_with(word);
            let rest = &text[at + provider.prefix.len()..];
            let body: &str = rest
                .find(|c| !(provider.alphabet)(c))
                .map_or(rest, |end| &rest[..end]);
            // A longer word is not a token of this provider.
            let ends = !rest[body.len()..].starts_with(word);
            starts
                && ends
                && (provider.min..=provider.max).contains(&body.len())
                && !is_placeholder(body)
        })
    })
}

/// True for a text that a person wrote to show the format.
fn is_placeholder(body: &str) -> bool {
    const WORDS: [&str; 10] = [
        "example",
        "xxxx",
        "your",
        "placeholder",
        "fake",
        "dummy",
        "sample",
        "redacted",
        "changeme",
        "0000",
    ];
    let lower = body.to_ascii_lowercase();
    WORDS.iter().any(|word| lower.contains(word)) || has_run(&lower) || entropy(body) < 3.0
}

/// True when the text has six characters in a row that follow each other in
/// the alphabet or in the digits, or that are the same.
fn has_run(text: &str) -> bool {
    let mut run = (1, 1);
    let bytes = text.as_bytes();
    for pair in bytes.windows(2) {
        run.0 = if pair[1] == pair[0].wrapping_add(1) {
            run.0 + 1
        } else {
            1
        };
        run.1 = if pair[1] == pair[0] { run.1 + 1 } else { 1 };
        if run.0 >= 6 || run.1 >= 6 {
            return true;
        }
    }
    false
}

/// True for a PEM private key with its body.
fn has_private_key(text: &str) -> bool {
    let Some((head, rest)) = text.split_once("PRIVATE KEY-----") else {
        return false;
    };
    let body: String = rest
        .split("-----END")
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    head.contains("-----BEGIN ")
        && body.len() >= 64
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
        && !is_placeholder(&body[..64])
}

/// True for a text with the shape of a generated credential.
fn is_random(text: &str) -> bool {
    let digits = text.chars().filter(char::is_ascii_digit).count();
    let letters = text.chars().filter(char::is_ascii_alphabetic).count();
    (16..=128).contains(&text.len())
        && digits >= 2
        && letters >= 4
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-'))
        && entropy(text) >= 3.5
        && !is_placeholder(text)
}

/// The Shannon entropy in bits for each character.
fn entropy(text: &str) -> f64 {
    let mut counts: FxHashMap<char, u32> = FxHashMap::default();
    for c in text.chars() {
        *counts.entry(c).or_default() += 1;
    }
    let total = f64::from(counts.values().sum::<u32>().max(1));
    counts
        .values()
        .map(|&count| {
            let share = f64::from(count) / total;
            -share * share.log2()
        })
        .sum()
}

/// True when a name around the literal says that the value is a sample.
fn is_sample(token: &SyntaxToken) -> bool {
    let function = token
        .parent_ancestors()
        .find_map(ast::Fn::cast)
        .and_then(|function| function.name())
        .map(|name| plain_name(&name));
    [owner_name(token), function]
        .into_iter()
        .flatten()
        .any(|name| is_sample_name(&name))
}

/// True for a path or a name of test data.
pub fn is_sample_name(name: &str) -> bool {
    words(name).iter().any(|word| {
        matches!(
            word.as_str(),
            "test"
                | "tests"
                | "testing"
                | "dev"
                | "example"
                | "examples"
                | "dummy"
                | "sample"
                | "samples"
                | "mock"
                | "demo"
                | "fake"
                | "insecure"
                | "snakeoil"
                | "selftest"
                | "fixture"
                | "fixtures"
                | "lab"
                | "valid"
                | "invalid"
                | "revoked"
                | "expired"
        )
    })
}

/// The secret name that gets the literal.
fn target_name(token: &SyntaxToken) -> Option<String> {
    owner_name(token).filter(|name| rank(name) == Rank::Secret)
}

/// The variable, the constant or the field that gets the literal.
fn owner_name(token: &SyntaxToken) -> Option<String> {
    let literal = token.parent()?;
    let owner = literal
        .ancestors()
        .skip(1)
        .find(|node| !matches!(ast::Expr::cast(node.clone()), Some(ast::Expr::RefExpr(_))))?;
    let name = if let Some(item) = ast::Const::cast(owner.clone()) {
        plain_name(&item.name()?)
    } else if let Some(item) = ast::Static::cast(owner.clone()) {
        plain_name(&item.name()?)
    } else if let Some(field) = ast::RecordExprField::cast(owner.clone()) {
        field.field_name()?.text().to_string()
    } else {
        match ast::LetStmt::cast(owner)?.pat()? {
            ast::Pat::IdentPat(ident) => plain_name(&ident.name()?),
            _ => return None,
        }
    };
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts keep the text of this file free of a token.
    fn token(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }

    #[test]
    fn a_token_needs_its_prefix_its_length_and_random_text() {
        let found = |text: &str| provider_token(text).map(|provider| provider.name);
        let body = "k3JdP0sWqZ7bNfTxY1mCgVh5RuLa9eOi2BtK";
        assert_eq!(found(&token("ghp_", body)), Some("GitHub token"));
        assert_eq!(
            found(&format!("Bearer {}", token("ghp_", body))),
            Some("GitHub token")
        );
        for text in [
            token("ghp_", &body[1..]),
            token("xghp_", body),
            token("ghp_", &format!("{body}a")),
            token("ghp_", &"x".repeat(36)),
            token("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"),
            "ghp_[A-Za-z0-9]{36}".to_owned(),
        ] {
            assert_eq!(found(&text), None, "{text}");
        }
    }

    #[test]
    fn a_private_key_needs_a_body() {
        let line = "MC4CAQAwBQYDK2VwBCIEIJ7Kq0vXr3bTgYw2Nn8sLhPzD5mFa1uRcEo6Ij4Hk9Wv";
        let (begin, end) = ("-----BEGIN PRIVATE", "-----END PRIVATE KEY-----");
        assert!(has_private_key(&format!("{begin} KEY-----\n{line}\n{end}")));
        assert!(!has_private_key(&format!("{begin} KEY-----\n{end}")));
        assert!(!has_private_key(&format!("{begin} KEY-----")));
    }
}
