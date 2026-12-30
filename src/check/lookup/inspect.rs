//! Evidence for a file or symbol from a single combined run.

use std::fmt::Write as _;

use serde::Serialize;

use super::Options;
use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::finding::{Finding, Location};
use crate::hotspots::{self, Hotspot};
use crate::runner::spec::{GatePolicy, HealthCounts, RunSpec};
use crate::runner::{self, CheckName};
use crate::trace;
use crate::visibility::trace::inspect::{InspectedItem, Target};

/// A file or symbol with its references, measurements and active findings.
#[derive(Serialize, schemars::JsonSchema)]
#[schemars(rename = "SourceInspection")]
pub struct InspectReport {
    kind: &'static str,
    language: &'static str,
    version: &'static str,
    file: String,
    symbol: Option<String>,
    items: Vec<InspectedItem>,
    complexity: Vec<FunctionComplexity>,
    hotspots: Vec<Hotspot>,
    findings: Vec<Finding>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct FunctionComplexity {
    name: String,
    line: u32,
    end_line: u32,
    cyclomatic: u32,
    cognitive: u32,
}

impl InspectReport {
    fn human(&self) -> String {
        let mut text = format!("{}\n", printable(&self.file));
        for item in &self.items {
            let _ = writeln!(
                text,
                "  {}: {} {}::{} ({} references)",
                item.line,
                item.item_kind,
                printable(&item.krate),
                printable(&item.path),
                item.uses.len()
            );
            for site in &item.uses {
                let _ = writeln!(
                    text,
                    "    {}:{} {} ({})",
                    printable(&site.file),
                    trace::line_text(site.line),
                    site.credit,
                    site.class
                );
            }
        }
        for f in &self.complexity {
            let _ = writeln!(
                text,
                "  {}:{} cyclomatic {}, cognitive {}",
                printable(&f.name),
                f.line,
                f.cyclomatic,
                f.cognitive
            );
        }
        for hotspot in &self.hotspots {
            let _ = writeln!(
                text,
                "  Hotspot {} ({} commits, {})",
                hotspot.score, hotspot.commits, hotspot.trend
            );
        }
        for finding in &self.findings {
            let _ = writeln!(
                text,
                "  {}:{} {}: {}",
                printable(&finding.location.path),
                trace::line_text(finding.location.line),
                printable(&finding.rule),
                printable(&finding.message)
            );
        }
        text
    }
}

fn collect(options: &Options, target: &Target) -> Result<InspectReport, CliError> {
    let mut spec = RunSpec {
        manifest_path: options.manifest_path.clone(),
        cargo_flags: options.cargo_flags.clone(),
        scope: options.scope.clone(),
        quiet: options.quiet,
        gate_policy: GatePolicy::ReportOnly,
        health: HealthCounts::Hotspots {
            since: hotspots::DEFAULT_SINCE.to_owned(),
        },
        inspect: Some(target.clone()),
        ..RunSpec::new("combined", CheckName::without_opt_in())
    };
    spec.clones.production = options.production;
    let report = runner::run(&spec)?;
    let selection = report
        .selection
        .ok_or_else(|| CliError::new(ErrorCode::InvalidArgument, "No inspection target"))?;
    let symbol = match target {
        Target::File(_) => None,
        Target::Symbol(symbol) => Some(symbol.split_once(".rs:").map_or_else(
            || symbol.clone(),
            |(_, name)| format!("{}:{name}", selection.file),
        )),
    };
    let (mut hotspots, _) = hotspots::rank(
        report.workspace.root.as_std_path(),
        &hotspots::HealthArgs::default(),
        report.scores.as_deref().unwrap_or_default(),
        report.churn,
    )?;
    hotspots.retain(|hotspot| hotspot.path == selection.file);
    let covers = |line, column, end| {
        symbol.is_none()
            || selection
                .items
                .iter()
                .any(|i| i.overlaps(line, column, end))
    };
    let here = |loc: &Location| {
        loc.path == selection.file
            && loc.line.map_or_else(
                || symbol.is_none(),
                |line| covers(line, loc.column, loc.end_line),
            )
    };
    let findings = report
        .parts
        .into_iter()
        .flat_map(|(_, part)| part.section.findings)
        .filter(|f| here(&f.location) || f.related_locations.iter().any(here))
        .collect();
    let complexity = report
        .functions
        .into_iter()
        .filter(|f| covers(f.line, Some(f.column), None))
        .map(|f| FunctionComplexity {
            name: f.name,
            line: f.line,
            end_line: f.end_line,
            cyclomatic: f.cyclomatic,
            cognitive: f.cognitive,
        })
        .collect();
    Ok(InspectReport {
        kind: "inspect",
        language: "rust",
        version: crate::report::TOOL_VERSION,
        file: selection.file,
        symbol,
        items: selection.items,
        complexity,
        hotspots,
        findings,
    })
}

/// Runs the static checks without a findings gate.
pub fn run(options: &Options, target: &Target) -> Result<u8, CliError> {
    let report = collect(options, target)?;
    trace::write(options.format, &report.human(), &report)
}
