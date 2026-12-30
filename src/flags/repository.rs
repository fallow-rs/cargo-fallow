//! The texts of the repository that can name a flag: documentation, workflows,
//! scripts, manifests and source files that no target compiles.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use crate::flags::{CHECK, DEAD_READ, DROPPED_READ, UNNAMED_TOGGLE};
use crate::fsio;

/// Folder names that hold no text of the repository.
const SKIPPED_FOLDERS: [&str; 2] = [".git", "node_modules"];
/// The file that Cargo writes in each target folder.
const CACHE_TAG: &str = "CACHEDIR.TAG";
/// The largest file that the scan reads.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// What the texts say about the flags.
#[derive(Debug, Default)]
pub struct Mentions {
    /// The number of times that each environment name occurs.
    pub words: FxHashMap<String, usize>,
    /// The feature names in quotes in a source file that no target compiles.
    pub quoted: BTreeSet<String>,
    /// The features that a text sets with `--cfg`, for example in `RUSTFLAGS`.
    pub set_features: BTreeSet<String>,
    /// True when a text turns off the default features of a build.
    pub no_default_features: bool,
}

/// What the scan looks for.
pub struct Wanted<'a> {
    /// The environment names.
    pub words: FxHashSet<&'a str>,
    /// The feature names.
    pub quoted: FxHashSet<&'a str>,
    /// The absolute paths of the source files that a target compiles.
    pub compiled: FxHashSet<PathBuf>,
    /// The absolute paths of the member manifests.
    pub members: FxHashSet<PathBuf>,
}

/// The folder of the repository around the workspace, or the workspace.
fn repository_root(workspace: &Path) -> &Path {
    workspace
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .unwrap_or(workspace)
}

/// True for a folder that can hold texts of the repository.
fn has_texts(folder: &Path) -> bool {
    !SKIPPED_FOLDERS.iter().any(|name| folder.ends_with(name)) && !folder.join(CACHE_TAG).exists()
}

/// Reads the texts of the repository around `workspace`. The scan follows no
/// symbolic link.
pub fn scan(workspace: &Path, wanted: &Wanted<'_>) -> Mentions {
    let mut found = Mentions::default();
    let mut folders = vec![repository_root(workspace).to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.extend(has_texts(&path).then_some(path)),
                Ok(kind) if !kind.is_symlink() => read_file(&path, wanted, &mut found),
                _ => {}
            }
        }
    }
    found
}

fn read_file(path: &Path, wanted: &Wanted<'_>, found: &mut Mentions) {
    if !path.ends_with("Cargo.lock")
        && let Ok(text) = fsio::read_bounded(path, MAX_BYTES)
    {
        read(path, &text, wanted, found);
    }
}

/// Counts the names of the toggles in a text. A saved report of this check
/// has each name in a message or in a `flag_name` field, and such a place does
/// not count.
fn count_words(text: &str, wanted: &Wanted<'_>, found: &mut Mentions) {
    let mut add = |name: &str, count: usize| {
        *found.words.entry(name.to_owned()).or_default() += count;
    };
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for word in text.split(|c: char| !is_word(c)) {
        if wanted.words.contains(word) {
            add(word, 1);
        }
    }
    // The split breaks a name with another character.
    for name in &wanted.words {
        if !name.chars().all(is_word) {
            add(name, text.matches(name).count());
        }
    }
    for (before, after) in [DEAD_READ, DROPPED_READ, UNNAMED_TOGGLE] {
        for rest in text.split(before).skip(1) {
            if let Some((name, _)) = rest.split_once(after) {
                remove(name, wanted, found);
            }
        }
    }
    if text.contains("\"flag_name\"")
        && let Ok(report) = serde_json::from_str::<Value>(text)
        && report["kind"] == CHECK
        && report["findings"].is_array()
    {
        remove_flag_names(&report, wanted, found);
    }
}

/// Removes the value of each `flag_name` field of a saved report.
fn remove_flag_names(value: &Value, wanted: &Wanted<'_>, found: &mut Mentions) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                match field.as_str().filter(|_| key == "flag_name") {
                    Some(name) => remove(name, wanted, found),
                    None => remove_flag_names(field, wanted, found),
                }
            }
        }
        Value::Array(rows) => {
            for row in rows {
                remove_flag_names(row, wanted, found);
            }
        }
        _ => {}
    }
}

fn remove(name: &str, wanted: &Wanted<'_>, found: &mut Mentions) {
    if wanted.words.contains(name)
        && let Some(count) = found.words.get_mut(name)
    {
        *count = count.saturating_sub(1);
    }
}

/// The features in the `--cfg feature="name"` flags of a text.
fn set_features(text: &str) -> impl Iterator<Item = String> {
    let noise = |c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '\\' | ',' | '=' | '[');
    text.split("--cfg").skip(1).filter_map(move |rest| {
        let value = rest.trim_start_matches(noise).strip_prefix("feature")?;
        let value = value.trim_start().strip_prefix('=')?;
        let name: String = value
            .trim_start_matches(noise)
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
            .collect();
        (!name.is_empty()).then_some(name)
    })
}

fn read(path: &Path, text: &str, wanted: &Wanted<'_>, found: &mut Mentions) {
    let is_source = path.extension().is_some_and(|extension| extension == "rs");
    count_words(text, wanted, found);
    if text.contains("--cfg") {
        found.set_features.extend(set_features(text));
    }
    if is_source && !wanted.compiled.contains(path) {
        let quoted = text.split('"').filter(|part| wanted.quoted.contains(part));
        found.quoted.extend(quoted.map(str::to_owned));
    }
    // Cargo metadata gives the entries of the members.
    let compact = || text.replace(char::is_whitespace, "");
    found.no_default_features |= text.contains("no-default-features")
        || text.contains("no_default_features")
        || (!wanted.members.contains(path)
            && text.contains("default-features")
            && compact().contains("default-features=false"));
}
