//! Structured retirement plan for `cargo fallow flags --retirement`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;

use super::{Declared, Finding, Kind, Used, is_toggle};
use crate::console::printable;
use crate::flags::scan::FileFlags;
use crate::structure::visit;

/// Canonical rule order for retirement reasons.
const REASON_ORDER: [&str; 4] = [
    "always-on-flag",
    "unused-flag",
    "dead-flag-guard",
    "undeclared-flag",
];

/// Structured retirement plan attached to `cargo fallow flags --retirement`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FlagRetirementPlan {
    /// Number of distinct flags with at least one retirement finding.
    pub total_candidates: usize,
    /// Number of candidates backed by static Cargo or `cfg` evidence.
    pub high_confidence: usize,
    /// Number of candidates backed by environment-variable heuristics.
    pub medium_confidence: usize,
    /// Retirement candidates in deterministic order.
    pub candidates: Vec<FlagRetirementCandidate>,
}

/// One flag grouped with its retirement reasons, sites, and recommended action.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FlagRetirementCandidate {
    /// Flag kind: `cargo-feature` or `env-var`.
    pub flag_kind: &'static str,
    /// Flag name (Cargo feature name or environment variable name).
    pub flag_name: String,
    /// Owning Cargo package name when `flag_kind` is `cargo-feature`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Distinct rule ids explaining why the flag is a retirement candidate.
    pub reasons: Vec<&'static str>,
    /// Concrete Rust-accurate retirement action.
    pub recommended_action: String,
    /// Sorted list of declaration, guard, and read sites for this flag.
    pub sites: Vec<FlagRetirementSite>,
    /// Confidence level: `high` (static Cargo/`cfg`) or `medium` (env-var heuristics).
    pub confidence: &'static str,
}

/// One workspace location that declares, guards, or reads a flag.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct FlagRetirementSite {
    /// Workspace-relative file path.
    pub path: String,
    /// One-based line number.
    pub line: u32,
    /// Role of the site: `declaration`, `guard`, or `read`.
    pub role: &'static str,
    /// Rule ids triggered at this site, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<&'static str>,
}

