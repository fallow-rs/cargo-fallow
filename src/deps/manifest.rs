//! The dependency tables of a `Cargo.toml` file.
//!
//! `cargo metadata` omits source lines and the workspace dependency table.
//! The TOML parser resolves dotted keys relative to each table header.

use toml_edit::{Document, Item, TableLike};

/// The section of a dependency table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// `[dependencies]`.
    Normal,
    /// `[dev-dependencies]`.
    Dev,
    /// `[build-dependencies]`.
    Build,
    /// `[workspace.dependencies]`.
    Workspace,
}

impl Section {
    /// The table name in the report.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "dependencies",
            Self::Dev => "dev-dependencies",
            Self::Build => "build-dependencies",
            Self::Workspace => "workspace.dependencies",
        }
    }

    fn of(name: &str) -> Option<Self> {
        match name {
            "dependencies" => Some(Self::Normal),
            "dev-dependencies" | "dev_dependencies" => Some(Self::Dev),
            "build-dependencies" | "build_dependencies" => Some(Self::Build),
            _ => None,
        }
    }
}

/// One dependency key in a dependency table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The section.
    pub section: Section,
    /// The platform of a `[target.<platform>.*]` table, without quotes.
    pub platform: Option<String>,
    /// The key: the dependency name or its rename.
    pub key: String,
    /// The one-based line of the key or of the `[dependencies.<key>]` header.
    pub line: u32,
    /// True when the entry inherits from `[workspace.dependencies]` with
    /// `workspace = true`.
    pub inherits: bool,
    /// True when the entry has `optional = true`.
    pub optional: bool,
}

impl Entry {
    /// True when the entry is the one of a dependency with these facts.
    pub fn declares(
        &self,
        section: &str,
        platform: Option<&str>,
        key: &str,
        optional: bool,
    ) -> bool {
        self.section.label() == section
            && self.key == key
            && self.optional == optional
            && self.platform.as_deref().map(normalize_platform) == platform.map(normalize_platform)
    }
}

/// Takes the first entry that `is_wanted` accepts out of `entries` and returns
/// its line. Two spellings of one platform can hold equal entries, so the next
/// equal dependency then gets the other line.
pub fn take_line(entries: &mut Vec<Entry>, is_wanted: impl Fn(&Entry) -> bool) -> Option<u32> {
    let index = entries.iter().position(is_wanted)?;
    Some(entries.remove(index).line)
}

/// The dependency keys of a manifest, in file order. A key appears once for
/// each table.
pub fn entries(text: &str) -> Vec<Entry> {
    let Ok(document) = Document::parse(text) else {
        return Vec::new();
    };
    let newlines: Vec<_> = text.match_indices('\n').map(|(index, _)| index).collect();
    let mut found = Vec::new();
    let mut collect = |item: &Item, section: Section, platform: Option<&str>| {
        let Some(table) = item.as_table_like() else {
            return;
        };
        for (key, dependency) in table.iter() {
            let Some(span) = table.key(key).and_then(toml_edit::Key::span) else {
                continue;
            };
            let line = newlines.partition_point(|&offset| offset < span.start) + 1;
            found.push(Entry {
                section,
                platform: platform.map(str::to_owned),
                key: key.to_owned(),
                line: u32::try_from(line).unwrap_or(u32::MAX),
                inherits: dependency.get("workspace").and_then(Item::as_bool) == Some(true),
                optional: dependency.get("optional").and_then(Item::as_bool) == Some(true),
            });
        }
    };
    if let Some(deps) = document
        .get("workspace")
        .and_then(|workspace| workspace.get("dependencies"))
    {
        collect(deps, Section::Workspace, None);
    }
    package_tables(document.as_table(), None, &mut collect);
    if let Some(targets) = document.get("target").and_then(Item::as_table_like) {
        for (platform, target) in targets.iter() {
            if let Some(table) = target.as_table_like() {
                package_tables(table, Some(platform), &mut collect);
            }
        }
    }
    found.sort_by_key(|entry| entry.line);
    found
}

fn package_tables(
    table: &dyn TableLike,
    platform: Option<&str>,
    collect: &mut impl FnMut(&Item, Section, Option<&str>),
) {
    for (name, item) in table.iter() {
        if let Some(section) = Section::of(name) {
            collect(item, section, platform);
        }
    }
}

