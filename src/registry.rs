//! The rule registry: one table defines each rule of each check.
//!
//! `explain`, `rules`, `finding` and `suppress` read their rule metadata from
//! this table. Unit tests verify that this table agrees with the rule enums
//! and check lists of the crate.

/// The base address of the documentation pages. `README.md` there is the index.
pub const DOCS: &str = "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/";

/// The rule of a function at or over the CRAP limit.
pub const CRAP_RULE: &str = "complexity-crap";

/// The default severity of a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultLevel {
    /// The finding has the `error` severity and counts for the gate.
    Error,
    /// The finding has the `warn` severity and does not count for the gate.
    Warn,
}

impl DefaultLevel {
    /// The wire spelling of the level.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
        }
    }
}

/// The metadata of one rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// The rule name, in kebab case.
    pub id: &'static str,
    /// The check that reports it.
    pub check: &'static str,
    /// The default severity.
    pub level: DefaultLevel,
    /// True when `[workspace.metadata.fallow.rules]` cannot change the level:
    /// the parse gate judges each target root file, a surviving mutant has its
    /// own gate, and a stale suppression comment is a note about the comments.
    pub fixed: bool,
    /// True when a suppression comment can name this rule as a kind of its check.
    pub suppress_kind: bool,
    /// The legacy snake-case id used in finding fingerprints, when the rule had one.
    pub legacy_id: Option<&'static str>,
    /// The documentation address.
    pub docs: &'static str,
}

/// Each rule of each check.
///
/// `surviving-mutant` stands before `stale-suppression` so the fixed rules stay
/// in the order `parse-error, surviving-mutant, stale-suppression`.
pub const RULES: &[Rule] = &[
    Rule {
        id: "parse-error",
        check: "parse",
        level: DefaultLevel::Error,
        fixed: true,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/check.md",
    },
    Rule {
        id: "unused-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-dev-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-build-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-workspace-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "misplaced-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-optional-dependency",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "feature-only-dependency",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-feature",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "feature-unification-drift",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "redundant-ignore",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-file",
        check: "files",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/unused-files.md",
    },
    Rule {
        id: "dead-public",
        check: "visibility",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: Some("dead_public"),
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/visibility.md",
    },
    Rule {
        id: "unnecessary-public",
        check: "visibility",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: Some("unnecessary_public"),
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/visibility.md",
    },
    Rule {
        id: "unnecessary-restricted-visibility",
        check: "visibility",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: Some("unnecessary_restricted_visibility"),
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/visibility.md",
    },
    Rule {
        id: "boundaries",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "crate-dependency",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "source-pattern",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "module-path",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "item-path",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "glob-reexport",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "cfg-path",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "allow-entry",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "grown-file",
        check: "size",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "new-large-file",
        check: "size",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "api-removal",
        check: "api",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/api.md",
    },
    Rule {
        id: "api-change",
        check: "api",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/api.md",
    },
    Rule {
        id: "api-addition",
        check: "api",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/api.md",
    },
    Rule {
        id: "complexity",
        check: "complexity",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "complexity-crap",
        check: "complexity",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "code-duplication",
        check: "dupes",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "surviving-mutant",
        check: "mutants",
        level: DefaultLevel::Error,
        fixed: true,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/mutation-testing.md",
    },
    Rule {
        id: "stale-suppression",
        check: "any",
        level: DefaultLevel::Warn,
        fixed: true,
        suppress_kind: false,
        legacy_id: None,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/adoption.md#suppressions",
    },
];

/// The checks that honor suppression comments.
pub const SUPPRESSIBLE_CHECKS: [&str; 7] = [
    "deps",
    "files",
    "visibility",
    "boundaries",
    "size",
    "complexity",
    "dupes",
];

/// The rule with this name. A `_` and a `-` are the same.
pub fn find(name: &str) -> Option<&'static Rule> {
    let wanted = name.replace('_', "-");
    RULES.iter().find(|rule| rule.id == wanted)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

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
    ) -> usize {
        use crate::deps::report::Rule as D;
        use crate::structure::boundaries::Kind as B;
        use crate::structure::size::Kind as S;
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
        deps + kind + size + boundary
    }

    #[test]
    fn the_level_of_each_deps_rule_agrees() {
        for rule in crate::deps::report::Rule::ALL {
            let row = find(rule.as_str()).expect("each deps rule has a row");
            let expected = match rule.severity() {
                crate::deps::report::Severity::Error => DefaultLevel::Error,
                crate::deps::report::Severity::Warning => DefaultLevel::Warn,
            };
            assert_eq!(row.level, expected, "{}", rule.as_str());
        }
    }

    #[test]
    fn the_suppressible_checks_are_the_static_checks() {
        let checks: Vec<&str> = crate::runner::CheckName::ALL
            .iter()
            .filter(|check| **check != crate::runner::CheckName::Parse)
            .map(|check| check.as_str())
            .collect();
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