/// Builds a deterministic retirement plan from active `flags` findings and
/// workspace metadata.
pub(super) fn build(
    findings: &[Finding],
    packages: &[Option<Declared<'_>>],
    files: &[visit::Visited<FileFlags>],
    used: &Used,
) -> FlagRetirementPlan {
    let manifest_to_pkg: BTreeMap<&str, usize> = packages
        .iter()
        .enumerate()
        .filter_map(|(idx, declared)| Some((declared.as_ref()?.manifest.as_str(), idx)))
        .collect();
    let file_to_members: BTreeMap<&str, &[usize]> = files
        .iter()
        .map(|file| (file.path.as_str(), file.members.as_slice()))
        .collect();

    let mut groups: BTreeMap<(&'static str, String, Option<String>), GroupAccum> = BTreeMap::new();
    for finding in findings {
        let flag_kind = retirement_kind(finding.kind);
        let package = if finding.kind == Kind::CargoFeature {
            resolve_package(finding, packages, &manifest_to_pkg, &file_to_members)
        } else {
            None
        };
        let key = (flag_kind, finding.flag_name.clone(), package);
        let entry = groups.entry(key).or_default();
        entry.reasons.insert(finding.rule);
        let role = match finding.kind {
            Kind::EnvironmentVariable => "read",
            Kind::CargoFeature if finding.path.ends_with("Cargo.toml") => "declaration",
            Kind::CargoFeature => "guard",
        };
        if finding.rule == "always-on-flag" && role == "declaration" {
            entry.always_on_manifest = true;
        }
        entry
            .sites
            .entry((finding.path.clone(), finding.line, role))
            .or_default()
            .insert(finding.rule);
    }

    let mut candidates = Vec::with_capacity(groups.len());
    let mut high_confidence = 0usize;
    let mut medium_confidence = 0usize;

    let ctx = WorkspaceFlags {
        packages,
        files,
        used,
    };
    for ((flag_kind, flag_name, package), mut accum) in groups {
        collect_workspace_sites(
            flag_kind,
            &flag_name,
            package.as_deref(),
            &ctx,
            &mut accum.sites,
        );
        let reasons: Vec<&'static str> = REASON_ORDER
            .into_iter()
            .filter(|rule| accum.reasons.contains(rule))
            .collect();
        let confidence = classify_confidence(flag_kind, &reasons);
        if confidence == "high" {
            high_confidence += 1;
        } else {
            medium_confidence += 1;
        }
        let recommended_action = recommend_action(flag_kind, &reasons, accum.always_on_manifest);
        let sites = accum
            .sites
            .into_iter()
            .map(|((path, line, role), rules)| FlagRetirementSite {
                path,
                line,
                role,
                rules: REASON_ORDER
                    .into_iter()
                    .filter(|rule| rules.contains(rule))
                    .collect(),
            })
            .collect();
        candidates.push(FlagRetirementCandidate {
            flag_kind,
            flag_name,
            package,
            reasons,
            recommended_action,
            sites,
            confidence,
        });
    }

    FlagRetirementPlan {
        total_candidates: candidates.len(),
        high_confidence,
        medium_confidence,
        candidates,
    }
}

type SiteMap = BTreeMap<(String, u32, &'static str), BTreeSet<&'static str>>;

#[derive(Default)]
struct GroupAccum {
    reasons: BTreeSet<&'static str>,
    sites: SiteMap,
    always_on_manifest: bool,
}

const fn retirement_kind(kind: Kind) -> &'static str {
    match kind {
        Kind::CargoFeature => "cargo-feature",
        Kind::EnvironmentVariable => "env-var",
    }
}

fn resolve_package(
    finding: &Finding,
    packages: &[Option<Declared<'_>>],
    manifest_to_pkg: &BTreeMap<&str, usize>,
    file_to_members: &BTreeMap<&str, &[usize]>,
) -> Option<String> {
    if let Some(&idx) = manifest_to_pkg.get(finding.path.as_str()) {
        return packages
            .get(idx)?
            .as_ref()
            .map(|declared| declared.package.name.to_string());
    }
    let members = file_to_members.get(finding.path.as_str()).copied()?;
    for &idx in members {
        if let Some(declared) = packages.get(idx).and_then(Option::as_ref)
            && declared.declares(&finding.flag_name)
        {
            return Some(declared.package.name.to_string());
        }
    }
    members
        .first()
        .and_then(|&idx| packages.get(idx)?.as_ref())
        .map(|declared| declared.package.name.to_string())
}

struct WorkspaceFlags<'a> {
    packages: &'a [Option<Declared<'a>>],
    files: &'a [visit::Visited<FileFlags>],
    used: &'a Used,
}

fn collect_workspace_sites(
    flag_kind: &str,
    flag_name: &str,
    package: Option<&str>,
    ctx: &WorkspaceFlags<'_>,
    sites: &mut SiteMap,
) {
    if flag_kind == "cargo-feature" {
        collect_feature_sites(flag_name, package, ctx, sites);
    } else {
        collect_env_sites(flag_name, ctx, sites);
    }
}

fn collect_feature_sites(
    flag_name: &str,
    package: Option<&str>,
    ctx: &WorkspaceFlags<'_>,
    sites: &mut SiteMap,
) {
    let mut target_members = BTreeSet::new();
    for (idx, declared) in ctx.packages.iter().enumerate() {
        let Some(declared) = declared
            .as_ref()
            .filter(|d| package.is_none_or(|name| d.package.name.as_str() == name))
        else {
            continue;
        };
        target_members.insert(idx);
        if let Some(&line) = declared.lines.get(flag_name) {
            sites
                .entry((declared.manifest.clone(), line, "declaration"))
                .or_default();
        }
    }
    for file in ctx.files {
        if target_members.is_empty() || file.members.iter().any(|idx| target_members.contains(idx))
        {
            collect_file_guards(file, flag_name, ctx.used, sites);
        }
    }
}

fn collect_file_guards(
    file: &visit::Visited<FileFlags>,
    flag_name: &str,
    used: &Used,
    sites: &mut SiteMap,
) {
    let Some(flags) = file.value() else {
        return;
    };
    for guard in used.known(&flags.guards, |guard| guard.by_macro) {
        if guard.own.features().contains(&flag_name) {
            sites
                .entry((file.path.clone(), guard.place.0, "guard"))
                .or_default();
        }
    }
}

fn collect_env_sites(flag_name: &str, ctx: &WorkspaceFlags<'_>, sites: &mut SiteMap) {
    for file in ctx.files {
        let Some(flags) = file.value() else {
            continue;
        };
        for read in ctx.used.known(&flags.reads, |read| read.by_macro) {
            if is_toggle(read) && read.name == flag_name {
                sites
                    .entry((file.path.clone(), read.place.0, "read"))
                    .or_default();
            }
        }
    }
}

fn classify_confidence(flag_kind: &str, reasons: &[&str]) -> &'static str {
    if flag_kind == "cargo-feature" || reasons.contains(&"dead-flag-guard") {
        "high"
    } else {
        "medium"
    }
}