/// The text before a `#` that is outside a string.
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(open) if ch == open => quote = None,
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' => return &line[..index],
            Some(_) | None => {}
        }
    }
    line
}

/// The parts of a dotted key, without quotes and without the spaces around
/// the dots.
fn split_dotted(key: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in key.chars() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => current.push(ch),
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '.' => parts.push(std::mem::take(&mut current).trim().to_owned()),
                _ => current.push(ch),
            },
        }
    }
    parts.push(current.trim().to_owned());
    parts
}

/// The platform text without spaces and trailing commas outside strings, so
/// that two spellings of one `cfg` compare equal. `cargo metadata` writes a
/// `cfg` without a trailing comma.
pub fn normalize_platform(platform: &str) -> String {
    let mut text = String::with_capacity(platform.len());
    let mut in_string = false;
    for ch in platform.chars() {
        if ch == '"' {
            in_string = !in_string;
        } else if !in_string {
            if ch.is_whitespace() {
                continue;
            }
            // A comma of a string has the closing quote after it.
            if ch == ')' && text.ends_with(',') {
                text.pop();
            }
        }
        text.push(ch);
    }
    text
}

/// The one-based line of the first quoted `name` after the header line of
/// `table`, while the scanner stays in that table.
pub fn line_in_table(text: &str, table: &str, name: &str) -> Option<u32> {
    let quoted = [format!("\"{name}\""), format!("'{name}'")];
    let mut inside = false;
    for (index, raw) in text.lines().enumerate() {
        let code = strip_comment(raw).trim();
        if let Some(header) = code.strip_prefix('[') {
            inside = header
                .rfind(']')
                .is_some_and(|end| split_dotted(&header[..end]).join(".") == table);
            continue;
        }
        if inside && quoted.iter().any(|quoted| code.contains(quoted.as_str())) {
            return u32::try_from(index + 1).ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<(Section, Option<String>, String, u32)> {
        entries(text)
            .into_iter()
            .map(|entry| (entry.section, entry.platform, entry.key, entry.line))
            .collect()
    }

    #[test]
    fn keys_of_each_table_form_are_found() {
        let text = "[package]\nname = \"a\"\n\n[dependencies]\nserde = \"1\"\n\
                    \"quoted\" = \"1\"\nfoo.workspace = true\nfoo.features = [\"x\"]\n\n\
                    [dev-dependencies.bar]\nversion = \"1\"\n\n\
                    [target.'cfg(windows)'.dependencies]\nwinapi = { version = \"0.3\" } # comment\n\n\
                    [target.\"x86_64-pc-windows-msvc\".build-dependencies.cc]\nversion = \"1\"\n\n\
                    [build_dependencies]\ncc = \"1\"\n";
        assert_eq!(
            keys(text),
            [
                (Section::Normal, None, "serde".to_owned(), 5),
                (Section::Normal, None, "quoted".to_owned(), 6),
                (Section::Normal, None, "foo".to_owned(), 7),
                (Section::Dev, None, "bar".to_owned(), 10),
                (
                    Section::Normal,
                    Some("cfg(windows)".to_owned()),
                    "winapi".to_owned(),
                    14
                ),
                (
                    Section::Build,
                    Some("x86_64-pc-windows-msvc".to_owned()),
                    "cc".to_owned(),
                    16
                ),
                (Section::Build, None, "cc".to_owned(), 20),
            ]
        );
    }

    #[test]
    fn dotted_keys_complete_the_dependency_table_path() {
        let text = "workspace.dependencies.beta = \"1\"\n\
                    [target.'cfg(unix)']\ndependencies.beta = { workspace = true }\n\
                    dev-dependencies.gamma.features = [\"std\"]\n\
                    dev-dependencies.gamma.workspace = true\n\
                    [package.metadata]\ndependencies.other.workspace = true\n";
        assert_eq!(
            entries(text),
            [
                Entry {
                    section: Section::Workspace,
                    platform: None,
                    key: "beta".to_owned(),
                    line: 1,
                    inherits: false,
                    optional: false,
                },
                Entry {
                    section: Section::Normal,
                    platform: Some("cfg(unix)".to_owned()),
                    key: "beta".to_owned(),
                    line: 3,
                    inherits: true,
                    optional: false,
                },
                Entry {
                    section: Section::Dev,
                    platform: Some("cfg(unix)".to_owned()),
                    key: "gamma".to_owned(),
                    line: 4,
                    inherits: true,
                    optional: false,
                },
            ]
        );
    }

    #[test]
    fn lines_of_a_multi_line_array_are_not_keys() {
        let text = "[dependencies]\nfoo = { version = \"1\", features = [\n  \"a\",\n  \
                    \"b = c\",\n] }\nbar = \"1\"\n[[bin]]\nname = \"x\"\n";
        assert_eq!(
            keys(text),
            [
                (Section::Normal, None, "foo".to_owned(), 2),
                (Section::Normal, None, "bar".to_owned(), 6),
            ]
        );
    }

    #[test]
    fn each_inheritance_form_is_found() {
        let text = "[dependencies]\na = { workspace = true }\nb.workspace = true\n\
                    c = { version = \"1\", features = [\"workspace=true\"] }\n\
                    d = { features = [\"x\"], workspace = true }\n\
                    [dev-dependencies.e]\nworkspace = true\n[build-dependencies.f]\nversion = \"1\"\n";
        let inherits: Vec<(String, bool)> = entries(text)
            .into_iter()
            .map(|entry| (entry.key, entry.inherits))
            .collect();
        assert_eq!(
            inherits,
            [
                ("a".to_owned(), true),
                ("b".to_owned(), true),
                ("c".to_owned(), false),
                ("d".to_owned(), true),
                ("e".to_owned(), true),
                ("f".to_owned(), false),
            ]
        );
    }

    #[test]
    fn inheritance_after_a_multi_line_value_is_found() {
        let text = "[dependencies]\na = { features = [\n    \"x\", # workspace = true\n], workspace = true }\n\
                    b = { version = \"1\", features = [\n    \"workspace = true\",\n] }\n\
                    c = { \"\\u0077orkspace\" = true }\nd = { path = \"a,'workspace'=true\" }\n";
        let inherits: Vec<(String, u32, bool)> = entries(text)
            .into_iter()
            .map(|entry| (entry.key, entry.line, entry.inherits))
            .collect();
        assert_eq!(
            inherits,
            [
                ("a".to_owned(), 2, true),
                ("b".to_owned(), 5, false),
                ("c".to_owned(), 8, true),
                ("d".to_owned(), 9, false),
            ]
        );
    }

    #[test]
    fn hash_in_a_string_is_not_a_comment() {
        let text = "[dependencies]\nfoo = { git = \"https://x/#frag\" }\n# bar = \"1\"\n";
        assert_eq!(keys(text), [(Section::Normal, None, "foo".to_owned(), 2)]);
    }

    #[test]
    fn workspace_table_and_other_tables() {
        let text = "[workspace]\nmembers = [\"a\"]\n[workspace.dependencies]\nserde = \"1\"\n\
                    [workspace.dependencies.toml]\nversion = \"1\"\n[features]\ndefault = []\n\
                    [workspace.metadata.dependencies]\nnot = \"a dep\"\n";
        assert_eq!(
            keys(text),
            [
                (Section::Workspace, None, "serde".to_owned(), 4),
                (Section::Workspace, None, "toml".to_owned(), 5),
            ]
        );
    }

    #[test]
    fn line_of_an_ignore_entry() {
        let text = "[package.metadata.fallow.deps]\nignored = [\n  \"a\",\n  \"b\",\n]\n\
                    [other]\nx = \"b\"\n";
        assert_eq!(
            line_in_table(text, "package.metadata.fallow.deps", "b"),
            Some(4)
        );
        assert_eq!(
            line_in_table(text, "package.metadata.fallow.deps", "c"),
            None
        );
    }

    #[test]
    fn platform_spelling_does_not_matter() {
        assert_eq!(
            normalize_platform("cfg(any(unix, windows))"),
            normalize_platform("cfg(any(unix,windows))")
        );
        assert_eq!(
            normalize_platform("cfg(any(unix, all(windows, feature = \"a, ,)\",) , ))"),
            "cfg(any(unix,all(windows,feature=\"a, ,)\")))"
        );
    }
}
