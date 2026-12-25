//! The meaning of each rule: `cargo fallow explain <rule>` and `--explain`.
//!
//! One table holds the prose of each rule, with its meaning, an example and
//! the fix. [`crate::registry`] holds the rule metadata. An agent reads a rule
//! from the tool and needs no documentation site. A test checks that each rule
//! in the registry has its prose here.

use std::fmt::Write as _;

use clap::Args;
use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::console;
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::registry::{self, DOCS};
use crate::section::{pretty, to_value};

/// The flags of `explain`.
#[derive(Debug, Clone, Args)]
pub struct ExplainArgs {
    /// The rule, for example `unused-dependency`. A `_` and a `-` are the same.
    rule: String,
    /// The output format: `human` or `json`.
    #[arg(long, default_value = "human", value_parser = crate::format::human_or_json())]
    format: Format,
}

impl ExplainArgs {
    /// The output format.
    pub const fn format(&self) -> Format {
        self.format
    }
}

/// The explanation of one rule. The field order is the wire order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "ExplainRule")]
pub struct Explanation {
    /// The rule name, as it appears in a finding.
    pub rule: &'static str,
    /// The check that reports it.
    pub check: &'static str,
    /// The severity of a finding: `error` or `warn`.
    pub severity: &'static str,
    /// What the rule finds.
    pub meaning: &'static str,
    /// A short example of a finding.
    pub example: &'static str,
    /// What to do.
    pub fix: &'static str,
    /// The documentation address.
    pub docs: &'static str,
}

/// The prose of one rule.
struct Text {
    rule: &'static str,
    meaning: &'static str,
    example: &'static str,
    fix: &'static str,
}

