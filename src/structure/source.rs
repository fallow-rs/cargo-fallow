//! The source files of the workspace for the size, complexity and duplication
//! checks.
//!
//! The walk in [`crate::modules`] starts at the root file of each target and
//! follows the `mod` declarations. Each file is parsed once, through the
//! bounded parse, and gives plain data: its line count, its functions and, for
//! the duplication check, its normalized tokens.

use std::fs;
use std::path::Path;

use ra_ap_syntax::ast::{self, HasModuleItem, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, TextSize};
use serde::Serialize;

use crate::attrs::{AttrClass, attributes_of, plain_name};
use crate::macro_modules;
use crate::modules::{ModuleDecl, SkippedFile, TargetRoot, Visit, walk};
use crate::parse::{Edition, ParseOutcome, with_parsed};
use crate::source_set::Failure;
use crate::structure::complexity::{Function, functions};
use crate::structure::config::Mode;
use crate::structure::dupes::tokens::{Token, is_test_item, test_lines, tokens};
use crate::workspace::Workspace;
use crate::workspace::parse_edition;

/// What a load computes for each file.
#[derive(Debug, Clone, Copy, Default)]
pub struct Needs {
    /// The functions with their size and complexity.
    pub functions: bool,
    /// The token stream for the duplication check, with this mode and the
    /// import setting.
    pub tokens: Option<(Mode, bool)>,
}

/// One source file.
#[derive(Debug, Clone)]
pub struct File {
    /// The path relative to the workspace root, with `/` separators.
    pub path: String,
    /// The line count, the same as `wc -l` plus a last line without a newline.
    pub lines: u32,
    /// True when the first lines hold a generator header or an `@generated`
    /// comment. The size, complexity and duplication checks skip such a file.
    pub skip_metrics: bool,
    /// True when the file exists only in a test build: a file of a test
    /// target, or a file below a `#[cfg(test)]` module declaration.
    pub test_only: bool,
    /// The lines of the test items in the file, when the load asked for the
    /// tokens.
    pub test_lines: u32,
    /// The functions, when the load asked for them.
    pub functions: Vec<Function>,
    /// The tokens, when the load asked for them.
    pub tokens: Vec<Token>,
}

/// The source files of the workspace.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// The files, sorted by path.
    pub files: Vec<File>,
    /// The files that a declaration reached, but that did not parse.
    pub skipped: Vec<SkippedFile>,
}

/// The lightweight facts of one source file for the source walk.
#[derive(Debug, Clone)]
pub struct SourceFacts {
    /// The lines of the test items in the file, when the load asked for tokens.
    pub test_lines: u32,
    /// True when the file has an inner `#![cfg(test)]` attribute.
    pub test_item: bool,
    /// The `mod name;` declarations of the file, including macro token calls.
    pub modules: Vec<ModuleDecl>,
    /// The folders declared by `automod::dir!` calls.
    pub module_folders: Vec<ModuleDecl>,
}

/// The per-file functions and tokens of the source walk.
#[derive(Debug, Clone, Default)]
pub struct Heavy {
    /// The functions, when the load asked for them.
    pub functions: Vec<Function>,
    /// The tokens, when the load asked for them.
    pub tokens: Vec<Token>,
}

/// Extracts the source walk facts and heavy metrics from one parsed tree.
pub fn source_facts_of(
    file: &ast::SourceFile,
    text: &str,
    edition: Edition,
    needs: Needs,
    skip_metrics: bool,
) -> (SourceFacts, Heavy) {
    let index = LineIndex::new(text);
    let functions = if needs.functions && !skip_metrics {
        functions(file.syntax(), &index)
    } else {
        Vec::new()
    };
    let (tokens, test_lines) =
        needs
            .tokens
            .filter(|_| !skip_metrics)
            .map_or_default(|(mode, ignore_imports)| {
                (
                    tokens(file.syntax(), &index, mode, ignore_imports),
                    test_lines(file.syntax(), &index),
                )
            });
    let test_item = is_test_item(file.syntax());
    let (modules, module_folders) = declarations(file, edition);
    (
        SourceFacts {
            test_lines,
            test_item,
            modules,
            module_folders,
        },
        Heavy { functions, tokens },
    )
}