fn recommend_action(flag_kind: &str, reasons: &[&str], always_on_manifest: bool) -> String {
    let primary = reasons.first().copied().unwrap_or("");
    let has_dead = reasons.contains(&"dead-flag-guard");
    let text = match (flag_kind, primary) {
        ("cargo-feature", "always-on-flag") if always_on_manifest && has_dead => {
            "Inline the enabled code path, remove the cfg(feature) guards and dead branches, and delete the feature and its references from Cargo.toml."
        }
        ("cargo-feature", "always-on-flag") if always_on_manifest => {
            "Inline the enabled code path, remove the cfg(feature) guards, and delete the feature and its references (such as default) from Cargo.toml."
        }
        ("cargo-feature", "always-on-flag") if has_dead => {
            "Remove the redundant cfg(feature) conditions and delete the unreachable code behind dead guards; keep the optional feature."
        }
        ("cargo-feature", "always-on-flag") => {
            "Remove the redundant cfg(feature) condition and keep the code; the feature remains optional."
        }
        ("cargo-feature", "unused-flag") => {
            "Remove the unused feature declaration from Cargo.toml."
        }
        ("cargo-feature", "dead-flag-guard") => {
            "Delete the unreachable code behind the dead cfg(feature) guard."
        }
        ("cargo-feature", "undeclared-flag") => {
            "Declare the feature in Cargo.toml, or remove the cfg(feature) guard."
        }
        (_, "unused-flag") => "Remove the unused environment variable read, or use its value.",
        (_, "dead-flag-guard") => {
            "Delete the unreachable environment variable read behind the dead cfg guard."
        }
        (_, "undeclared-flag") => {
            "Document the environment toggle in the repository, or remove the read."
        }
        _ => "Review the flag sites and remove the obsolete flag.",
    };
    text.to_owned()
}

/// Renders the human retirement plan section appended to `flags` human output.
pub fn human_section(plan: &FlagRetirementPlan) -> String {
    let mut text = format!(
        "\nRetirement plan: {} {} ({} high confidence, {} medium confidence).\n",
        plan.total_candidates,
        if plan.total_candidates == 1 {
            "candidate"
        } else {
            "candidates"
        },
        plan.high_confidence,
        plan.medium_confidence,
    );
    for candidate in &plan.candidates {
        let pkg = candidate
            .package
            .as_deref()
            .map_or_else(String::new, |name| format!(" ({})", printable(name)));
        let _ = writeln!(
            text,
            "  [{}] {}: {}{} [{}] ({} {})",
            candidate.confidence,
            candidate.flag_kind,
            printable(&candidate.flag_name),
            pkg,
            candidate.reasons.join(", "),
            candidate.sites.len(),
            if candidate.sites.len() == 1 {
                "site"
            } else {
                "sites"
            },
        );
        let _ = writeln!(
            text,
            "    action: {}",
            printable(&candidate.recommended_action)
        );
    }
    text
}

/// Renders one compact line per retirement candidate.
pub fn compact_lines(plan: &FlagRetirementPlan) -> Vec<String> {
    plan.candidates
        .iter()
        .map(|candidate| {
            let (path, line) = candidate
                .sites
                .first()
                .map_or(("", 0), |site| (site.path.as_str(), site.line));
            format!(
                "flag-retire:{}:{}:{}:{line}:{}:{}",
                candidate.confidence,
                candidate.flag_kind,
                one_line(path),
                one_line(&candidate.flag_name),
                candidate.reasons.join(",")
            )
        })
        .collect()
}

fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Renders the markdown retirement plan table appended to `flags` markdown output.
pub fn markdown_section(plan: &FlagRetirementPlan) -> String {
    let mut text = format!(
        "\n### Retirement plan ({} {})\n\n",
        plan.total_candidates,
        if plan.total_candidates == 1 {
            "candidate"
        } else {
            "candidates"
        },
    );
    if plan.candidates.is_empty() {
        text.push_str("No retirement candidates.\n");
        return text;
    }
    text.push_str("| Flag | Kind | Confidence | Sites | Reasons | Action |\n");
    text.push_str("| --- | --- | --- | --- | --- | --- |\n");
    for candidate in &plan.candidates {
        let label = match &candidate.package {
            Some(pkg) => format!("{} ({pkg})", candidate.flag_name),
            None => candidate.flag_name.clone(),
        };
        let _ = writeln!(
            text,
            "| `{}` | `{}` | {} | {} | {} | {} |",
            label.replace('|', "\\|"),
            candidate.flag_kind,
            candidate.confidence,
            candidate.sites.len(),
            candidate.reasons.join(", "),
            candidate.recommended_action.replace('|', "\\|"),
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_lines_escape_newlines_in_flag_names() {
        let plan = FlagRetirementPlan {
            total_candidates: 1,
            high_confidence: 0,
            medium_confidence: 1,
            candidates: vec![FlagRetirementCandidate {
                flag_kind: "env-var",
                flag_name: "BAD\nflag-retire:fake".to_owned(),
                package: None,
                reasons: vec!["undeclared-flag"],
                recommended_action: "Document or remove.".to_owned(),
                sites: vec![FlagRetirementSite {
                    path: "src/lib.rs".to_owned(),
                    line: 4,
                    role: "read",
                    rules: vec!["undeclared-flag"],
                }],
                confidence: "medium",
            }],
        };
        let lines = compact_lines(&plan);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains('\n'));
        assert!(lines[0].contains("BAD flag-retire:fake"));
    }
}
