//! Lexical path-prefix scans for build scripts and compile tests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::{CrateKind, Graph};

/// The names that the build script of each package can write into generated
/// code: each `name::` in the text of its files, also in strings. Keyed by
/// package name. A package without a build script has no entry.
pub fn build_script_names(graph: &Graph, root: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, krate) in graph.crates.iter().enumerate() {
        if krate.kind != CrateKind::Build {
            continue;
        }
        let files: BTreeSet<&str> = graph
            .items
            .iter()
            .filter(|item| item.krate == id)
            .map(|item| graph.item_file(item))
            .collect();
        let package = names.entry(krate.package.clone()).or_default();
        for file in files {
            if let Ok(text) = fs::read_to_string(root.join(file)) {
                package.extend(path_prefixes(&text));
            }
        }
    }
    names
}

/// Each identifier that `::` follows in the text. A lexical scan, so it also
/// sees the paths in strings and comments. Extra names only give more credit.
pub fn path_prefixes(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut start: Option<usize> = None;
    for (index, byte) in bytes.iter().enumerate() {
        if byte.is_ascii_alphanumeric() || *byte == b'_' {
            start.get_or_insert(index);
            continue;
        }
        if let Some(begin) = start.take()
            && text[index..].starts_with("::")
            && !bytes[begin].is_ascii_digit()
        {
            names.insert(text[begin..index].to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_prefixes_are_found_in_code_and_strings() {
        let found =
            path_prefixes("use std::fs;\nlet s = \"pub fn g() { alpha::f(); ::beta::X }\"; 1::x");
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        assert_eq!(found, ["alpha", "beta", "std"]);
    }
}
