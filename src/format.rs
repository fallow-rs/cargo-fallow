//! The output formats of the CLI.

use clap::ValueEnum;

/// The output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// A short summary for a person.
    Human,
    /// The report as JSON.
    Json,
    /// A SARIF 2.1.0 log.
    Sarif,
    /// A CodeClimate report: a JSON array of issues, for GitLab code quality.
    Codeclimate,
    /// One line for each finding: `path:line:col: rule: message`.
    Compact,
    /// Markdown with a gate table and one table for each check, for a pull
    /// request body.
    Markdown,
    /// GitHub workflow commands: one annotation for each finding, at most 50,
    /// the errors first.
    GithubAnnotations,
    /// A GitHub job summary in markdown: the gate table and the findings.
    GithubSummary,
    /// A flat SVG badge with the health grade. Only bare `cargo fallow` and
    /// `health` give it, and it exits 0 also when a gate fails.
    Badge,
    /// A sticky pull request comment for GitHub.
    PrCommentGithub,
    /// A sticky merge request comment for GitLab.
    PrCommentGitlab,
    /// A GitHub review with inline comments as JSON.
    ReviewGithub,
    /// A GitLab review with inline discussions as JSON.
    ReviewGitlab,
}

impl Format {
    pub const fn is_review(self) -> bool {
        matches!(self, Self::ReviewGithub | Self::ReviewGitlab)
    }

    pub const fn is_json(self) -> bool {
        matches!(self, Self::Json | Self::Sarif | Self::Codeclimate) || self.is_review()
    }

    pub const fn accepts_mutation(self) -> bool {
        matches!(
            self,
            Self::GithubSummary | Self::PrCommentGithub | Self::PrCommentGitlab
        ) || self.is_review()
    }
}
