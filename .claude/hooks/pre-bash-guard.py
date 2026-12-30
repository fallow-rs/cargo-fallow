#!/usr/bin/env python3
"""Pre-Bash guard for cargo-fallow agent sessions.

Detection uses a quote-aware shell tokenizer that preserves operator versus
word distinctions, so quoted strings, heredocs, and ordinary arguments that
happen to mention `cargo fallow` or `&&` are never mistaken for live commands
or shell state changes.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

LIST_OPERATORS = {";", "&&", "||", "&", "\n"}
PIPE_OPERATORS = {"|", "|&"}
CONTROL_OPERATORS = LIST_OPERATORS | PIPE_OPERATORS | {"(", ")"}
CARGO_NOISY = {"build", "test", "clippy", "doc"}
BOUNDING_PAGERS = {"tail", "head", "less", "more", "wc", "grep", "rg"}
ENV_ASSIGN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
INSTALLED_PATH = re.compile(
    r"(?:/homebrew/bin|/usr/local/bin|/\.(?:cargo|bun|volta)/bin|/shims|/mise/installs/.+)/cargo-fallow$"
)
VERSION_FLAGS = {"--version", "-V", "-v"}
CD_OPTIONS = {"--", "-L", "-P"}
SCRATCH_FOLDER = ".plans"
VARIABLE = re.compile(r"\$(?:\{(\w+)\}|(\w+))")
MKTEMP = re.compile(r"^\$\(mktemp -d(?: (?P<template>[^-\s)][^\s)]*))?\)(?P<rest>[^\s;]*)")
SKIP_FLAG = "SKIP_CARGO_FALLOW_AGENT_GUARD=1"
GIT_OVERRIDE_VARS = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR")


@dataclass(frozen=True)
class Token:
    text: str
    is_operator: bool


def strip_heredocs(command: str) -> str:
    """Remove heredoc bodies while keeping the remainder of the opening line."""
    lines = command.splitlines(keepends=True)
    result: list[str] = []
    index = 0
    heredoc_open = re.compile(
        r"<<-?[ \t]*(?:'([^'\n]+)'|\"([^\"\n]+)\"|([^\s;&|()<>'\"]+))"
    )

    def find_heredocs(line: str) -> list[tuple[int, int, str]]:
        found: list[tuple[int, int, str]] = []
        quote: str | None = None
        i = 0
        length = len(line)
        while i < length:
            ch = line[i]
            if quote is None and ch == "\\" and i + 1 < length:
                i += 2
                continue
            if quote is None and ch in {"'", '"'}:
                quote = ch
                i += 1
                continue
            if quote == ch:
                quote = None
                i += 1
                continue
            if quote is None and ch == "#":
                break
            if quote is None and line[i : i + 2] == "<<" and line[i : i + 3] != "<<<":
                match = heredoc_open.match(line, i)
                if match:
                    delim = match.group(1) or match.group(2) or match.group(3)
                    found.append((match.start(), match.end(), delim))
                    i = match.end()
                    continue
            i += 1
        return found

    while index < len(lines):
        line = lines[index]
        matches = find_heredocs(line)
        if not matches:
            result.append(line)
            index += 1
            continue
        cleaned = line
        for start, end, _ in reversed(matches):
            cleaned = cleaned[:start] + cleaned[end:]
        result.append(cleaned)
        index += 1
        for _, _, delimiter in matches:
            while index < len(lines):
                candidate = lines[index].rstrip("\r\n").lstrip("\t ")
                index += 1
                if candidate == delimiter:
                    break
    return "".join(result)


def tokenize(command: str) -> list[Token] | None:
    """Tokenize a POSIX shell command, distinguishing unquoted operators from words."""
    text = strip_heredocs(command)
    tokens: list[Token] = []
    buf: list[str] = []
    in_word = False
    quote: str | None = None
    index = 0
    length = len(text)

    def flush() -> None:
        nonlocal in_word
        if in_word:
            tokens.append(Token("".join(buf), False))
            buf.clear()
            in_word = False

    while index < length:
        ch = text[index]
        if quote == "'":
            if ch == "'":
                quote = None
            else:
                buf.append(ch)
            index += 1
            continue

        if quote == '"':
            if ch == '"':
                quote = None
                index += 1
            elif ch == "\\" and index + 1 < length and text[index + 1] in {'"', "\\", "$", "`", "\n"}:
                if text[index + 1] != "\n":
                    buf.append(text[index + 1])
                index += 2
            else:
                buf.append(ch)
                index += 1
            continue

        if ch == "\\" and index + 1 < length:
            if text[index + 1] != "\n":
                buf.append(text[index + 1])
                in_word = True
            index += 2
            continue

        if ch in {"'", '"'}:
            quote = ch
            in_word = True
            index += 1
            continue

        if ch == "#" and not in_word:
            while index < length and text[index] != "\n":
                index += 1
            continue

        if ch in {" ", "\t", "\r"}:
            flush()
            index += 1
            continue

        if ch == "\n":
            flush()
            tokens.append(Token("\n", True))
            index += 1
            continue

        if ch == "$" and index + 1 < length and text[index + 1] == "(":
            # Keep `$(...)` intact inside the current word (for example `d=$(mktemp -d)`).
            depth = 1
            buf.append("$(")
            in_word = True
            index += 2
            while index < length and depth > 0:
                inner = text[index]
                buf.append(inner)
                if inner == "(":
                    depth += 1
                elif inner == ")":
                    depth -= 1
                index += 1
            continue

        two = text[index : index + 2]
        if two in {"&&", "||", "|&"}:
            flush()
            tokens.append(Token(two, True))
            index += 2
            continue

        # Keep `&>` / `&>>` and `>&` / `<&` (e.g. `2>&1`) as redirection words,
        # not background `&` control operators.
        if two == "&>":
            buf.append(two)
            in_word = True
            index += 2
            continue
        if ch == "&" and buf and buf[-1] in {">", "<"}:
            buf.append(ch)
            in_word = True
            index += 1
            continue

        if ch in {";", "|", "&", "(", ")"}:
            flush()
            tokens.append(Token(ch, True))
            index += 1
            continue

        buf.append(ch)
        in_word = True
        index += 1

    if quote is not None:
        return None
    flush()
    return tokens


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except json.JSONDecodeError:
        return 0

    if payload.get("tool_name") != "Bash":
        return 0

    command = str(payload.get("tool_input", {}).get("command", "") or "")
    if not command or SKIP_FLAG in command:
        return 0

    cwd = Path(str(payload.get("cwd") or os.getcwd())).resolve()
    repo = find_repo_root(cwd)
    if repo is None:
        return 0

    tokens = tokenize(command)
    if tokens is None:
        return 0

    if runs_foreign_cargo_fallow(tokens, cwd):
        deny(
            "This command runs an installed `cargo fallow` or `cargo-fallow` on this checkout. "
            "Use `cargo run --bin cargo-fallow --` (builds if needed) or "
            "`./target/debug/cargo-fallow`. To compare with another build, run a saved copy by "
            "its path (for example `.plans/<task>/cargo-fallow-base`), or target a project "
            "outside this checkout with `cd` or `--manifest-path`. Set "
            "`SKIP_CARGO_FALLOW_AGENT_GUARD=1` only to run the installed binary on this checkout "
            "on purpose."
        )
        return 0

    if uses_unbounded_cargo(tokens):
        deny(
            "Redirect full cargo output to a log and return only the tail, for example "
            "`cargo test --all-targets --locked > /tmp/cargo-fallow-test.log 2>&1; "
            "tail -80 /tmp/cargo-fallow-test.log`."
        )
        return 0

    return 0


def clean_git_env() -> dict[str, str]:
    env = dict(os.environ)
    for var in GIT_OVERRIDE_VARS:
        env.pop(var, None)
    return env


def find_repo_root(cwd: Path) -> Path | None:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "--show-toplevel"],
            cwd=cwd,
            env=clean_git_env(),
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return None

    root = Path(out).resolve()
    # Gate on a tracked file unique to this repository so the guard stays off
    # in unrelated repositories.
    if (root / "skills" / "cargo-fallow" / "SKILL.md").is_file():
        return root
    return None


def strip_env(words: list[str]) -> list[str]:
    index = 0
    while index < len(words) and ENV_ASSIGN.match(words[index]):
        index += 1
    return words[index:]


def is_cargo_fallow_subcommand(words: list[str]) -> int | None:
    """Return index of `fallow` subcommand inside command words starting with `cargo`."""
    if not words or Path(words[0]).name != "cargo":
        return None
    cursor = 1
    while cursor < len(words):
        if words[cursor].startswith("+"):
            cursor += 1
            continue
        return cursor if words[cursor] == "fallow" else None
    return None


def is_foreign_binary(word: str) -> bool:
    return Path(word).name == "cargo-fallow" and not is_local_target(word)


def runs_foreign_cargo_fallow(tokens: list[Token], cwd: Path) -> bool:
    """Whether any command in `tokens` runs an installed cargo-fallow on this checkout."""
    shell = ShellState(cwd)
    segment: list[str] = []

    def check_segment(words: list[str]) -> bool:
        if not words:
            return False
        cursor = 0
        while cursor < len(words) and ENV_ASSIGN.match(words[cursor]):
            shell.assign(words[cursor])
            cursor += 1
        argv = words[cursor:]
        if not argv:
            return False
        cmd = argv[0]
        if cmd == "cd":
            shell.change_directory(argv[1:])
            return False
        if cmd in {"pushd", "popd"}:
            shell.directory = None
            return False
        subcommand_index = is_cargo_fallow_subcommand(argv)
        if subcommand_index is not None:
            return analyzes_checkout(
                argv[0], argv[subcommand_index + 1 :], shell, is_cargo_subcommand=True
            )
        if is_foreign_binary(cmd):
            return analyzes_checkout(cmd, argv[1:], shell, is_cargo_subcommand=False)
        return False

    for token in tokens:
        if token.is_operator:
            if check_segment(segment):
                return True
            segment.clear()
            if token.text == "(":
                shell.push_subshell()
            elif token.text == ")":
                shell.pop_subshell()
            continue
        segment.append(token.text)

    return check_segment(segment)


def analyzes_checkout(
    executable: str,
    arguments: list[str],
    shell: "ShellState",
    *,
    is_cargo_subcommand: bool,
) -> bool:
    if arguments and arguments[0] in VERSION_FLAGS:
        return False
    if not is_cargo_subcommand and names_saved_build(executable, shell):
        return False
    return any(
        directory is None or is_guarded(directory)
        for directory in analyzed_directories(arguments, shell)
    )


def analyzed_directories(arguments: list[str], shell: "ShellState") -> list[Path | None]:
    """Return the directory targeted by `--manifest-path`, or the working directory."""
    for position, argument in enumerate(arguments):
        value = arguments[position + 1] if position + 1 < len(arguments) else ""
        if argument.startswith("--manifest-path="):
            return [manifest_dir(shell.resolve(argument.removeprefix("--manifest-path=")))]
        if argument == "--manifest-path":
            return [manifest_dir(shell.resolve(value))]
    return [shell.directory]


def manifest_dir(path: Path | None) -> Path | None:
    if path is None:
        return None
    return path.parent if path.name == "Cargo.toml" else path


def names_saved_build(executable: str, shell: "ShellState") -> bool:
    """Whether `executable` points to a saved binary outside PATH and package-manager bins."""
    if "/" not in executable or INSTALLED_PATH.search(executable):
        return False
    path = shell.resolve(executable)
    if path is None:
        return True
    search_path = os.environ.get("PATH", "").split(os.pathsep)
    if INSTALLED_PATH.search(str(path)) or str(path.parent) in search_path:
        return False
    return True


def is_guarded(directory: Path) -> bool:
    """Whether `directory` holds code of this repository, not a scratch project."""
    while not directory.is_dir():
        parent = directory.parent
        if parent == directory:
            return False
        directory = parent
    root = find_repo_root(directory)
    if root is None:
        return False
    resolved = directory.resolve()
    if not resolved.is_relative_to(root):
        return False
    return SCRATCH_FOLDER not in resolved.relative_to(root).parts[:1]


class ShellState:
    """Track the working directory across command-position `cd`, subshells, and variables."""

    def __init__(self, cwd: Path) -> None:
        self.directory: Path | None = cwd
        self.variables: dict[str, str | None] = {"HOME": str(Path.home()), "PWD": str(cwd)}
        self.subshells: list[Path | None] = []

    def push_subshell(self) -> None:
        self.subshells.append(self.directory)

    def pop_subshell(self) -> None:
        self.directory = self.subshells.pop() if self.subshells else None

    def assign(self, word: str) -> None:
        name, value = word.split("=", 1)
        self.variables[name] = self.expand(value)

    def change_directory(self, words: list[str]) -> None:
        target = next((word for word in words if word not in CD_OPTIONS), "")
        self.directory = None if target == "-" else self.resolve(target)

    def resolve(self, text: str) -> Path | None:
        path = self.expand(text)
        if not path:
            return None
        if path.startswith("/"):
            return Path(path)
        return self.directory / path if self.directory is not None else None

    def expand(self, text: str) -> str | None:
        """Expand known variables, `~`, and `mktemp -d`. None for unknown expansions."""
        mktemp = MKTEMP.match(text)
        if mktemp:
            template = mktemp["template"] or tempfile.gettempdir() + "/cargo-fallow-guard"
            text = template + mktemp["rest"]
        if text == "~" or text.startswith("~/"):
            text = "$HOME" + text[1:]
        unknown = False

        def substitute(match: re.Match[str]) -> str:
            nonlocal unknown
            value = self.variables.get(match[1] or match[2])
            unknown = unknown or value is None
            return value or ""

        text = VARIABLE.sub(substitute, text)
        return None if unknown or re.search(r"[$`*?]", text) else text


def is_local_target(executable: str) -> bool:
    normalized = executable.replace("\\", "/")
    return (
        normalized.startswith("./target/")
        or normalized.startswith("target/")
        or "/target/" in normalized
    )


def has_stdout_file_redirect(words: list[str]) -> bool:
    """True when `words` redirects stdout (fd 1 or &>) to a file, ignoring `2>&1` / `1>&2`."""
    for index, word in enumerate(words):
        if re.match(r"^(?:1?>|1?>>|&>|&>>)$", word):
            target = words[index + 1] if index + 1 < len(words) else ""
            if target and not target.startswith("&"):
                return True
        elif re.match(r"^(?:1?>|1?>>|&>|&>>)(?!&)", word):
            return True
    return False


def is_noisy_cargo(words: list[str]) -> bool:
    argv = strip_env(words)
    if not argv or Path(argv[0]).name != "cargo":
        return False
    cursor = 1
    while cursor < len(argv) and argv[cursor].startswith("+"):
        cursor += 1
    if cursor >= len(argv) or argv[cursor] not in CARGO_NOISY:
        return False
    return "--all-targets" in argv[cursor + 1 :] or "--workspace" in argv[cursor + 1 :]


def uses_unbounded_cargo(tokens: list[Token]) -> bool:
    """Evaluate stdout bounding per pipeline, not across the entire command line."""
    pipelines: list[list[list[str]]] = []
    current_pipeline: list[list[str]] = []
    current_cmd: list[str] = []

    def finish_cmd() -> None:
        if current_cmd:
            current_pipeline.append(list(current_cmd))
            current_cmd.clear()

    def finish_pipeline() -> None:
        finish_cmd()
        if current_pipeline:
            pipelines.append(list(current_pipeline))
            current_pipeline.clear()

    for token in tokens:
        if token.is_operator:
            if token.text in PIPE_OPERATORS:
                finish_cmd()
            else:
                finish_pipeline()
        else:
            current_cmd.append(token.text)
    finish_pipeline()

    for pipeline in pipelines:
        if not any(is_noisy_cargo(cmd) for cmd in pipeline):
            continue
        last_argv = strip_env(pipeline[-1])
        bounded_by_pager = bool(last_argv) and Path(last_argv[0]).name in BOUNDING_PAGERS
        bounded_by_redirect = any(has_stdout_file_redirect(cmd) for cmd in pipeline)
        if not (bounded_by_pager or bounded_by_redirect):
            return True
    return False


def deny(reason: str) -> None:
    print(
        json.dumps(
            {
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            }
        ),
        flush=True,
    )


if __name__ == "__main__":
    raise SystemExit(main())
