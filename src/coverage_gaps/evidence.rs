//! The test evidence that the module graph does not have: documentation tests in
//! a form that the graph does not read, and binaries that are their own test.
//!
//! The scan reads text and not a syntax tree, so it can take a name that is no
//! code. Such a name only hides a finding.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ra_ap_syntax::ast::{self, HasAttrs, HasName};
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind};
use rustc_hash::FxHashSet;

use crate::attrs::{applied_bodies, plain_name};
use crate::graph::{Crate, CrateKind, Graph};
use crate::parse::{Edition, with_parsed};
use crate::workspace::Workspace;

/// The evidence of the workspace.
#[derive(Debug, Default)]
pub struct Evidence {
    /// The names in documentation code. An item with the name can run in a
    /// documentation test.
    pub doc_names: FxHashSet<String>,
    /// The names of the functions that a `cfg_attr` can make a test.
    pub maybe_tests: FxHashSet<String>,
    /// The packages and the target kinds whose `main` runs in `cargo test`, because
    /// the manifest turns the harness off.
    test_mains: BTreeSet<(String, CrateKind)>,
}

impl Evidence {
    /// Reads the manifests and the library files.
    pub fn read(graph: &Graph, workspace: &Workspace) -> Self {
        let root = workspace.root.as_std_path();
        let mut evidence = Self::default();
        for member in &workspace.members {
            let manifest = std::fs::read_to_string(root.join(&member.manifest_path));
            let kinds = manifest.map(|text| kinds_without_harness(&text));
            for kind in kinds.unwrap_or_default() {
                evidence.test_mains.insert((member.name.clone(), kind));
            }
        }
        // Each file, and true for a file of a library. rustdoc tests only a library.
        let mut files: BTreeMap<&str, (Edition, bool)> = BTreeMap::new();
        for item in &graph.items {
            let krate = &graph.crates[item.krate];
            let entry = files.entry(graph.item_file(item));
            entry.or_insert((krate.edition, false)).1 |= krate.kind == CrateKind::Lib;
        }
        let mut documented = Vec::new();
        let mut has_doc_macro = false;
        for (path, (edition, in_library)) in files {
            let Ok(text) = std::fs::read_to_string(root.join(path)) else {
                continue;
            };
            conditional_tests(&text, edition, &mut evidence.maybe_tests);
            if in_library {
                has_doc_macro |= source_names(root, path, &text, &mut evidence.doc_names);
                documented.push((text, edition));
            }
        }
        if has_doc_macro {
            for (text, edition) in &documented {
                string_words(text, *edition, &mut evidence.doc_names);
            }
        }
        evidence
    }

    /// True when `cargo test` runs the `main` of a target of this package and kind.
    pub fn runs_main(&self, krate: &Crate) -> bool {
        self.test_mains
            .contains(&(krate.package.clone(), krate.kind))
    }
}

/// The target kinds of a manifest with a target that `cargo test` runs with no
/// harness. `test` is on for a library and a binary, and off for an example and a
/// benchmark.
fn kinds_without_harness(manifest: &str) -> Vec<CrateKind> {
    const KINDS: [(&str, CrateKind, bool); 4] = [
        ("lib", CrateKind::Lib, true),
        ("bin", CrateKind::Bin, true),
        ("example", CrateKind::Example, false),
        ("bench", CrateKind::Bench, false),
    ];
    let document = toml_edit::Document::parse(manifest);
    let has_target = |key: &str, test: bool| {
        let Ok(document) = &document else {
            // cargo reads the manifest, so this parser misses something in it.
            return true;
        };
        let targets = document.get(key).and_then(|item| match item {
            toml_edit::Item::ArrayOfTables(tables) => Some(
                tables
                    .iter()
                    .map(|table| table as &dyn toml_edit::TableLike)
                    .collect::<Vec<_>>(),
            ),
            toml_edit::Item::Value(toml_edit::Value::Array(list)) => Some(
                list.iter()
                    .filter_map(toml_edit::Value::as_inline_table)
                    .map(|table| table as &dyn toml_edit::TableLike)
                    .collect(),
            ),
            item => item.as_table_like().map(|table| vec![table]),
        });
        targets.unwrap_or_default().iter().any(|target| {
            let flag = |name: &str| target.get(name).and_then(toml_edit::Item::as_bool);
            flag("harness") == Some(false) && flag("test").unwrap_or(test)
        })
    };
    KINDS
        .into_iter()
        .filter(|&(key, _, test)| has_target(key, test))
        .map(|(_, kind, _)| kind)
        .collect()
}

