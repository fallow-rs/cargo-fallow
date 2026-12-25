//! The command classifier of the agent gate: is a shell command a `git commit`
//! or a `git push`?
//!
//! The gate runs on each shell command of an agent. Only a git write starts
//! a check. The classifier has two passes:
//!
//! 1. A word scan. Control operators split the text into simple commands.
//!    After a `git` word, the scan skips the global options of git and reads
//!    the subcommand. `git log commit.txt` is not a write.
//! 2. A loose pass for text with quotes, escapes or expansions, which the scan
//!    can split wrong (`git -C "a b" commit`, `sh -c 'git push'`). It drops
//!    the quote and escape characters and finds a `git` word with a later
//!    `commit` or `push` word, or with an expansion in the place of the
//!    subcommand (`git $cmd`). An expansion after a built-in subcommand in
//!    `ARGUMENT_SUBCOMMANDS` counts as an argument.
//!
//! A wrong match adds a check, and a check of code with a finding blocks. So
//! each pass errs on the side of a match only when the subcommand is not known.
//!
//! The scan also collects the folders that the write can target: a `cd <dir>`
//! before it, `-C <dir>`, `--work-tree <dir>`, the parent of a `--git-dir`
//! that ends in `.git`, and the `GIT_WORK_TREE` and `GIT_DIR` prefixes. The
//! gate checks each of these folders in addition to the session folder.

/// The kind of a git write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WriteKind {
    /// `git commit`.
    Commit,
    /// `git push`.
    Push,
}

/// A git write in a shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWrite {
    /// Each kind of write in the command, sorted, without repeats.
    pub kinds: Vec<WriteKind>,
    /// The folders that a write can target, as the command spells them. A
    /// relative folder is relative to the session folder.
    pub targets: Vec<String>,
}

/// The global options of git whose value is the next word.
const VALUE_OPTIONS: [&str; 7] = [
    "-c",
    "--namespace",
    "--config-env",
    "--super-prefix",
    "--exec-path",
    "--list-cmds",
    "--attr-source",
];

/// The characters that separate two simple commands.
const OPERATORS: [char; 7] = [';', '|', '&', '(', ')', '`', '\n'];

/// Returns the git write in `command`, or `None` when the command does not
/// write with git.
pub fn git_write(command: &str) -> Option<GitWrite> {
    let joined = command.replace("\\\n", " ");
    let mut scan = Scan::default();
    for segment in joined.split(OPERATORS) {
        scan.segment(segment);
    }
    scan.kinds.extend(loose_kinds(&joined));
    if scan.kinds.is_empty() {
        return None;
    }
    scan.kinds.sort();
    scan.kinds.dedup();
    scan.targets.dedup();
    Some(GitWrite {
        kinds: scan.kinds,
        targets: scan.targets,
    })
}

/// The state of the word scan over the simple commands of one command text.
#[derive(Default)]
struct Scan {
    kinds: Vec<WriteKind>,
    targets: Vec<String>,
    /// The folder of the last `cd`, relative to the session folder.
    cd_dir: String,
}

impl Scan {
    /// Scans one simple command.
    fn segment(&mut self, segment: &str) {
        let words: Vec<&str> = segment.split_whitespace().collect();
        if let ["cd", dir, ..] = words.as_slice() {
            self.cd_dir = join(&self.cd_dir, &unquote(dir));
        }
        let mut index = 0;
        while index < words.len() {
            let word = words[index];
            index += 1;
            if !is_git(word) {
                self.location_prefix(word);
                continue;
            }
            index = self.git_words(&words, index);
        }
    }

    /// Reads a `GIT_WORK_TREE=` or a `GIT_DIR=` prefix.
    fn location_prefix(&mut self, word: &str) {
        if let Some(value) = word.strip_prefix("GIT_WORK_TREE=")
            && !value.is_empty()
        {
            self.targets.push(join(&self.cd_dir, &unquote(value)));
        } else if let Some(value) = word.strip_prefix("GIT_DIR=")
            && let Some(parent) = git_dir_parent(&unquote(value))
        {
            self.targets.push(join(&self.cd_dir, &parent));
        }
    }

