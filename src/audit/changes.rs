//! The lines and the renames of the change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::diff::{ChangedFiles, WorkIndex, git, git_on_index};
use crate::error::{CliError, ErrorCode};
use crate::mutation::diff::hunk_counts;
use crate::structure::git::parse_name_status;

/// The diff between the base commit and the working tree.
#[derive(Debug, Default)]
pub(super) struct Diff {
    /// The changed files, also the removed ones and the old path of a rename.
    pub files: BTreeSet<String>,
    /// The changed files, with only the new path of a rename.
    pub listed: BTreeSet<String>,
    /// The base path of each renamed file, by its new path.
    pub renames: BTreeMap<String, String>,
    /// The ranges of added lines of each file, in line order.
    added: BTreeMap<String, Vec<(u32, u32)>>,
    /// The number of hunks.
    pub hunks: usize,
    /// The number of added lines minus the number of removed lines.
    pub net_lines: i64,
}

impl Diff {
    /// Reads the diff of the working tree against the base of `changed`.
    pub fn load(root: &Path, changed: &ChangedFiles) -> Result<Self, CliError> {
        let index = WorkIndex::new(root).map_err(|detail| diff_error(&detail))?;
        Self::load_with_reader(root, |args, paths| {
            let mut all = diff_base_args(args);
            all.extend([changed.base.as_str(), "--"]);
            all.extend(paths);
            git_on_index(root, index.as_ref().map(WorkIndex::path), &all)
                .map_err(|detail| diff_error(&detail))
        })
    }

    /// Reads the diff between `base_sha` and the staged tree `tree_oid`.
    pub fn load_staged(
        git_root: &Path,
        base_sha: &str,
        tree_oid: &str,
        head_root: &Path,
    ) -> Result<Self, CliError> {
        Self::load_with_reader(head_root, |args, paths| {
            let mut all = diff_base_args(args);
            all.extend([base_sha, tree_oid, "--"]);
            all.extend(paths);
            git(git_root, &all).map_err(|detail| diff_error(&detail))
        })
    }

    fn load_with_reader(
        head_root: &Path,
        read: impl Fn(&[&str], &[&str]) -> Result<Vec<u8>, CliError>,
    ) -> Result<Self, CliError> {
        let (listed, skipped) = parse_name_status(&read(&["--name-status", "-z"], &[])?);
        let lines = ["--unified=0", "--inter-hunk-context=0", "--no-prefix"];
        let mut patch = read(&lines, &[])?;
        // An attribute can hide the lines of a file from a diff. The checks
        // still read each Rust file, and a `path` attribute can name any file.
        let numbers = read(&["--numstat", "-z"], &[])?;
        let hidden: Vec<&str> = listed
            .iter()
            .filter(|(path, old)| hides_lines(&numbers, path, old))
            .filter(|(path, _)| {
                Path::new(path).extension().is_some_and(|ext| ext == "rs")
                    || is_text(&head_root.join(path))
            })
            .flat_map(|(path, old)| [path.as_str(), old.as_str()])
            .collect();
        if !hidden.is_empty() {
            patch.extend(read(&[&lines[..], &["--text"]].concat(), &hidden)?);
        }
        let mut diff = Self::parse(&String::from_utf8_lossy(&patch));
        diff.files = listed
            .iter()
            .flat_map(|(path, old)| [path, old])
            .chain(&skipped)
            .cloned()
            .collect();
        diff.listed = listed
            .iter()
            .map(|(path, _)| path)
            .chain(&skipped)
            .cloned()
            .collect();
        diff.renames = listed
            .into_iter()
            .filter(|(path, old)| path != old)
            .collect();
        Ok(diff)
    }