/// The names in the documentation code of one source file that the graph leaves
/// out. Returns true when a macro of the file makes documentation from its arguments.
fn source_names(root: &Path, path: &str, text: &str, names: &mut FxHashSet<String>) -> bool {
    let (comments, interrupted) = doc_comments(text);
    let values = doc_values(text);
    // The parts of one text can be on more than one attribute or comment. The fences
    // then do not tell which part is code.
    let split = values.iter().any(|value| has_fence(value));
    if split || interrupted {
        add_names(&comments, names);
    } else {
        markdown_names(&comments, false, names);
    }
    for value in &values {
        add_names(&value.replace("\\n", " "), names);
        if !value.contains("include") {
            continue;
        }
        for include in literals(value) {
            let include = include.trim_start_matches('/');
            let mut folders = Path::new(path).ancestors().skip(1);
            let found = folders
                .find_map(|folder| std::fs::read_to_string(root.join(folder).join(include)).ok());
            match found {
                Some(code) if split => add_names(&code, names),
                Some(markdown) => markdown_names(&markdown, true, names),
                None => {}
            }
        }
    }
    values.iter().any(|value| has_macro_argument(value))
}

fn has_fence(text: &str) -> bool {
    text.contains("```") || text.contains("~~~")
}

/// The text of the documentation comments of a file, one line for each line. The flag
/// is true when another line is between the lines of a code block.
fn doc_comments(text: &str) -> (String, bool) {
    let mut markdown = String::new();
    let mut in_block = false;
    let (mut in_fence, mut interrupted) = (false, false);
    for line in text.lines() {
        let trimmed = line.trim_start();
        let mut content = None;
        if in_block {
            content = Some(trimmed.strip_prefix('*').unwrap_or(line));
        } else if let Some(rest) = ["///", "//!"].iter().find_map(|m| trimmed.strip_prefix(m)) {
            content = Some(rest);
        } else if let Some(rest) = ["/**", "/*!"].iter().find_map(|m| trimmed.strip_prefix(m)) {
            content = Some(rest);
            in_block = true;
        }
        if in_block && line.contains("*/") {
            in_block = false;
        }
        interrupted |= in_fence && content.is_none();
        let content = content.unwrap_or_default();
        in_fence ^= has_fence(content);
        markdown.push_str(content);
        markdown.push('\n');
    }
    (markdown, interrupted)
}

/// Adds the names of the code that rustdoc compiles and
/// [`crate::graph::tokens::rust_code_blocks_at`] leaves out: an indented block,
/// and a block with a word such as `ignore-windows` or `test_harness`. In a text
/// with a rare fence each word counts. With `every_block`, the code of each Rust
/// block counts, because the graph does not read each text of an `include_str!`.
fn markdown_names(markdown: &str, every_block: bool, names: &mut FxHashSet<String>) {
    if has_rare_fence(markdown) {
        add_names(markdown, names);
        return;
    }
    let mut fence: Option<bool> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        match (fence, marker) {
            (None, true) => {
                let info = trimmed.trim_start_matches(['`', '~']);
                fence = Some(is_rare_rust_block(info) || (every_block && is_rust_block(info)));
            }
            (Some(_), true) => fence = None,
            (Some(true), false) => add_names(line, names),
            (Some(false), false) => {}
            (None, false) => {
                if line.starts_with("    ") || line.starts_with('\t') || line.starts_with(" \t") {
                    add_names(line, names);
                }
            }
        }
    }
}

/// True when a line scan cannot tell the start and the end of each block: a block in
/// a quote or on the line of a list marker, a fence of more than three characters,
/// or two kinds of fences.
fn has_rare_fence(markdown: &str) -> bool {
    let mut kinds = [false; 2];
    markdown.lines().any(|line| {
        let trimmed = line.trim_start();
        let content = trimmed
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['>', '-', '*', '+', '.', ')', ' ', '\t']);
        let marker = &trimmed[..trimmed.len() - content.len()];
        kinds[0] |= content.starts_with("```");
        kinds[1] |= content.starts_with("~~~");
        let is_fence = content.starts_with("```") || content.starts_with("~~~");
        let is_code = marker.contains("     ") || marker.contains('\t');
        (!marker.is_empty() && !content.is_empty() && (is_fence || is_code))
            || content.starts_with("````")
            || content.starts_with("~~~~")
            || kinds == [true; 2]
    })
}