/// The prose of each rule, in help-output order.
const TEXTS: &[Text] = &[
    Text {
        rule: "parse-error",
        meaning: "A target root file does not parse, or it nests too deep to parse with a safe stack.",
        example: "src/lib.rs has `fn f( {`: the parser stops at the missing `)`.",
        fix: "Fix the syntax error. The other checks cannot judge a file that does not parse.",
    },
    Text {
        rule: "unused-dependency",
        meaning: "A [dependencies] entry that no code of the package uses.",
        example: "`serde = \"1\"` in [dependencies], with no `serde` name in the code.",
        fix: "Remove the entry, or run `cargo fallow fix`. Add the key to `ignored` when a tool needs it with no name in the code.",
    },
    Text {
        rule: "unused-dev-dependency",
        meaning: "A [dev-dependencies] entry that no test, bench or example uses.",
        example: "`proptest = \"1\"` in [dev-dependencies], with no test that names it.",
        fix: "Remove the entry, or run `cargo fallow fix`.",
    },
    Text {
        rule: "unused-build-dependency",
        meaning: "A [build-dependencies] entry that the build script does not use.",
        example: "`cc = \"1\"` in [build-dependencies], with a build.rs that does not name `cc`.",
        fix: "Remove the entry, or run `cargo fallow fix`.",
    },
    Text {
        rule: "unused-workspace-dependency",
        meaning: "A [workspace.dependencies] entry that no member inherits with `workspace = true`.",
        example: "`regex = \"1\"` in the root [workspace.dependencies], with no member entry `regex = { workspace = true }`.",
        fix: "Remove the entry from the root Cargo.toml, or run `cargo fallow fix`.",
    },
    Text {
        rule: "misplaced-dependency",
        meaning: "A [dependencies] entry that only tests, benches or examples use.",
        example: "`tempfile` in [dependencies], with a use only in tests/it.rs.",
        fix: "Move the entry to [dev-dependencies], or run `cargo fallow fix`.",
    },
    Text {
        rule: "unused-optional-dependency",
        meaning: "An optional dependency that no code uses. A feature enables it.",
        example: "`json = [\"dep:serde_json\"]`, with no `serde_json` name in the code.",
        fix: "Remove the entry and its feature values, or use the dependency under its feature.",
    },
    Text {
        rule: "feature-only-dependency",
        meaning: "A dependency that no code uses, and that a feature of the package configures.",
        example: "`std = [\"log/std\"]`, with no `log` name in the code.",
        fix: "Remove the entry and its feature values. Add the key to `ignored` when the feature must set the features of the dependency.",
    },
    Text {
        rule: "unused-feature",
        meaning: "A feature with an empty list in a package with `publish = false`, that no other feature, no member, no target and no file of the repository names. Turning it on changes nothing.",
        example: "`[features] fast = []`, with no `feature = \"fast\"` in the code.",
        fix: "Remove the feature, or use it in a `cfg`. Add the name to `ignored` to keep it.",
    },
    Text {
        rule: "feature-unification-drift",
        meaning: "A crate that `cargo build -p <member>` and `cargo build --workspace` compile with different features, for a member in `unify-features`. A switch between the two commands compiles the crate and its dependents again.",
        example: "`other` turns on `serde/derive`, and `cargo build -p app` builds `serde` without it.",
        fix: "Add a feature-only entry with the features of the workspace build to the [dependencies] of the member.",
    },
    Text {
        rule: "redundant-ignore",
        meaning: "An entry of an `ignored` list that hides no finding.",
        example: "`ignored = [\"serde\"]`, while the code uses `serde`.",
        fix: "Remove the entry from the `ignored` list.",
    },
    Text {
        rule: "unused-file",
        meaning: "A `.rs` file in a target folder that no target compiles. No `mod` item, `#[path]` attribute or `include!` call reaches it.",
        example: "src/old.rs, with no `mod old;` in src/lib.rs.",
        fix: "Delete the file, or declare it with a `mod` item.",
    },
    Text {
        rule: "dead-public",
        meaning: "A `pub` item that no code of the workspace reaches.",
        example: "`pub fn helper()` in a library that no crate calls.",
        fix: "Remove the item when no code needs it. `cargo fallow fix` does not change it, because a smaller keyword makes the compiler report dead code.",
    },
    Text {
        rule: "unnecessary-public",
        meaning: "A `pub` item that only its own crate uses.",
        example: "`pub fn parse()` in a library, called only from the same library.",
        fix: "Make the item `pub(crate)`, or run `cargo fallow fix`.",
    },
    Text {
        rule: "unnecessary-restricted-visibility",
        meaning: "A `pub(crate)`, `pub(super)` or `pub(in path)` item that only its own module uses.",
        example: "`pub(crate) fn step()` that only its own module calls.",
        fix: "Remove the visibility keyword, or run `cargo fallow fix`.",
    },
    Text {
        rule: "boundaries",
        meaning: "A rule of [workspace.metadata.fallow.boundaries] found a violation. The finding has the name of the rule. The kind is crate-dependency, source-pattern, module-path, item-path, glob-reexport, cfg-path or allow-entry.",
        example: "A source rule `no-exit` that denies `std::process::exit` in crates/core, and a call in crates/core/src/run.rs.",
        fix: "Move the code or the dependency, or change the rule.",
    },
    Text {
        rule: "crate-dependency",
        meaning: "A workspace package depends on a workspace package that a crate rule denies. The finding has the name of the rule.",
        example: "A rule `from = [\"core\"]`, `deny = [\"cli\"]`, and `cli` in the [dependencies] of `core`.",
        fix: "Remove the dependency, or change the rule in [workspace.metadata.fallow.boundaries].",
    },
    Text {
        rule: "source-pattern",
        meaning: "A file under the paths of a source rule contains a pattern that the rule denies. The finding has the name of the rule.",
        example: "A rule that denies `std::process::exit` in crates/core, and a call in crates/core/src/run.rs.",
        fix: "Move the code to the package that owns the pattern, or change the rule.",
    },
    Text {
        rule: "module-path",
        meaning: "A module uses a module of the same package that a module rule denies. The finding has the name of the rule.",
        example: "A rule `from = [\"crate::parse\"]`, `deny = [\"crate::render\"]`, and `use crate::render::x` in src/parse.rs.",
        fix: "Move the code, or change the rule.",
    },
    Text {
        rule: "item-path",
        meaning: "Code of a package uses a workspace item that an item rule denies. The path resolves through `use`, aliases and re-exports. A path that does not resolve gives no finding. The finding has the name of the rule.",
        example: "A rule `from = [\"app-cli\"]`, `deny = [\"engine::dead_code::analyze\"]`, and `use engine::dead_code::analyze as run;` in app-cli.",
        fix: "Use the item through a module of `allow-via`, move the code, or change the rule.",
    },
    Text {
        rule: "glob-reexport",
        meaning: "A `pub use <path>::*` in a package re-exports a crate or a module that a re-export rule denies. An alias of the crate does not hide it.",
        example: "A rule `from = [\"app-api\"]`, `deny = [\"app_types\"]`, and `pub use app_types::*;` in app-api.",
        fix: "Re-export the items by name, or change the rule.",
    },
    Text {
        rule: "cfg-path",
        meaning: "Code that a build of a cfg rule compiles uses an item that the same build does not compile. The finding has the name of the rule.",
        example: "A rule with the builds [\"test\"] and [\"test\", \"miri\"], and `crate::tests::f()` in `#[cfg(test)]` code, where `mod tests` has `#[cfg(all(test, not(miri)))]`.",
        fix: "Put the same cfg on the code, or compile the item in the build.",
    },
    Text {
        rule: "allow-entry",
        meaning: "An `allow` entry of a source rule does not fit its file: the file has fewer matches than `max`, or it does not contain a pattern of `require`. The finding has the name of the rule.",
        example: "`allow = [{ path = \"src/parse.rs\", max = 3 }]`, and src/parse.rs has 2 matches.",
        fix: "Set `max` to the count of the file, or use the required pattern in the file.",
    },
    Text {
        rule: "grown-file",
        meaning: "A file over the line limit has more lines than its version at the base.",
        example: "src/big.rs has 2400 lines at the base and 2450 lines now, with a limit of 2000.",
        fix: "Split the file, or move the new code to another file.",
    },
    Text {
        rule: "new-large-file",
        meaning: "A new file is over the line limit.",
        example: "A new file src/gen.rs with 2100 lines, with a limit of 2000.",
        fix: "Split the file. A file with a generator header or an `@generated` comment does not count.",
    },
    Text {
        rule: "api-removal",
        meaning: "`cargo fallow api --base <REF>`: a published library removed a public path, the crate or a feature. The `api-removals` gate counts it when the breaking part of the version did not change: the major version from 1.0, else the minor version.",
        example: "`pub fn parse` is gone from `app_core` 1.4.0, and HEAD has version 1.4.1.",
        fix: "Keep the path, for example with a `pub use`, or bump the breaking part of the version.",
    },
    Text {
        rule: "api-change",
        meaning: "`cargo fallow api --base <REF>`: the header of a public item changed. The header is the signature with the `cfg` and `derive` attributes, without the body. It does not count for a gate.",
        example: "`pub fn parse(text: &str)` became `pub fn parse(text: String)`.",
        fix: "Check that the callers stay valid, and bump the version when they do not.",
    },
    Text {
        rule: "api-addition",
        meaning: "`cargo fallow api --base <REF>`: a published library has a new public path, or the workspace publishes a new library. Only the JSON report and the counts show it.",
        example: "`pub fn render` is new in `app_core`.",
        fix: "Check that the item is meant to be public API.",
    },
    Text {
        rule: "complexity",
        meaning: "A function over the cyclomatic or the cognitive complexity limit.",
        example: "A `fn` with a cyclomatic complexity of 25, with a limit of 20.",
        fix: "Split the function, or put `// fallow-ignore-next-line complexity` above it.",
    },
    Text {
        rule: "complexity-crap",
        meaning: "With `--coverage <LCOV>`, a function with a CRAP score at or over the limit: CRAP = CC^2 * (1 - cov)^3 + CC.",
        example: "A `fn` with cyclomatic complexity 6 and no line coverage has CRAP 42, with a limit of 30.",
        fix: "Add tests for the function, or split it. Or put `// fallow-ignore-next-line complexity-crap` above it.",
    },
    Text {
        rule: "code-duplication",
        meaning: "A group of two or more copies of the same normalized token sequence.",
        example: "The same 60-token loop in src/a.rs and src/b.rs.",
        fix: "Move the code to one function, or put `// fallow-ignore-next-line code-duplication` above a copy. To gate only the percentage, set the rule to `off` and keep `threshold`.",
    },
    Text {
        rule: "stale-suppression",
        meaning: "A suppression comment with a kind of a check that ran hides no finding.",
        example: "`// fallow-ignore-next-line visibility` above a private function.",
        fix: "Remove the comment. The finding that it hid is gone.",
    },
    Text {
        rule: "surviving-mutant",
        meaning: "A small change in the source that each test passes with: no test detects it.",
        example: "`a > b` becomes `a >= b`, and each test still passes.",
        fix: "Add a test that fails with the change, or remove the code when no test can need it.",
    },
];