    /// Reads the words after one `git` word, from `index`. Returns the index of
    /// the next word to scan.
    fn git_words(&mut self, words: &[&str], mut index: usize) -> usize {
        let mut dir = self.cd_dir.clone();
        while let Some(&word) = words.get(index) {
            let value = words.get(index + 1).map(|value| unquote(value));
            match word {
                "commit" | "push" => {
                    self.kinds.push(if word == "commit" {
                        WriteKind::Commit
                    } else {
                        WriteKind::Push
                    });
                    if !dir.is_empty() {
                        self.targets.push(dir);
                    }
                    return index + 1;
                }
                "-C" => {
                    dir = join(&dir, &value.unwrap_or_default());
                    index += 2;
                }
                "--work-tree" | "--git-dir" => {
                    self.git_location(&dir, word, &value.unwrap_or_default());
                    index += 2;
                }
                _ if VALUE_OPTIONS.contains(&word) => index += 2,
                _ if word.starts_with("--work-tree=") || word.starts_with("--git-dir=") => {
                    let (name, value) = word.split_once('=').unwrap_or_default();
                    self.git_location(&dir, name, &unquote(value));
                    index += 1;
                }
                _ if word.starts_with('-') => index += 1,
                // Another subcommand: the scan goes on after it.
                _ => return index + 1,
            }
        }
        index
    }

    /// Reads the value of `--work-tree` or `--git-dir`.
    fn git_location(&mut self, dir: &str, name: &str, value: &str) {
        if name == "--work-tree" {
            self.targets.push(join(dir, value));
        } else if let Some(parent) = git_dir_parent(value) {
            self.targets.push(join(dir, &parent));
        }
    }
}

/// True for the word `git` and for a path to git, such as `/usr/bin/git`.
fn is_git(word: &str) -> bool {
    word == "git" || word.ends_with("/git")
}

/// The parent of a git folder that ends in `.git`, or `None` for another
/// value.
fn git_dir_parent(value: &str) -> Option<String> {
    let trimmed = value.trim_end_matches('/');
    let parent = trimmed.strip_suffix(".git")?;
    if !(parent.is_empty() || parent.ends_with('/')) {
        return None;
    }
    let parent = parent.trim_end_matches('/');
    Some(if parent.is_empty() {
        if trimmed.starts_with('/') { "/" } else { "." }.to_owned()
    } else {
        parent.to_owned()
    })
}

/// Removes one pair of outer quotes.
fn unquote(word: &str) -> String {
    for quote in ['\'', '"'] {
        if word.len() >= 2 && word.starts_with(quote) && word.ends_with(quote) {
            return word[1..word.len() - 1].to_owned();
        }
    }
    word.to_owned()
}

/// Joins a folder to a base folder. An absolute folder replaces the base.
fn join(base: &str, dir: &str) -> String {
    if dir.starts_with('/') || base.is_empty() {
        dir.to_owned()
    } else {
        format!("{base}/{dir}")
    }
}

/// The git subcommands after which an expansion is an argument. Each one is
/// a built-in subcommand, and an alias cannot replace a built-in subcommand.
/// None of them runs its arguments as a command, and only `commit` and `push`
/// make a commit or a push. The literal word already gives the kind of those
/// two.
const ARGUMENT_SUBCOMMANDS: [&str; 22] = [
    "add",
    "blame",
    "branch",
    "cat-file",
    "checkout",
    "commit",
    "describe",
    "diff",
    "log",
    "ls-files",
    "ls-tree",
    "merge-base",
    "push",
    "remote",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "show",
    "status",
    "switch",
    "tag",
];

/// What the loose pass knows before one word of a simple command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The next word is the name of a command.
    Command,
    /// After a command wrapper such as `env`, `command`, `exec`, `nice` or
    /// `sudo`. Flags and assignments stay here until the wrapped command appears.
    Wrapper,
    /// Waiting for the value of one wrapper option, such as `env -u NAME`.
    WrapperValue,
    /// After a shell binary (`sh`, `bash`, `dash`, `zsh`) before `-c`.
    Shell,
    /// Waiting for the value of one shell option, such as `bash -o pipefail`.
    ShellValue,
    /// After the name of a command that is not git.
    NoGit,
    /// After `git` and its plain flags: the next word is the subcommand.
    Subcommand,
    /// Waiting for the value of one git option, such as `git -C DIR`.
    SubcommandValue,
    /// After a subcommand of `ARGUMENT_SUBCOMMANDS`: an expansion is an argument.
    Argument,
    /// After any other word: an expansion can still be the subcommand.
    Unknown,
}