/// True when rustdoc reads a block as Rust: each word of its info string is one that
/// rustdoc knows. Another word, such as `sh` or `text`, names another language.
fn is_rust_block(info: &str) -> bool {
    info.split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .all(|word| {
            matches!(word, "should_panic" | "no_run" | "ignore" | "compile_fail")
                || word.starts_with("edition")
                || is_rare_rust_block(word)
        })
}

fn is_rare_rust_block(info: &str) -> bool {
    info.split([',', ' ', '\t']).map(str::trim).any(|word| {
        word.starts_with("ignore-")
            || word.starts_with("standalone")
            || matches!(word, "test_harness" | "rust")
    })
}

fn add_names(code: &str, names: &mut FxHashSet<String>) {
    let words = code.split(|c: char| !is_word_char(c));
    names.extend(
        words
            .filter(|word| !word.is_empty() && !word.starts_with(|c: char| c.is_ascii_digit()))
            .map(str::to_owned),
    );
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The value of each `doc = ..` in the text.
fn doc_values(text: &str) -> Vec<&str> {
    text.match_indices("doc")
        .filter(|&(at, _)| text[..at].trim_end().ends_with(['[', '(', ',', '!']))
        .filter_map(|(at, name)| {
            let value = text[at + name.len()..].trim_start().strip_prefix('=')?;
            Some(first_part(value))
        })
        .collect()
}

/// True when a value has a `$name` of a macro. A dollar sign in a string is text.
fn has_macro_argument(value: &str) -> bool {
    let mut at = 0;
    while let Some(c) = value[at..].chars().next() {
        if c == '$' {
            return true;
        }
        at += string_length(&value[at..]).unwrap_or_else(|| c.len_utf8());
    }
    false
}

/// The content of each string literal in the value of an attribute.
fn literals(value: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(c) = value[at..].chars().next() {
        if let Some(length) = string_length(&value[at..]) {
            let literal = value[at..at + length].trim_start_matches('r');
            found.push(literal.trim_matches('#').trim_matches('"'));
            at += length;
        } else {
            at += c.len_utf8();
        }
    }
    found
}

/// The functions that a `cfg_attr` can make a test, also when it is inside another
/// one. The module graph marks only the attributes of the outer one.
fn conditional_tests(text: &str, edition: Edition, names: &mut FxHashSet<String>) {
    if !text.contains("cfg_attr") {
        return;
    }
    let found = with_parsed(text, edition, |file, _| {
        file.syntax()
            .descendants()
            .filter_map(ast::Fn::cast)
            .filter(|function| function.attrs().any(|attr| can_add_test(&attr)))
            .filter_map(|function| Some(plain_name(&function.name()?)))
            .collect::<Vec<_>>()
    });
    // The graph has a gap for a file that does not parse.
    names.extend(found.unwrap_or_default());
}

/// True for a `cfg_attr` with an attribute that can make a function a test: the name
/// tells it, such as `test`, `tokio::test` or `test_case`.
fn can_add_test(attr: &ast::Attr) -> bool {
    matches!(attr.meta(), Some(ast::Meta::CfgAttrMeta(_)))
        && applied_bodies(attr).iter().any(|body| {
            let name = body.split(['(', '=']).next().unwrap_or_default();
            name.contains("test")
        })
}

/// The words of each string literal in a file. A macro can put each of them in a
/// documentation text.
fn string_words(text: &str, edition: Edition, names: &mut FxHashSet<String>) {
    let found = with_parsed(text, edition, |file, _| {
        file.syntax()
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|token| token.kind() == SyntaxKind::STRING)
            .map(|token| token.text().replace("\\n", " "))
            .collect::<Vec<_>>()
    });
    for literal in found.unwrap_or_default() {
        add_names(&literal, names);
    }
}

/// The text up to the first comma or closing bracket outside each bracket and each
/// string literal.
fn first_part(text: &str) -> &str {
    let mut depth = 0_usize;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        if let Some(length) = string_length(&text[at..]) {
            at += length;
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ',' if depth == 0 => break,
            ')' | ']' | '}' => {
                let Some(outer) = depth.checked_sub(1) else {
                    break;
                };
                depth = outer;
            }
            _ => {}
        }
        at += c.len_utf8();
    }
    &text[..at]
}

