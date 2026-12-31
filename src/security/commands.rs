//! `command-injection`: outside data inside the script text of a shell, and
//! `unsafe-ffi`: C functions with no bounds check.

use ra_ap_syntax::AstNode;
use ra_ap_syntax::ast;

use crate::security::Rule;
use crate::security::flow::{Flow, arguments, variable};
use crate::security::scan::{Candidate, DigestUse, Scan};
use crate::security::value::Value;

/// The way that a shell takes its script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `sh -c <script> [arguments]`.
    Posix,
    /// `cmd /C <script>`: each later argument is part of the script.
    Cmd,
    /// `powershell -Command <script>`: the same.
    PowerShell,
}

/// The arguments that a shell command has so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shell {
    kind: Kind,
    /// True after `-c`, `/C` or `-Command`.
    flag: bool,
    /// True after the one script argument of a POSIX shell.
    script: bool,
}

/// Records the arguments that a statement adds to a command in a variable.
pub fn update(flow: &mut Flow<'_>, expr: &ast::Expr) {
    let mut base = expr.clone();
    while let ast::Expr::MethodCallExpr(call) = &base {
        let Some(receiver) = call.receiver() else {
            return;
        };
        base = receiver;
    }
    let is_shell = variable(&base)
        .and_then(|name| flow.var(&name))
        .is_some_and(|value| value.shell.is_some());
    if is_shell {
        let shell = shell_of(flow, expr);
        flow.update(&base, |value| Value { shell, ..value });
    }
}

/// The shell command that an expression builds.
pub fn shell_of(flow: &Flow<'_>, expr: &ast::Expr) -> Option<Shell> {
    match expr {
        ast::Expr::CallExpr(call) => new_shell(flow, call),
        ast::Expr::PathExpr(_) => flow.var(&variable(expr)?)?.shell,
        ast::Expr::RefExpr(inner) => shell_of(flow, &inner.expr()?),
        ast::Expr::ParenExpr(inner) => shell_of(flow, &inner.expr()?),
        ast::Expr::MethodCallExpr(call) => {
            let shell = shell_of(flow, &call.receiver()?)?;
            match added(call) {
                Some(args) => apply(shell, flow, &args, &mut |_| {}),
                None => Some(shell),
            }
        }
        _ => None,
    }
}

/// The start of a command with a shell as its program.
fn new_shell(flow: &Flow<'_>, call: &ast::CallExpr) -> Option<Shell> {
    let full = flow.callee(call)?;
    let command = full.ends_with(&["Command".to_owned(), "new".to_owned()]);
    let process = full
        .iter()
        .any(|name| matches!(name.as_str(), "process" | "async_process" | "tokio"));
    if !command || !process {
        return None;
    }
    let program = flow.eval(arguments(call).first()?).text?.text;
    let name = program.rsplit(['/', '\\']).next().unwrap_or(&program);
    let kind = match name.to_ascii_lowercase().as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ash" => Kind::Posix,
        "cmd" | "cmd.exe" => Kind::Cmd,
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => Kind::PowerShell,
        _ => return None,
    };
    Some(Shell {
        kind,
        flag: false,
        script: false,
    })
}

/// The arguments that a method adds to a command, or `None` for another method.
fn added(call: &ast::MethodCallExpr) -> Option<Vec<ast::Expr>> {
    let name = call.name_ref()?;
    let first = arguments(call).into_iter().next()?;
    match name.text() {
        "arg" | "raw_arg" => Some(vec![first]),
        "args" => {
            let mut list = first.clone();
            while let ast::Expr::RefExpr(inner) = &list {
                list = inner.expr()?;
            }
            match list {
                ast::Expr::ArrayExpr(array) => match array.kind() {
                    ast::ArrayExprKind::ElementList(items) => Some(items.collect()),
                    ast::ArrayExprKind::Repeat { .. } => Some(vec![first]),
                },
                _ => Some(vec![first]),
            }
        }
        _ => None,
    }
}

