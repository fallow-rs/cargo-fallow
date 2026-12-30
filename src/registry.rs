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
    /// True for an opt-in preview rule that stays off by default.
    pub preview: bool,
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
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/check.md",
    },
    Rule {
        id: "unused-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-dev-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-build-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-workspace-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "misplaced-dependency",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-optional-dependency",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "feature-only-dependency",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-feature",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "feature-unification-drift",
        check: "deps",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "redundant-ignore",
        check: "deps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/dependencies.md",
    },
    Rule {
        id: "unused-file",
        check: "files",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/unused-files.md",
    },
    Rule {
        id: "dead-public",
        check: "visibility",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: Some("dead_public"),
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/visibility.md",
    },
    Rule {
        id: "unnecessary-public",
        check: "visibility",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: Some("unnecessary_public"),
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/visibility.md",
    },
    Rule {
        id: "unnecessary-restricted-visibility",
        check: "visibility",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: Some("unnecessary_restricted_visibility"),
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/visibility.md",
    },
    Rule {
        id: "boundaries",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "crate-dependency",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "source-pattern",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "module-path",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "item-path",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "glob-reexport",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "cfg-path",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "allow-entry",
        check: "boundaries",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "grown-file",
        check: "size",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "new-large-file",
        check: "size",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "api-removal",
        check: "api",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/api.md",
    },
    Rule {
        id: "api-change",
        check: "api",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/api.md",
    },
    Rule {
        id: "api-addition",
        check: "api",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/api.md",
    },
    Rule {
        id: "complexity",
        check: "complexity",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "complexity-crap",
        check: "complexity",
        level: DefaultLevel::Error,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "code-duplication",
        check: "duplication",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/structure.md",
    },
    Rule {
        id: "test-empty-body",
        check: "test-integrity",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: true,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/test-integrity.md",
    },
    Rule {
        id: "test-no-assertions",
        check: "test-integrity",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: true,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/test-integrity.md",
    },
    Rule {
        id: "test-discarded-result",
        check: "test-integrity",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: true,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/test-integrity.md",
    },
    Rule {
        id: "test-no-production-reach",
        check: "test-integrity",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: true,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/test-integrity.md",
    },
    Rule {
        id: "untested-file",
        check: "coverage-gaps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/coverage-gaps.md",
    },
    Rule {
        id: "untested-export",
        check: "coverage-gaps",
        level: DefaultLevel::Warn,
        fixed: false,
        suppress_kind: true,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/coverage-gaps.md",
    },
    Rule {
        id: "surviving-mutant",
        check: "mutation",
        level: DefaultLevel::Error,
        fixed: true,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/mutation-testing.md",
    },
    Rule {
        id: "stale-suppression",
        check: "any",
        level: DefaultLevel::Warn,
        fixed: true,
        suppress_kind: false,
        legacy_id: None,
        preview: false,
        docs: "https://github.com/fallow-rs/cargo-fallow/blob/main/docs/adoption.md#suppressions",
    },
];

/// The checks that honor suppression comments.
pub const SUPPRESSIBLE_CHECKS: [&str; 9] = [
    "deps",
    "files",
    "visibility",
    "boundaries",
    "size",
    "complexity",
    "duplication",
    "test-integrity",
    "coverage-gaps",
];

/// The rule with this name. A `_` and a `-` are the same.
pub fn find(name: &str) -> Option<&'static Rule> {
    let wanted = name.replace('_', "-");
    RULES.iter().find(|rule| rule.id == wanted)
}
