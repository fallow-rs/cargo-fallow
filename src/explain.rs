//! The `explain` command: `cargo fallow explain <rule>`.

use std::fmt::Write as _;

use clap::Args;
use fallow_report_protocol::exit_code::EXIT_OK;

use crate::console;
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::rule_texts::{self, Explanation};
use crate::section::pretty;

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

/// Runs `explain` and returns the process exit code.
pub fn run(args: &ExplainArgs) -> Result<u8, CliError> {
    let Some(rule) = rule_texts::find(&args.rule) else {
        let known = rule_texts::names();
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
