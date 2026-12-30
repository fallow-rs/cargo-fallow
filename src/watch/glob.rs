//! The patterns of the `ignore` list of `[workspace.metadata.fallow.watch]`.

/// One path pattern, relative to the workspace root.
///
/// `*` stands for characters of one name, `?` for one character, and `**` for
/// any number of folders. A pattern that matches a folder covers each file in
/// the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glob {
    names: Vec<String>,
}

impl Glob {
    /// Reads a pattern. The error tells what is wrong with it.
    pub fn new(pattern: &str) -> Result<Self, String> {
        let trimmed = pattern.strip_prefix("./").unwrap_or(pattern);
        let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let names: Vec<String> = trimmed.split('/').map(str::to_owned).collect();
        if names
            .iter()
            .any(|name| name.is_empty() || name == "." || name == "..")
        {
            return Err(format!(
                "`{pattern}` is not a path pattern relative to the workspace root"
            ));
        }
        if let Some(sign) = pattern
            .chars()
            .find(|c| matches!(c, '[' | ']' | '{' | '}' | '!' | '\\'))
        {
            return Err(format!(
                "`{pattern}` has the character `{sign}`. A pattern accepts `*`, `**` and `?`"
            ));
        }
        Ok(Self { names })
    }

    /// True when the pattern matches `path` or a folder that holds it.
    pub fn covers(&self, path: &str) -> bool {
        // Each position is a number of pattern names that match so far.
        let mut at = vec![0];
        for name in path.split('/') {
            self.skip_folders(&mut at);
            let mut next = Vec::new();
            for position in at {
                match self.names.get(position) {
                    Some(pattern) if pattern == "**" => next.push(position),
                    Some(pattern) if name_matches(pattern, name) => next.push(position + 1),
                    _ => {}
                }
            }
            next.sort_unstable();
            next.dedup();
            if next.contains(&self.names.len()) {
                return true;
            }
            at = next;
        }
        self.names.last().is_some_and(|name| name == "**") && at.contains(&(self.names.len() - 1))
    }

    /// Adds the positions after a `**`, because it can stand for no folder.
    fn skip_folders(&self, at: &mut Vec<usize>) {
        let mut index = 0;
        while let Some(position) = at.get(index).copied() {
            if self.names.get(position).is_some_and(|name| name == "**") {
                at.push(position + 1);
            }
            index += 1;
        }
    }
}

fn name_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    // The place after the last `*`, and the first character that it leaves.
    let mut star = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p + 1, n));
                p += 1;
            }
            Some(c) if *c == '?' || *c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((after, from)) = star else {
                    return false;
                };
                star = Some((after, from + 1));
                p = after;
                n = from + 1;
            }
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_cover_files_and_folders() {
        for (pattern, path, expected) in [
            ("generated/**", "generated/a/b.rs", true),
            ("generated", "generated/a/b.rs", true),
            ("./generated/", "generated/a.rs", true),
            ("generated", "src/generated/a.rs", false),
            ("**/generated", "src/generated/a.rs", true),
            ("**/generated", "generated/a.rs", true),
            ("**/*.snap", "a/b/c.snap", true),
            ("**/*.snap", "c.snap", true),
            ("*.snap", "a/c.snap", false),
            ("src/**/table?.rs", "src/table1.rs", true),
            ("src/**/table?.rs", "src/a/b/table1.rs", true),
            ("src/**/table?.rs", "src/a/table.rs", false),
            ("a*b*c.rs", "aXbYbZc.rs", true),
            ("a*b*c.rs", "aXcYb.rs", false),
            ("**", "a.rs", true),
            ("src/lib.rs", "src/lib.rs.bak", false),
        ] {
            assert_eq!(
                Glob::new(pattern).map(|glob| glob.covers(path)),
                Ok(expected),
                "{pattern} {path}"
            );
        }
    }

    #[test]
    fn a_pattern_with_another_syntax_is_an_error() {
        for pattern in ["", "/abs", "../up", "a//b", "a/{b,c}", "!a", "[ab].rs"] {
            assert!(Glob::new(pattern).is_err(), "{pattern}");
        }
    }
}
