//! The compiler messages of the `cargo check` guard of `fix`.
//!
//! The guard compares the warnings before and after the edits. An edit that
//! adds a warning breaks a workspace that builds with `-D warnings`, so the
//! guard leaves it out, the same as an edit that adds an error. A new
//! `dead_code` warning counts too.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::workspace::Diagnostic;

/// The identity of a warning that an edit of a keyword does not change:
/// the line and the column can move, so they are not part of it.
fn key(diagnostic: &Diagnostic) -> (&str, &str, &str) {
    (&diagnostic.file, &diagnostic.code, &diagnostic.message)
}

/// The warnings of `after` that `before` does not have. A warning that is
/// in both counts as new only when `after` has it more times. A warning that
/// only names what the warnings of its file and lint named before is not
/// new, for example "unused imports: `A` and `B`" after "unused import: `A`"
/// and "unused import: `B`".
pub fn new_warnings<'a>(before: &[Diagnostic], after: &'a [Diagnostic]) -> Vec<&'a Diagnostic> {
    let mut known: FxHashMap<(&str, &str, &str), usize> = FxHashMap::default();
    let present: FxHashSet<(&str, &str, &str)> = before.iter().map(key).collect();
    let mut named: FxHashMap<(&str, &str), FxHashSet<&str>> = FxHashMap::default();
    for warning in before {
        *known.entry(key(warning)).or_default() += 1;
        named
            .entry((&warning.file, &warning.code))
            .or_default()
            .extend(crate::fix::visibility::named_items(&warning.message));
    }
    after
        .iter()
        .filter(|warning| !warning.error)
        .filter(|warning| match known.get_mut(&key(warning)) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        // A warning with a message from before that the count marks as new is
        // new. Only a message that did not exist can merge old names.
        .filter(|warning| {
            if present.contains(&key(warning)) {
                return true;
            }
            let names = crate::fix::visibility::named_items(&warning.message);
            let old = named.get(&(warning.file.as_str(), warning.code.as_str()));
            names.is_empty() || !old.is_some_and(|old| names.iter().all(|name| old.contains(name)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(code: &str, message: &str, line: u64) -> Diagnostic {
        Diagnostic {
            error: false,
            code: code.to_owned(),
            message: message.to_owned(),
            file: "src/lib.rs".to_owned(),
            line,
            column: 1,
            spans: Vec::new(),
        }
    }

    #[test]
    fn a_merged_warning_with_only_old_names_is_not_new() {
        let before = [warning("unused_imports", "unused import: `A`", 1)];
        let after = [
            warning("unused_imports", "unused imports: `A` and `B`", 1),
            warning("unused_imports", "unused import: `C`", 2),
        ];
        let new = new_warnings(&before, &after);
        assert_eq!(new.len(), 2, "B is new, so the merged warning is new too");
        let before = [
            warning("unused_imports", "unused import: `A`", 1),
            warning("unused_imports", "unused import: `B`", 1),
        ];
        let after = [warning("unused_imports", "unused imports: `A` and `B`", 1)];
        assert!(new_warnings(&before, &after).is_empty());
    }

    #[test]
    fn a_second_warning_with_an_old_message_is_new() {
        let before = [warning("dead_code", "function `helper` is never used", 1)];
        let after = [
            warning("dead_code", "function `helper` is never used", 1),
            warning("dead_code", "function `helper` is never used", 9),
        ];
        let lines: Vec<u64> = new_warnings(&before, &after)
            .iter()
            .map(|warning| warning.line)
            .collect();
        assert_eq!(lines, [9]);
    }

    #[test]
    fn a_moved_warning_is_not_new_and_dead_code_is_new() {
        let before = [warning("unused_mut", "m", 3)];
        let after = [
            warning("unused_mut", "m", 9),
            warning("unused_mut", "m", 10),
            warning("dead_code", "function `f` is never used", 4),
        ];
        let lines: Vec<u64> = new_warnings(&before, &after)
            .iter()
            .map(|warning| warning.line)
            .collect();
        assert_eq!(lines, [10, 4]);
    }
}
