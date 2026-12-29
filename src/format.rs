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
    /// A sticky GitHub pull request comment in markdown. Only `audit` gives it.
    PrCommentGithub,
    /// A sticky GitLab merge request comment in markdown. Only `audit` gives
    /// it.
    PrCommentGitlab,
    /// A GitHub review as JSON, with one comment for each changed line that has
    /// an introduced finding. Only `audit` gives it.
    ReviewGithub,
    /// GitLab merge request discussions as JSON. Only `audit` gives it.
    ReviewGitlab,
}

impl Format {
    /// True for a format that only `audit` gives.
    pub const fn is_review(self) -> bool {
        matches!(
            self,
            Self::PrCommentGithub | Self::PrCommentGitlab | Self::ReviewGithub | Self::ReviewGitlab
        )
    }
}