/// The command after the arguments `args`. `script` gets each script text. The
/// result is `None` when the shell runs a file or takes unknown flags.
fn apply(
    mut shell: Shell,
    flow: &Flow<'_>,
    args: &[ast::Expr],
    script: &mut dyn FnMut(&ast::Expr),
) -> Option<Shell> {
    for arg in args {
        if shell.flag {
            if !shell.script {
                script(arg);
            }
            shell.script = shell.kind == Kind::Posix;
            continue;
        }
        let text = flow.eval(arg).text?.text;
        let lower = text.to_ascii_lowercase();
        shell.flag = match shell.kind {
            Kind::Posix => text.starts_with('-') && !text.starts_with("--") && text.contains('c'),
            Kind::Cmd => matches!(lower.as_str(), "/c" | "/k"),
            Kind::PowerShell => matches!(lower.as_str(), "-command" | "-c" | "/c" | "/command"),
        };
        if shell.kind == Kind::Posix && !text.starts_with('-') {
            return None;
        }
    }
    Some(shell)
}

/// Checks the arguments that a method adds to a shell command.
pub fn method(scan: &mut Scan<'_>, flow: &Flow<'_>, call: &ast::MethodCallExpr) {
    let Some(args) = added(call) else {
        return;
    };
    let Some(shell) = call
        .receiver()
        .and_then(|receiver| shell_of(flow, &receiver))
    else {
        return;
    };
    let mut scripts = Vec::new();
    apply(shell, flow, &args, &mut |arg| scripts.push(arg.clone()));
    for arg in scripts {
        report(scan, &flow.eval(&arg), &arg, "a shell");
    }
}

/// C functions that write with no bound, so a long input overflows the buffer.
const UNBOUNDED: [&str; 8] = [
    "strcpy", "strcat", "stpcpy", "sprintf", "vsprintf", "gets", "scanf", "sscanf",
];

/// Checks a call of a C function or of a library loader.
pub fn call(scan: &mut Scan<'_>, flow: &Flow<'_>, call: &ast::CallExpr) {
    let Some(full) = flow.callee(call) else {
        return;
    };
    let first = full.first().map_or("", String::as_str);
    let last = full.last().map_or("", String::as_str);
    let args = arguments(call);
    let at = call.syntax().text_range().start();
    if first == "libc" && matches!(last, "system" | "popen") {
        if let Some(arg) = args.first() {
            report(scan, &flow.eval(arg), arg, &format!("`libc::{last}`"));
        }
    } else if first == "libc" && UNBOUNDED.contains(&last) {
        scan.found.push(Candidate {
            rule: Rule::UnsafeFfi,
            high: false,
            at,
            subject: last.to_owned(),
            message: format!("`libc::{last}` writes with no limit on the length."),
            origin: None,
            digest: DigestUse::default(),
            library: None,
        });
    } else if first == "libloading"
        && full.ends_with(&["Library".to_owned(), "new".to_owned()])
        && let Some(origin) = args.first().and_then(|arg| flow.eval(arg).taint)
    {
        scan.found.push(Candidate {
            rule: Rule::UnsafeFfi,
            high: false,
            at,
            subject: "Library::new".to_owned(),
            message: format!("The code loads a native library from {}.", origin.what),
            origin: Some(origin),
            digest: DigestUse::default(),
            library: None,
        });
    }
}

/// Reports a script that is not fixed. Outside data after fixed text is the
/// shape of an injection. A script that starts with outside data, such as an
/// editor command, can be the purpose of the program.
fn report(scan: &mut Scan<'_>, value: &Value, arg: &ast::Expr, sink: &str) {
    if value.fixed {
        return;
    }
    let after_text = value.composed
        && value
            .text
            .as_ref()
            .is_some_and(|text| !text.text.trim_start().starts_with('{'));
    let message = match &value.taint {
        Some(origin) if value.composed => {
            format!(
                "The script for {sink} contains {} with no quoting.",
                origin.what
            )
        }
        Some(origin) => format!("The script for {sink} is {}.", origin.what),
        None => format!("The script for {sink} is not a fixed text."),
    };
    scan.found.push(Candidate {
        rule: Rule::CommandInjection,
        high: value.taint.is_some() && after_text,
        at: arg.syntax().text_range().start(),
        subject: sink.trim_matches('`').to_owned(),
        message,
        origin: value.taint.clone(),
        digest: DigestUse::default(),
        library: None,
    });
}