/// The data of one source file returned by a [`Files`] reader.
pub struct SourceFileData {
    /// The line count of the file.
    pub lines: u32,
    /// True when the file has a generator header or an `@generated` marker.
    pub generated: bool,
    /// The lightweight source walk facts.
    pub facts: SourceFacts,
    /// The functions and tokens, when requested and still available.
    pub heavy: Option<Heavy>,
}

/// Supplies source facts for one `(path, edition)` key during [`load_from`].
/// The third argument is true when the caller wants functions or tokens.
pub type Files<'a> = dyn Fn(&str, Edition, bool) -> Result<SourceFileData, Failure> + Sync + 'a;

/// Walks the module tree of each target of each member by reading files directly.
pub fn load(workspace: &Workspace, needs: Needs) -> Loaded {
    let root = workspace.root.as_std_path();
    load_from(workspace, needs, &|path, edition, _| {
        read_direct(root, path, edition, needs)
    })
}

/// Walks the module tree of each target of each member using `files` to load
/// each file.
pub fn load_from(workspace: &Workspace, needs: Needs, files: &Files<'_>) -> Loaded {
    let root = workspace.root.as_std_path();
    let roots: Vec<TargetRoot> = workspace
        .members
        .iter()
        .flat_map(|member| &member.targets)
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: parse_edition(&target.edition),
            test_only: target.kind.iter().any(|kind| kind == "test"),
        })
        .collect();
    // The walk visits test code last, so a file that a test target and
    // another target both reach does not count as test code.
    let walked = walk(root, &roots, |visit| load_file(root, visit, needs, files));
    Loaded {
        files: walked.files,
        skipped: walked.skipped,
    }
}

fn read_direct(
    root: &Path,
    path: &str,
    edition: Edition,
    needs: Needs,
) -> Result<SourceFileData, Failure> {
    let source =
        fs::read_to_string(root.join(path)).map_err(|err| Failure::Read(err.to_string()))?;
    let lines = count_lines(&source);
    let generated = is_generated(&source) || has_generated_marker(&source);
    let (facts, heavy) = with_parsed(&source, edition, |file, text| {
        source_facts_of(file, text, edition, needs, generated)
    })
    .map_err(Failure::Parse)?;
    Ok(SourceFileData {
        lines,
        generated,
        facts,
        heavy: Some(heavy),
    })
}

fn format_failure(failure: Failure) -> String {
    match failure {
        Failure::Read(err) => format!("cannot read the file: {err}"),
        Failure::Parse(outcome) => parse_reason(outcome),
    }
}

fn load_file(
    root: &Path,
    visit: &Visit,
    needs: Needs,
    files: &Files<'_>,
) -> Result<(File, Vec<ModuleDecl>), String> {
    let (path, edition) = (visit.path.as_str(), visit.edition);
    let want_heavy = needs.functions || needs.tokens.is_some();
    let mut loaded = files(path, edition, want_heavy).map_err(format_failure)?;
    if want_heavy && loaded.heavy.is_none() {
        loaded = read_direct(root, path, edition, needs).map_err(format_failure)?;
    }
    let heavy = loaded.heavy.unwrap_or_default();
    // An inner `#![cfg(test)]` makes the whole file test code.
    let test_only = visit.test_only || loaded.facts.test_item;
    let mut modules = loaded.facts.modules;
    for folder in &loaded.facts.module_folders {
        modules.extend(macro_modules::folder_files(root, visit, folder));
    }
    if test_only {
        for decl in &mut modules {
            decl.test_only = true;
        }
    }
    Ok((
        File {
            path: path.to_owned(),
            lines: loaded.lines,
            skip_metrics: loaded.generated,
            test_only,
            functions: heavy.functions,
            tokens: heavy.tokens,
            test_lines: loaded.facts.test_lines,
        },
        modules,
    ))
}

