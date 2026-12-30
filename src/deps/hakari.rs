//! The workspace-hack package of `cargo hakari`.
//!
//! No code uses its entries, and no code of another member uses the package. The
//! entries exist to give each build the same features, so they are in use by
//! design.

use std::collections::BTreeMap;
use std::fs;

use cargo_metadata::Metadata;

use super::analyze::code_name;
use super::usage::{Context, PackageUsage};
use crate::workspace::resolved_packages;

/// The places of the hakari configuration. The second one is from old versions.
const CONFIG_FILES: [&str; 2] = [".config/hakari.toml", ".guppy/hakari.toml"];

/// Marks the entries of the workspace-hack package, and each entry of another
/// member that names the package, as used.
pub(super) fn add_names(metadata: &Metadata, usage: &mut BTreeMap<String, PackageUsage>) {
    let Some(hack) = package_name(metadata) else {
        return;
    };
    for package in metadata.workspace_packages() {
        let used = usage.entry(package.name.to_string()).or_default();
        used.unifies_features = package.name.as_str() == hack;
        for dependency in &package.dependencies {
            if dependency.name == hack
                && let Some(resolved) = resolved_packages(metadata, package, dependency)
            {
                let name = code_name(dependency, &resolved);
                let contexts = used.names.entry(name).or_default();
                contexts.extend([Context::Lib, Context::Build]);
            }
        }
    }
}

/// The value of `hakari-package` in the configuration.
fn package_name(metadata: &Metadata) -> Option<String> {
    let text = CONFIG_FILES
        .iter()
        .find_map(|file| fs::read_to_string(metadata.workspace_root.join(file)).ok())?;
    let config = text.parse::<toml_edit::DocumentMut>().ok()?;
    config.get("hakari-package")?.as_str().map(str::to_owned)
}