/// The length of the string literal at the start of `text`.
fn string_length(text: &str) -> Option<usize> {
    if let Some(raw) = text.strip_prefix('r') {
        let body = raw.trim_start_matches('#');
        let hashes = raw.len() - body.len();
        if let Some(body) = body.strip_prefix('"') {
            let close = format!("\"{}", "#".repeat(hashes));
            let end = body
                .find(&close)
                .map_or(body.len(), |end| end + close.len());
            return Some(hashes + 2 + end);
        }
    }
    let body = text.strip_prefix('"')?;
    let mut escaped = false;
    let end = body.find(|c| {
        let closes = c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        closes
    });
    Some(1 + end.map_or(body.len(), |end| end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documentation_code_outside_plain_fences_gives_names() {
        let names_of = |text: &str| {
            let mut names = FxHashSet::default();
            source_names(Path::new("/nonexistent"), "src/lib.rs", text, &mut names);
            names
        };
        for text in [
            "/// Text.\n///\n///     target();\nfn f() {}",
            "/**\n Text.\n\n     target();\n*/\nfn f() {}",
            "#[doc = \"```\"]\n#[doc = \"target();\"]\n#[doc = \"```\"]\nfn f() {}",
            "#![doc = r#\"a \"b\" target()\"#]",
            "#[cfg_attr(all(), doc = \"x\\n\\n    target()\")]\nfn f() {}",
            "/// ```ignore-windows\n/// target();\n/// ```\nfn f() {}",
            "/// > ```\n/// > target();\n/// > ```\nfn f() {}",
            "/// - ```\n///   target();\n///   ```\nfn f() {}",
            "/// >     target();\nfn f() {}",
            "/// ````\n/// ```\n/// target();\n/// ````\nfn f() {}",
            "#[doc = \"```\"]\n/// target();\n#[doc = \"```\"]\nfn f() {}",
            "/// ```\n// A note.\n/// target();\n/// ```\nfn f() {}",
            "#[doc = concat!(\"    let a = [1];\", \"target()\")]\nfn f() {}",
        ] {
            assert!(names_of(text).contains("target"), "{text}");
        }
        for text in [
            "/// Text about target.\nfn f() {}",
            "/// ```text\n/// target();\n/// ```\nfn f() {}",
            "fn f() {\n    target();\n}",
            "/// - The target.\n/// > A target.\nfn f() {}",
            "#[doc = \"Text.\"]\nfn target() {}",
        ] {
            assert!(!names_of(text).contains("target"), "{text}");
        }
    }

    #[test]
    fn only_rust_code_of_an_included_text_gives_names() {
        let names_of = |markdown: &str| {
            let mut names = FxHashSet::default();
            markdown_names(markdown, true, &mut names);
            names
        };
        assert!(names_of("```should_panic\ntarget();\n```\n").contains("target"));
        assert!(!names_of("```sh\ncargo target\n```\n").contains("target"));
    }

    #[test]
    fn only_a_macro_argument_makes_documentation_from_other_strings() {
        assert!(has_macro_argument("concat!(\"a\", $text)"));
        assert!(!has_macro_argument("\"Costs $5.\""));
    }

    #[test]
    fn a_nested_conditional_attribute_can_make_a_test() {
        let tests_of = |text: &str| {
            let mut names = FxHashSet::default();
            conditional_tests(text, Edition::Edition2024, &mut names);
            names
        };
        for attribute in [
            "cfg_attr(all(), cfg_attr(unix, test))]\n/// Checks `fn parse`.\n#[inline",
            "cfg_attr(feature = \"a, b)\", inline, tokio::test)",
            "cfg_attr(test, test /* smoke */)",
        ] {
            let text =
                format!("#[{attribute}]\n#[must_use]\npub fn target() {{}}\nfn r#gen() {{}}");
            assert_eq!(
                tests_of(&text),
                FxHashSet::from_iter(["target".to_owned()]),
                "{text}"
            );
        }
        for attribute in [
            "cfg_attr(test, allow(dead_code))",
            "cfg_attr(all(), cfg_attr(test, inline))",
            "cfg_attr(all(), doc = \"a test\")",
        ] {
            let text = format!("#[{attribute}]\nfn target() {{}}");
            assert!(tests_of(&text).is_empty(), "{text}");
        }
    }
}