    /// Reads a patch with no context lines and no path prefix.
    fn parse(patch: &str) -> Self {
        let mut diff = Self::default();
        let mut file = None;
        // The lines of the hunk that are left. A changed line can look like a
        // header.
        let mut body = 0;
        for line in patch.lines() {
            if body > 0 && line.starts_with(['+', '-']) {
                body -= 1;
            } else if let Some(((_, removed), (start, added))) = hunk_counts(line) {
                body = removed + added;
                diff.hunks += 1;
                diff.net_lines += i64::from(added) - i64::from(removed);
                if let Some(ranges) = file.as_ref().and_then(|path| diff.added.get_mut(path))
                    && added > 0
                {
                    ranges.push((start, start + added - 1));
                }
            } else if let Some(path) = line.strip_prefix("+++ ") {
                // Git adds a tab after a path with a space.
                let path = unquote(path.trim_end_matches('\t'));
                diff.added.insert(path.clone(), Vec::new());
                file = Some(path);
            }
        }
        diff
    }

    /// The first line from `start` to `end` that the change adds.
    pub fn first_added(&self, path: &str, start: u32, end: u32) -> Option<u32> {
        self.added
            .get(path)?
            .iter()
            .find(|(first, last)| *first <= end && start <= *last)
            .map(|(first, _)| start.max(*first))
    }
}

/// True for a UTF-8 file. Another file has no Rust code.
fn is_text(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok()
}

fn diff_base_args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec![
        "--literal-pathspecs",
        "-c",
        "core.quotePath=false",
        "diff",
        "--find-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--relative",
    ];
    all.extend(extra);
    all
}

fn diff_error(detail: &str) -> CliError {
    CliError::new(
        ErrorCode::InvalidArgument,
        format!("cannot read the diff of the change: {}", detail.trim()),
    )
}

/// True when `git diff --numstat -z` has no line numbers for a file.
fn hides_lines(numbers: &[u8], path: &str, old: &str) -> bool {
    let row = if path == old {
        format!("-\t-\t{path}\0")
    } else {
        format!("-\t-\t\0{old}\0{path}\0")
    };
    let row = row.as_bytes();
    numbers.starts_with(row)
        || numbers
            .windows(row.len() + 1)
            .any(|part| part[0] == 0 && part[1..] == *row)
}

/// The path that git wrote. Git quotes a path with a control character, a
/// quote or a backslash in the way of C.
fn unquote(path: &str) -> String {
    let Some(quoted) = path
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
    else {
        return path.to_owned();
    };
    let mut text = String::new();
    let mut chars = quoted.chars();
    while let Some(next) = chars.next() {
        if next != '\\' {
            text.push(next);
            continue;
        }
        match chars.next() {
            Some('a') => text.push('\u{7}'),
            Some('b') => text.push('\u{8}'),
            Some('t') => text.push('\t'),
            Some('n') => text.push('\n'),
            Some('v') => text.push('\u{b}'),
            Some('f') => text.push('\u{c}'),
            Some('r') => text.push('\r'),
            // Only a control character has three octal digits here.
            Some(digit @ '0'..='7') => {
                let digits: String = std::iter::once(digit)
                    .chain(chars.by_ref().take(2))
                    .collect();
                text.extend(u8::from_str_radix(&digits, 8).map(char::from));
            }
            Some(other) => text.push(other),
            None => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_line_that_looks_like_a_header_starts_no_file() {
        let patch = "diff --git a.sql a.sql\n--- a.sql\n+++ a.sql\t\n@@ -3,2 +3,3 @@ x\n\
                     --- old\n-b\n+++ fake\n+@@ -1 +1 @@\n+c\n@@ -20 +21,0 @@\n-gone\n";
        let diff = Diff::parse(patch);
        assert_eq!(diff.added.keys().collect::<Vec<_>>(), ["a.sql"]);
        assert_eq!((diff.hunks, diff.net_lines), (2, 0));
        assert_eq!(diff.first_added("a.sql", 1, 4), Some(3));
        assert_eq!(diff.first_added("a.sql", 5, 9), Some(5));
        assert_eq!(diff.first_added("a.sql", 21, 21), None);
        assert_eq!(diff.first_added("other", 1, 9), None);
    }

    #[test]
    fn a_quoted_path_gets_its_name_back() {
        assert_eq!(unquote("a b.rs"), "a b.rs");
        assert_eq!(unquote(r#""t\tq\"b\\\001é.rs""#), "t\tq\"b\\\u{1}é.rs");
    }
}