/// The reason text of a skipped file for a parse outcome.
pub fn parse_reason(outcome: ParseOutcome) -> String {
    match outcome {
        ParseOutcome::TooDeep => "the file nests too deep for the parser".to_owned(),
        ParseOutcome::Panicked => "the parser stopped on the file".to_owned(),
        ParseOutcome::Failed { error_count } => format!(
            "the file does not parse ({error_count} {})",
            if error_count == 1 { "error" } else { "errors" }
        ),
        ParseOutcome::Parsed => "the file parsed".to_owned(),
    }
}

/// A file that a check skips, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct Skipped {
    /// The path relative to the workspace root.
    pub path: String,
    /// The reason.
    pub reason: String,
}

impl Loaded {
    /// The files that the walk reached but could not use.
    pub fn skipped_files(&self) -> Vec<Skipped> {
        let mut skipped: Vec<Skipped> = self
            .skipped
            .iter()
            .map(|file| Skipped {
                path: file.path.clone(),
                reason: file.reason.clone(),
            })
            .collect();
        skipped.sort();
        skipped
    }
}

/// True for whitespace and for each kind of comment, also doc comments. The
/// tree gives a doc comment its own kind, which `is_trivia` does not cover.
pub fn is_space_or_comment(kind: SyntaxKind) -> bool {
    kind.is_trivia()
        || matches!(
            kind,
            SyntaxKind::DOC_COMMENT | SyntaxKind::INNER_DOC_COMMENT | SyntaxKind::OUTER_DOC_COMMENT
        )
}

/// Counts lines the way `wc -l` does, plus a last line without a newline.
pub fn count_lines(text: &str) -> u32 {
    let newlines = text.bytes().filter(|&byte| byte == b'\n').count();
    let partial = usize::from(!text.is_empty() && !text.ends_with('\n'));
    u32::try_from(newlines + partial).unwrap_or(u32::MAX)
}

/// The number of first lines that can hold a generator header.
const GENERATED_HEADER_LINES: usize = 10;

/// True when one of the first lines is a generator header line:
/// `AUTOGENERATED FILE. DO NOT EDIT.` or `Generated from|by <x>. Do not edit.`
/// after a comment opener. A comment that only names the words does not match.
pub fn is_generated(text: &str) -> bool {
    text.split('\n')
        .take(GENERATED_HEADER_LINES)
        .any(is_generated_header)
}

/// True when a comment in the first lines states that the file is
/// `@generated`, the marker that code generators for Rust write. A comment that
/// only mentions the marker does not match.
pub fn has_generated_marker(text: &str) -> bool {
    text.split('\n')
        .take(GENERATED_HEADER_LINES)
        .any(is_marker_line)
}

/// True when the line is a comment in one of the forms that code generators
/// write. A `///` comment does not match, because it documents one item and not
/// the file.
fn is_marker_line(line: &str) -> bool {
    let line = line.trim();
    if line.starts_with("///") {
        return false;
    }
    let Some((opener, text)) = ["//!", "//", "/*!", "/**", "/*", "*"]
        .iter()
        .find_map(|opener| Some((*opener, line.strip_prefix(opener)?)))
    else {
        return false;
    };
    let text = text.strip_suffix("*/").unwrap_or(text).to_ascii_lowercase();
    let words: Vec<&str> = text.split_whitespace().collect();
    let Some(at) = words
        .iter()
        .position(|word| word.trim_end_matches(['.', ',', ':', ';', '!']) == "@generated")
    else {
        return false;
    };
    let (marker, tail) = (words[at], &words[at + 1..]);
    match &words[..at] {
        // The marker alone in a `//!` comment can be the end of a sentence that
        // started on the line before.
        [] => names_origin(tail) || (opener != "//!" && (tail.is_empty() || marker.ends_with('.'))),
        ["automatically"] => names_origin(tail) || tail.contains(&"for"),
        ["`seaorm`", "entity,"] => names_origin(tail),
        [subject @ .., "is" | "was"]
        | [subject @ .., "is" | "was", "automatically"]
        | [subject @ .., "has", "been"] => {
            matches!(subject, ["this"] | ["this", _] | ["this", _, _])
        }
        _ => false,
    }
}

