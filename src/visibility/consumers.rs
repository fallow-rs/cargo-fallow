//! The consumer workspaces of the `visibility` check.
//!
//! A consumer workspace is a separate Cargo workspace whose code uses the
//! items of the workspace, for example the cargo-fuzz workspace in `fuzz/`.
//! `consumers` of `[workspace.metadata.fallow.visibility]` lists their
//! manifests. Without the key, `fuzz/Cargo.toml` is a consumer when it exists
//! and is no member. The members of each consumer join the module graph of
//! the check, so their code counts as a use. They get no finding.

use std::path::{Path, PathBuf};

use cargo_metadata::Package;

use crate::error::{CliError, ErrorCode};
use crate::visibility::config::VisibilityOptions;
use crate::workspace::{self, Workspace};

/// The consumer manifest without a `consumers` key.
const FUZZ: &str = "fuzz/Cargo.toml";

/// The workspace with the members of the consumer workspaces.
#[derive(Debug, Clone)]
pub struct Extended {
    /// The workspace and the consumer members.
    pub workspace: Workspace,
    /// The absolute manifest of each consumer workspace that the run read.
    pub manifests: Vec<PathBuf>,
}

/// The workspace with the members of each consumer workspace, or `None` when
/// the run has no consumer. A consumer of the `consumers` key that does not
/// load is an error. The `fuzz/` default that does not load adds nothing.
pub fn extend(
    workspace: &Workspace,
    options: &VisibilityOptions,
) -> Result<Option<Extended>, CliError> {
    let (names, explicit) = options.consumers.as_ref().map_or_else(
        || (vec![FUZZ.to_owned()], false),
        |names| (names.clone(), true),
    );
    let mut packages = Vec::new();
    let mut manifests = Vec::new();
    for name in names {
        let manifest = workspace.root.join(&name).into_std_path_buf();
        let Some(members) = load(workspace, &name, &manifest, explicit, options)? else {
            continue;
        };
        add(workspace, &mut packages, members, &name);
        manifests.push(manifest);
    }
    if manifests.is_empty() {
        return Ok(None);
    }
    let mut extended = workspace.clone();
    extended
        .members
        .extend(workspace::consumer_members(workspace, &packages));
    extended.members.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.manifest_path.cmp(&b.manifest_path))
    });
    Ok(Some(Extended {
        workspace: extended,
        manifests,
    }))
}

/// The members of one consumer workspace, or `None` when the run skips it: a
/// manifest of the workspace itself, or a `fuzz/` default that does not
/// exist or does not load. A listed consumer that does not load is an error.
fn load(
    workspace: &Workspace,
    name: &str,
    manifest: &Path,
    explicit: bool,
    options: &VisibilityOptions,
) -> Result<Option<Vec<Package>>, CliError> {
    let member = workspace
        .members
        .iter()
        .any(|member| member.manifest_path == name);
    // Most workspaces have no `fuzz/`, so the default is silent then.
    if member || (!explicit && !manifest.is_file()) {
        return Ok(None);
    }
    let members = if manifest.is_file() {
        workspace::consumer_packages(manifest, &options.cargo_flags)
    } else {
        Err(CliError::new(
            ErrorCode::InvalidConfig,
            format!("the consumer manifest `{name}` does not exist"),
        ))
    };
    match members {
        Ok(members) => Ok(Some(members)),
        Err(err) if explicit => Err(invalid(name, &err)),
        Err(err) => {
            crate::console::warn(&format!(
                "`{name}` does not load, so its uses do not count: {}",
                err.message
            ));
            Ok(None)
        }
    }
}

/// Adds the consumer members. A package with the name of a package that the
/// workspace already has gets a warning and stays out.
fn add(workspace: &Workspace, packages: &mut Vec<Package>, members: Vec<Package>, name: &str) {
    for member in members {
        if workspace
            .members
            .iter()
            .any(|known| known.name == member.name.as_str())
            || packages.iter().any(|known| known.name == member.name)
        {
            crate::console::warn(&format!(
                "the consumer package `{}` of `{name}` has the name of another package, so its \
                 uses do not count",
                member.name
            ));
            continue;
        }
        packages.push(member);
    }
}

fn invalid(name: &str, err: &CliError) -> CliError {
    CliError::new(
        ErrorCode::InvalidConfig,
        format!(
            "`consumers` of `[workspace.metadata.fallow.visibility]` names `{name}`, which does \
             not load: {}",
            err.message
        ),
    )
    .with_help(
        "Write the path of the `Cargo.toml` of a separate workspace, relative to the workspace \
         root, or remove the entry.",
    )
}
