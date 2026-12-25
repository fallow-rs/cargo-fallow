//! Check that each documented `cargo fallow` command uses valid subcommands,
//! flags and option values.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn documents() -> Vec<PathBuf> {
    let root = Path::new(ROOT);
    let mut files = vec![
        root.join("README.md"),
        root.join("CONTRIBUTING.md"),
        root.join("action/README.md"),
        root.join("skills/cargo-fallow/SKILL.md"),
    ];
    let mut docs: Vec<PathBuf> = fs::read_dir(root.join("docs"))
        .expect("read docs/")
        .filter_map(|entry| {
            let path = entry.expect("read docs/ entry").path();
            (path.extension().and_then(|ext| ext.to_str()) == Some("md")).then_some(path)
        })
        .collect();
    docs.sort();
    files.extend(docs);
    files
}

fn push_command(found: &mut Vec<(usize, Vec<String>)>, line_no: usize, line: &str) {
    if let Some(args) = parse_command_line(line) {
        found.push((line_no, args));
    }
}

fn flush_pending(found: &mut Vec<(usize, Vec<String>)>, pending: &mut Option<(usize, String)>) {
    if let Some((start, buf)) = pending.take() {
        push_command(found, start, &buf);
    }
}

fn consume_shell_line(
    found: &mut Vec<(usize, Vec<String>)>,
    pending: &mut Option<(usize, String)>,
    line_no: usize,
    trimmed: &str,
) {
    if let Some((start, mut buf)) = pending.take() {
        buf.push(' ');
        if let Some(rest) = trimmed.strip_suffix('\\') {
            buf.push_str(rest.trim_end());
            *pending = Some((start, buf));
        } else {
            buf.push_str(trimmed);
            push_command(found, start, &buf);
        }
        return;
    }
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return;
    }
    if let Some(rest) = trimmed.strip_suffix('\\') {
        *pending = Some((line_no, rest.trim_end().to_owned()));
    } else {
        push_command(found, line_no, trimmed);
    }
}

fn commands(text: &str) -> Vec<(usize, Vec<String>)> {
    let mut found = Vec::new();
    let mut in_shell_block = false;
    let mut pending: Option<(usize, String)> = None;

    for (index, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            if in_shell_block {
                flush_pending(&mut found, &mut pending);
                in_shell_block = false;
            } else {
                in_shell_block = matches!(fence.trim(), "bash" | "sh");
            }
            continue;
        }
        if in_shell_block {
            consume_shell_line(&mut found, &mut pending, index + 1, trimmed);
        }
    }

    found
}

fn parse_command_line(line: &str) -> Option<Vec<String>> {
    let tokens = tokenize_shell(line);
    if tokens.first().map(String::as_str) != Some("cargo")
        || tokens.get(1).map(String::as_str) != Some("fallow")
    {
        return None;
    }
    Some(tokens[1..].to_vec())
}

fn read_quoted(chars: &mut std::str::Chars<'_>, quote: char, current: &mut String) {
    while let Some(ch) = chars.next() {
        if ch == quote {
            return;
        }
        if quote == '"'
            && ch == '\\'
            && let Some(next) = chars.next()
        {
            current.push(next);
        } else {
            current.push(ch);
        }
    }
}

fn tokenize_shell(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' => read_quoted(&mut chars, ch, &mut current),
            '#' if current.is_empty() => break,
            '|' | '>' | '<' | ';' | '&' => break,
            c if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[test]
fn each_documented_command_parses() {
    let root = Path::new(ROOT);
    let mut count = 0usize;
    let mut refused = Vec::new();

    for path in documents() {
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let text = fs::read_to_string(&path).expect("read documentation file");
        for (line, mut args) in commands(&text) {
            count += 1;
            args.push("--help".to_owned());
            let output = Command::cargo_bin("cargo-fallow")
                .expect("locate cargo-fallow binary")
                .args(&args)
                .output()
                .expect("run cargo-fallow --help");
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                refused.push(format!(
                    "{}:{}: cargo {} -> {}\n{}",
                    rel.display(),
                    line,
                    args.join(" "),
                    output.status,
                    stderr.trim()
                ));
            }
        }
    }

    assert!(
        count > 40,
        "expected more than 40 documented commands, found {count}"
    );
    assert!(
        refused.is_empty(),
        "documented commands failed to parse:\n{}",
        refused.join("\n\n")
    );
}