/// True when the words after the marker name the generator, the signature or
/// the order not to edit the file.
fn names_origin(tail: &[&str]) -> bool {
    match tail {
        ["by" | "from" | "automatically", ..] | ["do", "not", "edit" | "modify", ..] => true,
        ["-" | "--" | "file" | "file," | "file.", rest @ ..] => names_origin(rest),
        [word, ..] => word.starts_with("signedsource<<"),
        [] => false,
    }
}

fn is_generated_header(line: &str) -> bool {
    let line = line.trim();
    let rest = if let Some(block) = line.strip_prefix("/*") {
        block.trim_start_matches('*')
    } else if let Some(rest) = ["//", "*", "#"]
        .iter()
        .find_map(|opener| line.strip_prefix(opener))
    {
        rest
    } else {
        return false;
    };
    let rest = rest.trim();
    let rest = rest.strip_suffix("*/").map_or(rest, str::trim_end);
    if rest == "AUTOGENERATED FILE. DO NOT EDIT." {
        return true;
    }
    let Some(tail) = rest
        .strip_prefix("Generated from ")
        .or_else(|| rest.strip_prefix("Generated by "))
    else {
        return false;
    };
    tail.strip_suffix(". Do not edit.")
        .is_some_and(|source| source.chars().next().is_some_and(|c| !c.is_whitespace()))
}

/// The line and column of each offset in a text. Both start at 1, and the
/// column counts characters.
pub struct LineIndex<'a> {
    text: &'a str,
    starts: Vec<usize>,
    /// True for each line with only ASCII text. On such a line the column is
    /// the byte offset, so a long line needs no count of its characters.
    ascii: Vec<bool>,
}

impl<'a> LineIndex<'a> {
    /// The index of `text`.
    pub fn new(text: &'a str) -> Self {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let ascii = starts
            .iter()
            .enumerate()
            .map(|(line, &start)| {
                let end = starts.get(line + 1).copied().unwrap_or(text.len());
                text.as_bytes()[start..end].is_ascii()
            })
            .collect();
        Self {
            text,
            starts,
            ascii,
        }
    }

    /// The line and the column of `offset`.
    pub fn position(&self, offset: TextSize) -> (u32, u32) {
        let offset = usize::from(offset);
        let line = self.starts.partition_point(|&start| start <= offset);
        let start = self
            .starts
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or(0);
        let column = if self
            .ascii
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or(false)
        {
            offset.saturating_sub(start)
        } else {
            self.text
                .get(start..offset)
                .map_or(0, |part| part.chars().count())
        };
        (
            u32::try_from(line).unwrap_or(u32::MAX),
            u32::try_from(column + 1).unwrap_or(u32::MAX),
        )
    }

    /// The line of the last character before `end`.
    pub fn end_line(&self, end: TextSize) -> u32 {
        self.position(end.checked_sub(TextSize::from(1)).unwrap_or(end))
            .0
    }
}