fn explanation(rule: &'static registry::Rule, text: &'static Text) -> Explanation {
    Explanation {
        rule: rule.id,
        check: rule.check,
        severity: rule.level.as_str(),
        meaning: text.meaning,
        example: text.example,
        fix: text.fix,
        docs: rule.docs,
    }
}

/// The rule with this name. A `_` and a `-` are the same.
pub fn find(name: &str) -> Option<Explanation> {
    let rule = registry::find(name)?;
    let text = TEXTS.iter().find(|text| text.rule == rule.id)?;
    Some(explanation(rule, text))
}

/// Runs `explain` and returns the process exit code.
pub fn run(args: &ExplainArgs) -> Result<u8, CliError> {
    let Some(rule) = find(&args.rule) else {
        let known: Vec<&str> = TEXTS.iter().map(|text| text.rule).collect();
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{}` is not a rule", args.rule),
        )
        .with_help(format!("The rules are: {}.", known.join(", "))));
    };
    let text = match args.format {
        Format::Json => pretty(&rule)?,
        _ => human(&rule),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

fn human(rule: &Explanation) -> String {
    let mut text = format!("{} ({}, {})\n", rule.rule, rule.check, rule.severity);
    let _ = writeln!(text, "\n{}", rule.meaning);
    let _ = writeln!(text, "\nExample: {}", rule.example);
    let _ = writeln!(text, "Fix: {}", rule.fix);
    let _ = writeln!(text, "Docs: {}", rule.docs);
    text
}

/// The `_meta` member of a JSON report: the explanation of each rule with a
/// finding, keyed by the rule of the finding. A boundaries finding has the
/// name of its rule in the configuration, so it gets the `boundaries` entry.
pub fn meta<'a>(findings: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Value, CliError> {
    let mut found = Map::new();
    for (check, name) in findings {
        let entry = if check == "boundaries" {
            find("boundaries")
        } else {
            find(name)
        };
        if let Some(entry) = entry {
            found.insert(name.to_owned(), to_value(&entry)?);
        }
    }
    let mut meta = Map::new();
    meta.insert("rules".to_owned(), Value::Object(found));
    meta.insert("docs".to_owned(), Value::from(format!("{DOCS}README.md")));
    Ok(Value::Object(meta))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    /// Each `docs` address names a page and an anchor that the repository has.
    #[test]
    fn each_docs_address_names_a_page_of_the_repository() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        assert!(
            root.join("README.md").is_file(),
            "docs/README.md is missing"
        );
        for rule in registry::RULES {
            let page = rule.docs.strip_prefix(DOCS).expect("a docs address");
            let (file, anchor) = page.split_once('#').unwrap_or((page, ""));
            let text = std::fs::read_to_string(root.join(file))
                .unwrap_or_else(|error| panic!("{}: docs/{file}: {error}", rule.id));
            if !anchor.is_empty() {
                let heading = anchor.replace('-', " ");
                assert!(
                    text.lines().any(|line| line.starts_with('#')
                        && line.trim_start_matches('#').trim().to_lowercase() == heading),
                    "{}: docs/{file} has no heading for #{anchor}",
                    rule.id
                );
            }
        }
    }

    #[test]
    fn each_rule_has_its_texts() {
        assert_eq!(TEXTS.len(), registry::RULES.len());
        for rule in registry::RULES {
            assert!(find(rule.id).is_some(), "`{}` has no text", rule.id);
        }
        for text in TEXTS {
            assert!(
                registry::find(text.rule).is_some(),
                "`{}` is not in the rule registry",
                text.rule
            );
        }
    }

    #[test]
    fn lookup_takes_both_separators() {
        assert_eq!(
            find("dead-public").map(|rule| rule.rule),
            Some("dead-public")
        );
        assert_eq!(
            find("unused_dependency").map(|rule| rule.check),
            Some("deps")
        );
        assert!(find("nothing").is_none());
    }

    #[test]
    fn meta_lists_the_rules_with_an_entry() {
        let meta = meta([
            ("files", "unused-file"),
            ("boundaries", "my-boundary-rule"),
            ("other", "nothing"),
        ])
        .expect("the meta member builds");
        assert_eq!(meta["rules"]["unused-file"]["check"], "files");
        assert_eq!(meta["rules"]["my-boundary-rule"]["rule"], "boundaries");
        assert!(meta["rules"].get("nothing").is_none());
    }
}