impl Place {
    /// The kinds of write that `word` gives in this place.
    fn kinds(self, word: &str) -> &'static [WriteKind] {
        if matches!(
            self,
            Self::Command
                | Self::Wrapper
                | Self::WrapperValue
                | Self::Shell
                | Self::ShellValue
                | Self::NoGit
        ) {
            return &[];
        }
        match word {
            "commit" => &[WriteKind::Commit],
            "push" => &[WriteKind::Push],
            _ if self == Self::Subcommand
                && word.contains('$')
                && !(word.starts_with('-') && word.contains('=')) =>
            {
                &[WriteKind::Commit, WriteKind::Push]
            }
            _ if matches!(self, Self::SubcommandValue | Self::Unknown) && word.starts_with('$') => {
                &[WriteKind::Commit, WriteKind::Push]
            }
            _ => &[],
        }
    }

    /// The place after `word`.
    fn after(self, word: &str) -> Self {
        if is_git(word) {
            return Self::Subcommand;
        }
        match self {
            Self::Command | Self::Wrapper => self.after_command_or_wrapper(word),
            Self::WrapperValue => Self::Wrapper,
            Self::Shell => after_shell(word),
            Self::ShellValue => Self::Shell,
            Self::Subcommand => after_subcommand(word),
            Self::SubcommandValue => Self::Subcommand,
            Self::NoGit | Self::Argument | Self::Unknown => self,
        }
    }

    /// Transitions from `Command` or `Wrapper`.
    fn after_command_or_wrapper(self, word: &str) -> Self {
        if is_command_prefix(word) {
            return Self::Command;
        }
        if is_shell_command(word) {
            return Self::Shell;
        }
        if is_command_wrapper(word) {
            return Self::Wrapper;
        }
        if is_assignment(word) {
            return self;
        }
        if self == Self::Wrapper {
            if is_wrapper_value_option(word) {
                return Self::WrapperValue;
            }
            if word.starts_with('-') {
                return Self::Wrapper;
            }
        }
        if command_name_has_expansion(word) {
            return Self::Subcommand;
        }
        Self::NoGit
    }

    /// The place at the start of a substitution. A parenthesis can also be text
    /// in quotes, so the place after an unknown git argument stays wide.
    fn opened(self) -> Self {
        match self {
            Self::Command
            | Self::Wrapper
            | Self::WrapperValue
            | Self::Shell
            | Self::ShellValue
            | Self::NoGit
            | Self::Subcommand => Self::Command,
            Self::SubcommandValue | Self::Argument | Self::Unknown => Self::Unknown,
        }
    }

    /// The place at the end of a substitution. `around` is the place of the
    /// command around it. A group inside a non-git command without a literal
    /// `git` word returns to `NoGit`; a place that waits for a subcommand
    /// otherwise stays wide.
    fn closed(self, around: Option<Self>, group_has_git: bool) -> Self {
        if around == Some(Self::NoGit) && !group_has_git {
            return Self::NoGit;
        }
        match self {
            Self::Subcommand | Self::SubcommandValue | Self::Unknown => Self::Unknown,
            Self::Command
            | Self::Wrapper
            | Self::WrapperValue
            | Self::Shell
            | Self::ShellValue
            | Self::NoGit
            | Self::Argument => around.unwrap_or(self),
        }
    }
}

/// Transitions from `Place::Shell` (`sh`, `bash`, `dash`, `zsh`).
fn after_shell(word: &str) -> Place {
    if word == "-c" {
        return Place::Command;
    }
    if word == "-o" {
        return Place::ShellValue;
    }
    if word.starts_with('-') {
        return Place::Shell;
    }
    Place::NoGit
}

/// Transitions from `Place::Subcommand`.
fn after_subcommand(word: &str) -> Place {
    if is_plain_flag(word) {
        return Place::Subcommand;
    }
    if matches!(word, "-C" | "--work-tree" | "--git-dir") || VALUE_OPTIONS.contains(&word) {
        return Place::SubcommandValue;
    }
    if ARGUMENT_SUBCOMMANDS.contains(&word) {
        return Place::Argument;
    }
    Place::Unknown
}