/// The `mod name;` declarations and `automod::dir!` folders of a file, also
/// in inline modules and in macro calls.
fn declarations(file: &ast::SourceFile, edition: Edition) -> (Vec<ModuleDecl>, Vec<ModuleDecl>) {
    let mut modules = Vec::new();
    let mut folders = Vec::new();
    let in_call = |call: &ast::MacroCall, inline: &[String], test_only: bool| {
        let mut decls = macro_modules::token_declarations(call, inline, edition);
        let mut dirs = macro_modules::folders(call, inline);
        if test_only {
            for decl in &mut decls {
                decl.test_only = true;
            }
            for dir in &mut dirs {
                dir.test_only = true;
            }
        }
        (decls, dirs)
    };
    collect_declarations(
        file.items(),
        &in_call,
        &mut Vec::new(),
        false,
        &mut modules,
        &mut folders,
    );
    (modules, folders)
}

/// Collects the `mod name;` declarations and macro folders. `test_only` is
/// true inside an inline module that exists only in a test build.
fn collect_declarations(
    items: impl Iterator<Item = ast::Item>,
    in_call: &impl Fn(&ast::MacroCall, &[String], bool) -> (Vec<ModuleDecl>, Vec<ModuleDecl>),
    inline: &mut Vec<String>,
    test_only: bool,
    found: &mut Vec<ModuleDecl>,
    folders: &mut Vec<ModuleDecl>,
) {
    for item in items {
        let module = match item {
            ast::Item::Module(module) => module,
            ast::Item::MacroCall(call) => {
                let test_only = test_only || attributes_of(call.syntax()) == AttrClass::Test;
                let (decls, dirs) = in_call(&call, inline, test_only);
                found.extend(decls);
                folders.extend(dirs);
                continue;
            }
            _ => continue,
        };
        let Some(name) = module.name() else {
            continue;
        };
        let name = plain_name(&name);
        let test_only = test_only || attributes_of(module.syntax()) == AttrClass::Test;
        if let Some(list) = module.item_list() {
            // An inner `#![cfg(test)]` of an inline module is on its item list.
            let test_only = test_only || is_test_item(list.syntax());
            inline.push(name);
            collect_declarations(list.items(), in_call, inline, test_only, found, folders);
            inline.pop();
            continue;
        }
        let decl = ModuleDecl {
            name,
            inline_path: inline.clone(),
            inline_folder: None,
            path_attr: None,
            under_cfg: false,
            cfg_off: false,
            test_only,
        };
        found.extend(decl.for_module(&module));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::Edition;

    #[test]
    fn line_count_matches_wc_and_counts_a_last_partial_line() {
        assert_eq!(count_lines(""), 0);
        assert_eq!(count_lines("a"), 1);
        assert_eq!(count_lines("a\n"), 1);
        assert_eq!(count_lines("a\nb"), 2);
        assert_eq!(count_lines("\n\n"), 2);
    }

    #[test]
    fn generated_header_needs_the_exact_line_in_the_first_ten_lines() {
        assert!(is_generated(
            "// AUTOGENERATED FILE. DO NOT EDIT.\nfn a() {}\n"
        ));
        assert!(is_generated("/* Generated by build.rs. Do not edit. */\n"));
        assert!(is_generated(
            "//! x\n// Generated from schema.json. Do not edit.\n"
        ));
        assert!(!is_generated(
            "// This file is not generated. Do not edit it by hand.\n"
        ));
        assert!(!is_generated("// Generated by . Do not edit.\n"));
        assert!(!is_generated("//* AUTOGENERATED FILE. DO NOT EDIT.\n"));
        assert!(!is_generated("/// AUTOGENERATED FILE. DO NOT EDIT.\n"));
        assert!(is_generated("/** AUTOGENERATED FILE. DO NOT EDIT. */\n"));
        let late = format!("{}// AUTOGENERATED FILE. DO NOT EDIT.\n", "\n".repeat(10));
        assert!(!is_generated(&late));
    }

    #[test]
    fn the_generated_marker_must_be_in_a_comment_in_the_first_lines() {
        assert!(has_generated_marker(
            "// This file is @generated by x.\nfn a() {}\n"
        ));
        assert!(!has_generated_marker("const A: &str = \"@generated\";\n"));
        let late = format!("{}// @generated\n", "\n".repeat(10));
        assert!(!has_generated_marker(&late));
    }

    #[test]
    fn the_generated_marker_matches_the_headers_of_code_generators() {
        for header in [
            "// @generated",
            "//@generated",
            "// @generated by build.rs - do not edit by hand",
            "// @generated automatically by Diesel CLI.",
            "// @generated SignedSource<<0123456789abcdef>>",
            "// @generated file -- do not edit",
            "// This file is @generated. Please do not edit.",
            "// this is @generated file",
            "//  THIS FILE WAS @generated AUTOMATICALLY. DO NOT MODIFY.",
            "// Automatically @generated Rust bindings for a C++ target:",
            "// @generated - do not edit",
            "/* @generated */",
            "/* @generated by a tool*/",
            "/** @generated SignedSource<<0123456789abcdef>> */",
            "/*\n * Copyright\n *\n * @generated SignedSource<<0123456789abcdef>>\n */",
            "//! @generated by `cargo xtask codegen`. Do not edit by hand.",
            "//! @generated file, do not edit by hand",
            "//! `SeaORM` Entity, @generated by sea-orm-codegen 1.1.0",
            "//! This module is automatically @generated by an xtask. Do not edit.",
        ] {
            assert!(has_generated_marker(&format!("{header}\n")), "{header}");
        }
    }

    #[test]
    fn a_comment_that_only_mentions_the_generated_marker_does_not_match() {
        for comment in [
            "//! generator header or an `@generated` comment are not checked.",
            "//! `@generated` files are not checked.",
            "//! Skips each file with an @generated comment.",
            "/// @generated",
            "/// This item is @generated by a macro.",
            "// `@generated` is the marker of code generators.",
            "// This file is not @generated",
            "// This file is NOT @generated and codegen must not overwrite it.",
            "// This file isn't @generated by a tool.",
            "// Not @generated.",
            "// Tools ignore files that contain \"@generated\".",
            "// @generated files can have exports that no code uses.",
            "// @generated is not used in this file.",
            "// @generated, @manual and @vendored are markers.",
            "// automatically @generated files are not checked.",
            "// Example: @generated",
            "// Example: @generated by a tool",
            "//! Supported markers: @generated, @manual",
            "//! @generated",
            "//! @generated file.",
            "// This check skips a file that is @generated by a tool.",
            "// @generated-mods-begin",
            "// @generated:start",
            "/* Skips an @generated file. */",
        ] {
            assert!(!has_generated_marker(&format!("{comment}\n")), "{comment}");
        }
    }

    #[test]
    fn positions_start_at_one_and_count_characters() {
        let index = LineIndex::new("ab\n\u{e9}x\n");
        assert_eq!(index.position(TextSize::from(0)), (1, 1));
        assert_eq!(index.position(TextSize::from(5)), (2, 2));
        assert_eq!(index.end_line(TextSize::from(3)), 1);
    }

    /// Without the declarations in a macro call, the metrics leave out each
    /// file behind `cfg_x! { mod name; }` with no message.
    #[test]
    fn a_macro_call_declares_modules_with_the_test_state_of_its_place() {
        let text = "cfg_x! { mod plain; }\n#[cfg(test)]\nmod tests { cfg_x! { mod inner; } }\n\
                    fn f() { call! { mod local; } }\n";
        let found = with_parsed(text, Edition::CURRENT, |file, _| {
            declarations(file, Edition::CURRENT).0
        });
        let Ok(found) = found else {
            panic!("the text parses");
        };
        let rows: Vec<(&str, &[String], bool)> = found
            .iter()
            .map(|decl| {
                (
                    decl.name.as_str(),
                    decl.inline_path.as_slice(),
                    decl.test_only,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("plain", [].as_slice(), false),
                ("inner", ["tests".to_owned()].as_slice(), true),
            ]
        );
    }
}
