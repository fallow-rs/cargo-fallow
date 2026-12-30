//! The `explain` command: `cargo fallow explain <rule>`.

use std::fmt::Write as _;

use clap::Args;
use fallow_report_protocol::exit_code::EXIT_OK;

use crate::console;
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::rule_texts::{self, Explanation};
use crate::section::report_text;

/// The flags of `explain`.
#[derive(Debug, Clone, Args)]
pub struct ExplainArgs {
    /// The rule, for example `unused-dependency`. A `_` and a `-` are the same.
    pub rule: String,
}

/// Runs `explain` and returns the process exit code.
pub fn run(rule_name: &str, format: Format) -> Result<u8, CliError> {
    let Some(rule) = rule_texts::find(rule_name) else {
        let known = rule_texts::names();
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{rule_name}` is not a rule"),
        )
        .with_help(format!("The rules are: {}.", known.join(", "))));
    };
    let text = match format {
        Format::Json => report_text(&rule)?,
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

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use std::collections::BTreeSet;

    use crate::finding::Severity;
    use crate::registry::*;

    #[test]
    fn each_rule_of_each_check_has_one_row() {
        let mut names: Vec<String> = crate::deps::report::Rule::ALL
            .iter()
            .map(|rule| rule.as_str().to_owned())
            .collect();
        names.extend(
            crate::visibility::FindingKind::ALL
                .iter()
                .map(|kind| kind.label().to_owned()),
        );
        names.extend(
            crate::structure::size::Kind::ALL
                .iter()
                .map(|kind| crate::structure::size::rule(*kind).to_owned()),
        );
        names.extend(
            crate::structure::boundaries::Kind::ALL
                .iter()
                .map(|kind| kind.as_str().to_owned()),
        );
        names.extend(
            crate::test_integrity::Rule::ALL
                .iter()
                .map(|rule| rule.as_str().to_owned()),
        );
        names.extend(
            crate::coverage_gaps::Rule::ALL
                .iter()
                .map(|rule| rule.as_str().to_owned()),
        );
        names.extend(
            crate::security::Rule::ALL
                .iter()
                .map(|rule| rule.as_str().to_owned()),
        );
        names.extend(
            crate::flags::Rule::ALL
                .iter()
                .map(|rule| rule.as_str().to_owned()),
        );
        names.extend(
            [
                crate::files::RULE,
                crate::report::RustGateName::ParseError.as_str(),
                crate::structure::complexity::RULE,
                crate::api::REMOVAL_RULE,
                crate::api::CHANGE_RULE,
                crate::api::ADDITION_RULE,
                crate::structure::crap::RULE,
                crate::structure::dupes::DUPES_RULE,
                crate::render::mutants::SURVIVING_RULE,
                crate::suppress::STALE_RULE,
                "boundaries",
            ]
            .map(str::to_owned),
        );
        for name in &names {
            assert!(find(name).is_some(), "`{name}` has no row");
        }
        let mut seen = BTreeSet::new();
        for rule in RULES {
            assert!(seen.insert(rule.id), "duplicate rule `{}`", rule.id);
            assert!(
                !rule.id.contains('_'),
                "`{}` must use `-`, not `_`",
                rule.id
            );
            assert!(
                names.iter().any(|name| name == rule.id),
                "`{}` names no rule",
                rule.id
            );
            assert!(rule.docs.starts_with(DOCS), "{}", rule.id);
        }
        assert_eq!(RULES.len(), names.len());
    }

    /// A new variant of a rule enum breaks this match, so the `ALL` lists
    /// above get the variant.
    #[expect(
        dead_code,
        reason = "the match only checks that each variant is listed"
    )]
    const fn exhaustive(
        deps: crate::deps::report::Rule,
        kind: crate::visibility::FindingKind,
        size: crate::structure::size::Kind,
        boundary: crate::structure::boundaries::Kind,
        test_integrity: crate::test_integrity::Rule,
        coverage_gaps: crate::coverage_gaps::Rule,
    ) -> usize {
        use crate::coverage_gaps::Rule as C;
        use crate::deps::report::Rule as D;
        use crate::structure::boundaries::Kind as B;
        use crate::structure::size::Kind as S;
        use crate::test_integrity::Rule as T;
        use crate::visibility::FindingKind as V;
        let deps = match deps {
            D::UnusedDependency
            | D::UnusedDevDependency
            | D::UnusedBuildDependency
            | D::UnusedWorkspaceDependency
            | D::MisplacedDependency
            | D::UnusedOptionalDependency
            | D::FeatureOnlyDependency
            | D::RedundantIgnore
            | D::UnusedFeature
            | D::FeatureUnificationDrift => crate::deps::report::Rule::ALL.len(),
        };
        let kind = match kind {
            V::DeadPublic | V::UnnecessaryPublic | V::UnnecessaryRestricted => V::ALL.len(),
        };
        let size = match size {
            S::GrownFile | S::NewLargeFile => S::ALL.len(),
        };
        let boundary = match boundary {
            B::CrateDependency
            | B::SourcePattern
            | B::ModulePath
            | B::ItemPath
            | B::GlobReexport
            | B::CfgPath
            | B::AllowEntry => B::ALL.len(),
        };
        let test_integrity = match test_integrity {
            T::EmptyBody | T::NoAssertions | T::DiscardedResult | T::NoProductionReach => {
                T::ALL.len()
            }
        };
        let coverage_gaps = match coverage_gaps {
            C::UntestedFile | C::UntestedExport => C::ALL.len(),
        };
        deps + kind + size + boundary + test_integrity + coverage_gaps
    }

    /// The same as [`exhaustive`], for the checks with their own command.
    #[expect(
        dead_code,
        reason = "the match only checks that each variant is listed"
    )]
    const fn exhaustive_opt_in(
        security: crate::security::Rule,
        flags: crate::flags::Rule,
    ) -> usize {
        use crate::flags::Rule as F;
        use crate::security::Rule as C;
        let security = match security {
            C::CommandInjection
            | C::HardcodedSecret
            | C::InsecureRandomness
            | C::WeakCrypto
            | C::CleartextTransport
            | C::UnsafeFfi => C::ALL.len(),
        };
        let flags = match flags {
            F::Undeclared | F::Unused | F::AlwaysOn | F::DeadGuard => F::ALL.len(),
        };
        security + flags
    }

    #[test]
    fn the_level_of_each_deps_rule_agrees() {
        for rule in crate::deps::report::Rule::ALL {
            let row = find(rule.as_str()).expect("each deps rule has a row");
            let expected = match rule.severity() {
                Severity::Error => DefaultLevel::Error,
                Severity::Warn => DefaultLevel::Warn,
                other => panic!("no rule has the severity {other:?}"),
            };
            assert_eq!(row.level, expected, "{}", rule.as_str());
        }
    }

    #[test]
    fn the_suppressible_checks_are_the_static_checks() {
        let mut checks: Vec<&str> = crate::runner::CheckName::ALL
            .iter()
            .filter(|check| **check != crate::runner::CheckName::Parse)
            .map(|check| check.as_str())
            .collect();
        // These checks run only as their own command.
        checks.extend([crate::security::CHECK, crate::flags::CHECK]);
        assert_eq!(SUPPRESSIBLE_CHECKS.as_slice(), checks.as_slice());
    }

    #[test]
    fn registry_invariants_hold() {
        for rule in RULES {
            if rule.suppress_kind {
                assert!(
                    SUPPRESSIBLE_CHECKS.contains(&rule.check),
                    "`{}` marks suppress_kind on non-suppressible check `{}`",
                    rule.id,
                    rule.check
                );
            }
        }
        for rule in crate::deps::report::Rule::ALL {
            let row = find(rule.as_str()).expect("deps rule");
            assert_eq!(row.check, "deps", "{}", row.id);
            assert!(row.suppress_kind, "{}", row.id);
        }
        for kind in crate::visibility::FindingKind::ALL {
            let row = find(kind.label()).expect("visibility rule");
            assert_eq!(row.check, "visibility", "{}", row.id);
            assert!(row.suppress_kind, "{}", row.id);
        }
        for kind in crate::structure::size::Kind::ALL {
            let row = find(crate::structure::size::rule(kind)).expect("size rule");
            assert_eq!(row.check, "size", "{}", row.id);
            assert!(row.suppress_kind, "{}", row.id);
        }
        for rule in crate::test_integrity::Rule::ALL {
            let row = find(rule.as_str()).expect("test-integrity rule");
            assert_eq!(row.check, "test-integrity", "{}", row.id);
            assert!(row.suppress_kind, "{}", row.id);
            assert!(row.preview, "{}", row.id);
        }
        let fixed: Vec<&str> = RULES
            .iter()
            .filter(|rule| rule.fixed)
            .map(|rule| rule.id)
            .collect();
        assert_eq!(
            fixed,
            ["parse-error", "surviving-mutant", "stale-suppression"]
        );
        let legacy: Vec<(&str, &str)> = RULES
            .iter()
            .filter_map(|rule| rule.legacy_id.map(|id| (rule.id, id)))
            .collect();
        assert_eq!(
            legacy,
            [
                ("dead-public", "dead_public"),
                ("unnecessary-public", "unnecessary_public"),
                (
                    "unnecessary-restricted-visibility",
                    "unnecessary_restricted_visibility"
                ),
            ]
        );
    }
}