/// Normalizes quotes, escapes, operators and substitutions for the loose pass.
fn normalize_loose(command: &str) -> String {
    let mut text = String::with_capacity(command.len());
    let mut in_backquote = false;
    for c in command.chars() {
        match c {
            '\'' | '"' | '\\' => {}
            ';' | '|' | '&' | '\n' => text.push_str(" ; "),
            '(' => text.push_str(" ( "),
            ')' => text.push_str(" ) "),
            '`' => {
                text.push_str(if in_backquote { " ) " } else { " $ ( " });
                in_backquote = !in_backquote;
            }
            _ => text.push(c),
        }
    }
    text
}

/// True when the basename of `word` holds a `$` expansion and can name `git`.
fn command_name_has_expansion(word: &str) -> bool {
    word.rsplit('/')
        .next()
        .is_some_and(|base| base.contains('$'))
}

/// True for a shell keyword or group delimiter that precedes a command name.
fn is_command_prefix(word: &str) -> bool {
    matches!(
        word,
        "{" | "}" | "!" | "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "eval"
    )
}

/// True for a wrapper command whose flags and assignments precede the wrapped
/// command name.
fn is_command_wrapper(word: &str) -> bool {
    let base = word.rsplit('/').next().unwrap_or(word);
    matches!(
        base,
        "env" | "command" | "exec" | "nohup" | "nice" | "time" | "sudo"
    )
}

/// True for a wrapper option whose value is the next word.
fn is_wrapper_value_option(word: &str) -> bool {
    matches!(word, "-u" | "-C" | "-S" | "-a" | "-n" | "-g")
}

/// True for a POSIX shell whose `-c` option runs a command string.
fn is_shell_command(word: &str) -> bool {
    let base = word.rsplit('/').next().unwrap_or(word);
    matches!(base, "sh" | "bash" | "dash" | "zsh")
}

/// True for a global flag of git with no value, such as `--no-pager`.
fn is_plain_flag(word: &str) -> bool {
    word.starts_with('-')
        && !word.contains(['=', '$'])
        && !matches!(word, "-C" | "--work-tree" | "--git-dir")
        && !VALUE_OPTIONS.contains(&word)
}

/// True for a variable assignment before a command, such as `NAME=value`.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

