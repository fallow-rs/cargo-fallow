//! The lines and the renames of the change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::diff::{ChangedFiles, git};
use crate::error::{CliError, ErrorCode};
use crate::mutation::diff::hunk_counts;
use crate::structure::git::parse_name_status;

/// The diff between the base commit and the working tree.
#[derive(Debug, Default)]
pub(super) struct Diff {
    /// The base path of each renamed file, by its new path.
    pub renames: BTreeMap<String, String>,
    /// The ranges of added lines of each tracked file, in line order.
    added: BTreeMap<String, Vec<(u32, u32)>>,
    /// The untracked files. Each of their lines is new.
    untracked: BTreeSet<String>,
    /// True when git quoted a path, so the diff cannot name its file.
    incomplete: bool,
    /// The number of hunks. An untracked file is one hunk.
    pub hunks: usize,
    /// The number of added lines minus the number of removed lines.
    pub net_lines: i64,
}

impl Diff {
    /// Reads the diff of the working tree against the base of `changed`.
    pub fn load(root: &Path, changed: &ChangedFiles) -> Result<Self, CliError> {
        let read = |args: &[&str]| {
            let mut all = vec!["-c", "core.quotePath=false", "diff", "--find-renames"];
            all.extend(["--no-ext-diff", "--no-textconv", "--no-color", "--relative"]);
            all.extend(args);
            all.extend([changed.base.as_str(), "--"]);
            git(root, &all).map_err(|detail| {
                CliError::new(
                    ErrorCode::InvalidArgument,
                    format!("cannot read the diff of the change: {}", detail.trim()),
                )
            })
        };
        let (listed, skipped) = parse_name_status(&read(&["--name-status", "-z"])?);
        let patch = read(&["--unified=0", "--no-prefix"])?;
        let mut diff = Self::parse(&String::from_utf8_lossy(&patch));
        diff.incomplete |= !skipped.is_empty();
        let tracked: BTreeSet<&str> = listed.iter().map(|(path, _)| path.as_str()).collect();
        diff.renames = listed
            .iter()
            .filter(|(path, old)| path != old)
            .cloned()
            .collect();
        for path in &changed.files {
            if tracked.contains(path.as_str()) || diff.incomplete {
                continue;
            }
            if let Ok(bytes) = std::fs::read(root.join(path)) {
                let text = String::from_utf8_lossy(&bytes);
                diff.net_lines += i64::from(crate::structure::source::count_lines(&text));
                diff.hunks += 1;
                diff.untracked.insert(path.clone());
            }
        }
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
                let path = path.trim_end_matches('\t').to_owned();
                diff.incomplete |= path.starts_with('"');
                diff.added.insert(path.clone(), Vec::new());
                file = Some(path);
            }
        }
        diff
    }

    /// The first line from `start` to `end` that the change adds.
    pub fn first_added(&self, path: &str, start: u32, end: u32) -> Option<u32> {
        if self.untracked.contains(path) {
            return Some(start);
        }
        match self.added.get(path) {
            Some(ranges) => ranges
                .iter()
                .find(|(first, last)| *first <= end && start <= *last)
                .map(|(first, _)| start.max(*first)),
            None => self.incomplete.then_some(start),
        }
    }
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
}