/// The loose pass: the kinds of write in a command with quotes, escapes or
/// expansions. An expansion as the command name counts as `git`. An expansion
/// after `git` counts as both kinds unless a subcommand in
/// `ARGUMENT_SUBCOMMANDS` came first.
fn loose_kinds(command: &str) -> Vec<WriteKind> {
    if !command.contains(['\'', '"', '\\', '$', '`']) {
        return Vec::new();
    }
    let text = normalize_loose(command);
    let mut kinds = Vec::new();
    let mut place = Place::Command;
    let mut group_has_git = false;
    let mut around = Vec::new();
    for word in text.split_whitespace() {
        place = match word {
            ";" => Place::Command,
            "(" => {
                around.push((place, group_has_git));
                group_has_git = false;
                place.opened()
            }
            ")" => {
                let outer = around.pop();
                let next = place.closed(outer.map(|(p, _)| p), group_has_git);
                if let Some((_, outer_has_git)) = outer {
                    group_has_git |= outer_has_git;
                }
                next
            }
            _ => {
                group_has_git |= is_git(word);
                kinds.extend_from_slice(place.kinds(word));
                place.after(word)
            }
        };
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(command: &str) -> Vec<WriteKind> {
        git_write(command).map_or_default(|write| write.kinds)
    }

    fn targets(command: &str) -> Vec<String> {
        git_write(command).map_or_default(|write| write.targets)
    }

    #[test]
    fn plain_writes_are_found() {
        assert_eq!(kinds("git commit -m x"), [WriteKind::Commit]);
        assert_eq!(kinds("git push origin main"), [WriteKind::Push]);
        assert_eq!(
            kinds("git add . && git commit -m x && git push"),
            [WriteKind::Commit, WriteKind::Push]
        );
    }

    #[test]
    fn global_options_before_the_subcommand_are_skipped() {
        for command in [
            "git -c user.name=x commit",
            "git -C dir commit",
            "git --no-pager commit",
            "git --git-dir=/x/.git commit",
            "git -c 'user.name=Jane Doe' push",
            "git \\\n  -C dir \\\n  commit -m x",
        ] {
            assert!(!kinds(command).is_empty(), "{command}");
        }
    }

    #[test]
    fn other_commands_are_not_writes() {
        for command in [
            "git status",
            "git log commit.txt",
            "git diff -- push.rs",
            "cargo test",
            "echo commit",
            "",
        ] {
            assert_eq!(git_write(command), None, "{command}");
        }
    }

    #[test]
    fn shell_forms_go_to_the_loose_pass() {
        for command in [
            "sh -c 'git commit -m x'",
            "eval \"git push\"",
            "g''it commit",
            "git $SUB",
            "git -C \"$(pwd)\" commit",
            "/usr/bin/git commit -m x",
            "/opt/homebrew/bin/git push",
            "x=git; $x commit",
        ] {
            assert!(!kinds(command).is_empty(), "{command}");
        }
    }

    #[test]
    fn a_quoted_write_after_a_plain_write_counts_too() {
        assert_eq!(
            kinds("git commit -m x && sh -c 'git push'"),
            [WriteKind::Commit, WriteKind::Push]
        );
    }

    #[test]
    fn targets_come_from_cd_and_the_location_options() {
        assert_eq!(targets("git -C a/b commit"), ["a/b"]);
        assert_eq!(targets("cd sub && git -C x commit"), ["sub/x"]);
        assert_eq!(targets("git -C /abs push"), ["/abs"]);
        assert_eq!(targets("git --work-tree=../w commit"), ["../w"]);
        assert_eq!(targets("git --git-dir ../w/.git commit"), ["../w"]);
        assert_eq!(targets("GIT_DIR=../w/.git git commit"), ["../w"]);
        assert_eq!(targets("GIT_WORK_TREE=../w git commit"), ["../w"]);
        // The word scan cannot read a quoted folder with a space. The loose
        // pass finds the write, and the session folder is the one check.
        assert!(targets("git -C 'a b' commit").is_empty());
        assert!(targets("git commit").is_empty());
    }

    #[test]
    fn a_git_dir_without_the_git_name_names_no_target() {
        assert_eq!(git_dir_parent("/x/repo.git"), None);
        assert_eq!(git_dir_parent(".git"), Some(".".to_owned()));
        assert_eq!(git_dir_parent("/.git/"), Some("/".to_owned()));
    }

    #[test]
    fn an_expansion_is_a_write_only_in_the_place_of_the_subcommand() {
        let cases: &[(&str, &[WriteKind])] = &[
            (r#"git diff "$BASE""#, &[]),
            ("git log $x", &[]),
            (r#"git --no-pager diff "$BASE"..HEAD"#, &[]),
            (r#"git show "$SHA":src/lib.rs"#, &[]),
            (r#"BASE=main; git merge-base "$BASE" HEAD"#, &[]),
            (r#"sh -c 'git diff "$BASE"'"#, &[]),
            (
                r#"git diff "$(git merge-base "$BASE" HEAD)" -- "$FILE""#,
                &[],
            ),
            (r#"[ "$(git rev-parse HEAD)" = "$SHA" ]"#, &[]),
            (r#"git commit -m "$MSG""#, &[WriteKind::Commit]),
            (r#"git push origin "$BRANCH""#, &[WriteKind::Push]),
            (
                r#"git diff "$BASE" && git commit -m x"#,
                &[WriteKind::Commit],
            ),
            ("git $SUB", &[WriteKind::Commit, WriteKind::Push]),
            ("git --no-pager $SUB", &[WriteKind::Commit, WriteKind::Push]),
            (
                r#"git -C "$DIR" status"#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git -c "user.name=Jane Doe" $SUB"#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git --git-dir="$(git rev-parse --git-dir)" $SUB"#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"NAME="$(git log -1)" $GIT $SUB"#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git frobnicate "$x""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            ("$GIT $SUB", &[WriteKind::Commit, WriteKind::Push]),
            (
                r#"git stash push "$f""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            ("($GIT $SUB)", &[WriteKind::Commit, WriteKind::Push]),
            (
                r#"git diff "$($GIT $SUB)""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git status "`$GIT $SUB`""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                "git -C `git rev-parse --show-toplevel` $SUB",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git diff "$($CMD)""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git commit -m "$($CMD)""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git diff "$(eval "$CMD")""#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                r#"git -"$FLAG" diff $SUB"#,
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (r#"cp "$(mktemp)" "$a" "$b""#, &[]),
            (r#"echo "($a) $b""#, &[]),
            (r#"test "$($BIN --version)" = "$EXPECTED""#, &[]),
            (r#"cp "$($MK)" "$dst""#, &[]),
            (r#"echo `$TOOL` "$x""#, &[]),
            ("awk '{ if ($3 > 5) print $1 }' f", &[]),
            (r#"curl -H "Authorization: $($TOKEN_CMD)" "$URL""#, &[]),
            ("env $(which git) commit", &[WriteKind::Commit]),
            (
                r#"git --git-dir="$(cd a; pwd)" commit"#,
                &[WriteKind::Commit],
            ),
            ("NAME=x $GIT commit", &[WriteKind::Commit]),
        ];
        for &(command, expected) in cases {
            assert_eq!(kinds(command), expected, "{command}");
        }
    }

    #[test]
    fn backticks_mid_word_expansions_and_wrappers_are_classified() {
        let cases: &[(&str, &[WriteKind])] = &[
            (
                r"git `printf '\x63ommit'` -am x",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                "git com`printf mit` -am x",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            ("`cat cmd` commit -am x", &[WriteKind::Commit]),
            (
                "rest=mit; git com$rest -am x",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                "rest=mit; git com${rest} -am x",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            (
                "git com$(printf mit) -am x",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            ("x=it; g$x commit -am x", &[WriteKind::Commit]),
            ("x=g; ${x}it commit -am x", &[WriteKind::Commit]),
            ("env $CMD commit -am x", &[WriteKind::Commit]),
            ("env -i FOO=1 $CMD commit -am x", &[WriteKind::Commit]),
            ("env -u FOO $CMD commit -am x", &[WriteKind::Commit]),
            ("command -p $CMD commit -am x", &[WriteKind::Commit]),
            ("command eval \"$CMD commit -am x\"", &[WriteKind::Commit]),
            ("exec $CMD commit -am x", &[WriteKind::Commit]),
            ("exec -a name $CMD commit -am x", &[WriteKind::Commit]),
            ("nice -n 10 $CMD commit -am x", &[WriteKind::Commit]),
            ("sudo -u bob $CMD commit -am x", &[WriteKind::Commit]),
            ("time { $CMD commit -am x; }", &[WriteKind::Commit]),
            ("sh -c '$CMD commit -am x'", &[WriteKind::Commit]),
            ("sh -c 'eval \"$CMD commit -am x\"'", &[WriteKind::Commit]),
            (r#"bash -c "$CMD commit -am x""#, &[WriteKind::Commit]),
            ("bash -c '{ $CMD commit -am x; }'", &[WriteKind::Commit]),
            ("bash -c '! $CMD commit -am x'", &[WriteKind::Commit]),
            (
                "bash -o pipefail -c '$CMD commit -am x'",
                &[WriteKind::Commit],
            ),
            (r#"eval "$CMD commit -am x""#, &[WriteKind::Commit]),
            ("{ $CMD commit -am x; }", &[WriteKind::Commit]),
            ("! $CMD commit -am x", &[WriteKind::Commit]),
            ("if true; then $CMD commit -am x; fi", &[WriteKind::Commit]),
            (
                "git -C dir com$rest -am x",
                &[WriteKind::Commit, WriteKind::Push],
            ),
            ("NAME=$FOO echo commit", &[]),
            (r#"sh -c 'echo "$HOME"'"#, &[]),
            (r#"eval "$(brew shellenv)""#, &[]),
            (r#"git diff "`git merge-base HEAD main`""#, &[]),
            (r#"git fetch origin "pull/$PR/head""#, &[]),
            (r#"git rebase "origin/$BASE""#, &[]),
            (r#"cd ~/git/app && bash "$SCRIPT" "$ARG""#, &[]),
            (r#"cd ~/git/app && ./target/$PROFILE/foo "$ARG""#, &[]),
            (r#"cd ~/git/app && eval "$(mise activate $SHELL)""#, &[]),
        ];
        for &(command, expected) in cases {
            assert_eq!(kinds(command), expected, "{command}");
        }
    }
}
