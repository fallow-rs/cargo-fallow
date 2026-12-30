//! The values of one function body: where a value comes from, which text it
//! holds and whether it is a secret.
//!
//! The analysis reads one body in source order and keeps one [`Value`] for
//! each variable in scope. A call of an unknown function gives an unknown
//! value, so a missing fact never makes a finding more certain.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

use ra_ap_syntax::ast::{self, HasArgList, HasName, LiteralKind};
use ra_ap_syntax::{AstNode, AstToken, SyntaxNode, TextRange, TextSize, WalkEvent};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::attrs::plain_name;
use crate::security::commands::Shell;
use crate::security::names::{Rank, is_password, rank};
use crate::security::places::{
    Access, access, appends, borrowed, empty_places, fills_empty, has_index, lent_places,
    macro_places, removes,
};
use crate::structure::imports::Names;

/// A text in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// The text. A `format!` text keeps its placeholders.
    pub text: String,
    /// The offset of the literal.
    pub at: TextSize,
}

/// A place where data enters the function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// What the source is, for example `an environment variable`. The text
    /// never holds a value of the code, because the value can be a secret.
    pub what: String,
    /// The offset of the source.
    pub at: TextSize,
}

/// A random generator that is not a secure one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generator {
    /// The path of the generator.
    pub name: String,
    /// True when a person can always predict the output. A secure generator
    /// with a fixed seed can make test data on purpose.
    pub predictable: bool,
}

/// What the analysis knows about one value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Value {
    /// The outside source of the value.
    pub taint: Option<Origin>,
    /// The generator of the value, when it is not a secure one.
    pub weak_random: Option<Generator>,
    /// The name that says that the value is a secret.
    pub secret: Option<String>,
    /// True when the value with the name in `secret` comes from a parameter or
    /// an outside source. A value can have a fixed text with the name of a
    /// secret next to other data, and that text is no password of a person.
    pub secret_is_given: bool,
    /// True for a variable with no value yet, and for an empty text.
    pub unset: bool,
    /// The text of the value.
    pub text: Option<Text>,
    /// True when the value has fixed text next to an outside or unknown part.
    pub composed: bool,
    /// True when no outside part can change the meaning of the value: a
    /// literal, a number or a quoted text.
    pub fixed: bool,
    /// True when a parameter or an outside source of the function gives the
    /// value, or a part of it. A text of the program is never the password of
    /// a person.
    pub at_run_time: bool,
    /// The hash object that the value is: the index of its candidate.
    pub hasher: Option<usize>,
    /// The shell command that the value is.
    pub shell: Option<Shell>,
}

impl Value {
    /// A value that the function gets when it runs.
    fn given() -> Self {
        Self {
            at_run_time: true,
            ..Self::default()
        }
    }

    fn fixed() -> Self {
        Self {
            fixed: true,
            ..Self::default()
        }
    }

    /// The value of a variable before its first assignment.
    pub fn unset() -> Self {
        Self {
            unset: true,
            ..Self::default()
        }
    }

    /// The value of a text that is empty.
    fn empty() -> Self {
        Self {
            unset: true,
            ..Self::fixed()
        }
    }

    /// How much the value looks like the password of a person.
    fn evidence(&self) -> (bool, bool, bool) {
        let name = self.secret.as_deref();
        (
            name.is_some() && self.secret_is_given,
            name.is_some_and(is_password),
            name.is_some(),
        )
    }

    /// The value with a part of each of the two.
    pub fn with(self, other: Self) -> Self {
        let from_other = other.evidence() > self.evidence();
        let (secret, secret_is_given) = if from_other {
            (other.secret, other.secret_is_given)
        } else {
            (self.secret, self.secret_is_given)
        };
        Self {
            taint: self.taint.or(other.taint),
            weak_random: self.weak_random.or(other.weak_random),
            secret,
            secret_is_given,
            unset: false,
            text: None,
            composed: self.composed || other.composed,
            fixed: self.fixed && other.fixed,
            at_run_time: self.at_run_time || other.at_run_time,
            hasher: None,
            shell: None,
        }
    }

    /// The value that is one of the two. A fact that makes a password hash
    /// more certain must hold on both ways.
    pub fn or(self, other: Self) -> Self {
        if self.unset {
            return other;
        }
        if other.unset {
            return self;
        }
        // One API key is enough to say that the value is not always a password.
        let secret = match (self.secret, other.secret) {
            (Some(one), Some(name)) if is_password(&one) => Some(name),
            (one, Some(_)) => one,
            (_, None) => None,
        };
        Self {
            secret,
            secret_is_given: self.secret_is_given && other.secret_is_given,
            unset: false,
            text: self.text.filter(|text| other.text.as_ref() == Some(text)),
            fixed: self.fixed && other.fixed,
            at_run_time: self.at_run_time && other.at_run_time,
            hasher: self.hasher.filter(|_| self.hasher == other.hasher),
            shell: self.shell.filter(|_| self.shell == other.shell),
            taint: self.taint.or(other.taint),
            weak_random: self.weak_random.or(other.weak_random),
            composed: self.composed || other.composed,
        }
    }

    /// The value after a function that can write anything into it.
    pub fn overwritten(self) -> Self {
        Self {
            taint: self.taint,
            weak_random: self.weak_random,
            composed: self.composed,
            hasher: self.hasher,
            shell: self.shell,
            ..Self::default()
        }
    }

    /// The value under a name that can say that it is a secret.
    fn named(mut self, name: &str) -> Self {
        if self.secret.is_none() {
            self.secret = secret_name(name);
            self.secret_is_given = self.secret.is_some() && self.at_run_time;
        }
        self
    }

    /// The value of a field that the code did not write.
    fn field(self, name: &str) -> Self {
        let value = Self {
            taint: self.taint,
            at_run_time: self.at_run_time,
            ..Self::default()
        };
        value.named(name)
    }

    /// The value without its text, for a step that keeps the origin only.
    fn without_text(self) -> Self {
        Self { text: None, ..self }
    }

    /// The name of the secret in the value, when the value can be the
    /// password of a person.
    pub fn person_secret(self) -> Option<String> {
        self.secret.filter(|_| self.secret_is_given)
    }
}

/// Methods whose result holds the data of the receiver.
const KEEPS: [&str; 59] = [
    "as_bytes",
    "as_c_str",
    "as_deref",
    "as_mut",
    "as_os_str",
    "as_path",
    "as_ptr",
    "as_ref",
    "as_slice",
    "as_str",
    "as_encoded_bytes",
    "borrow",
    "bytes",
    "chars",
    "clone",
    "cloned",
    "collect",
    "concat",
    "context",
    "copied",
    "expect",
    "expose_secret",
    "filter",
    "first",
    "get",
    "into",
    "into_boxed_str",
    "into_bytes",
    "into_inner",
    "into_iter",
    "into_owned",
    "into_string",
    "iter",
    "join",
    "last",
    "lines",
    "lock",
    "map_err",
    "next",
    "nth",
    "ok",
    "ok_or",
    "ok_or_else",
    "rev",
    "skip",
    "split",
    "split_whitespace",
    "take",
    "to_lowercase",
    "to_owned",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "to_vec",
    "trim",
    "unwrap",
    "unwrap_or_default",
    "with_context",
];
/// Methods whose result is what their function makes of the receiver.
const TRANSFORMS: [&str; 4] = ["and_then", "filter_map", "flat_map", "map"];
/// Methods whose result keeps the exact text of the receiver.
const KEEPS_TEXT: [&str; 12] = [
    "as_bytes",
    "as_ref",
    "as_str",
    "clone",
    "expect",
    "into",
    "to_owned",
    "to_string",
    "unwrap",
    "into_bytes",
    "to_vec",
    "borrow",
];
/// Methods whose result cannot hold shell syntax or a secret.
const CLEANS: [&str; 17] = [
    "parse",
    "len",
    "is_empty",
    "is_ok",
    "is_err",
    "is_some",
    "is_none",
    "contains",
    "starts_with",
    "ends_with",
    "eq",
    "eq_ignore_ascii_case",
    "count",
    "exists",
    "is_file",
    "is_dir",
    "quoted",
];
/// Functions and constructors that give their one argument, or a wrapper of it.
const WRAPS: [&str; 15] = [
    "Some",
    "Ok",
    "String::from",
    "CString::new",
    "PathBuf::from",
    "OsString::from",
    "Path::new",
    "Box::new",
    "OsStr::new",
    "Cow::from",
    "Url::parse",
    "Uri::from_static",
    "str::from_utf8",
    "from_utf8_lossy",
    "mem::take",
];
/// Functions that quote a text for a shell.
const QUOTES: [&str; 6] = [
    "quote",
    "try_quote",
    "escape",
    "escape_shell",
    "join",
    "try_join",
];

/// The macros whose arguments are expressions, so that a call with the same
/// text has the same meaning for the analysis.
pub const EXPRESSION_MACROS: [&str; 11] = [
    "format",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "panic",
    "format_args",
    "assert",
    "assert_eq",
];

/// The work that the analysis of one function can do: the bytes of the
/// statements that it reads, and [`EVAL_WORK`] for each expression. It reads a
/// nested closure again for each closure around it, so without a limit the time
/// doubles with each level. After the limit, each value is unknown.
const MAX_WORK: usize = 4_000_000;
/// The work for the value of one expression.
const EVAL_WORK: usize = 16;

/// The variables of one function body.
pub struct Flow<'a> {
    /// The names of the file.
    pub names: &'a Names,
    /// The string constants of the file.
    pub consts: &'a FxHashMap<String, Text>,
    /// The variables around this scope, for the value of a nested expression.
    outer: Option<&'a Self>,
    /// The key of each name in scope. Each variable has its own key, so a
    /// variable that hides another one does not share its value.
    keys: FxHashMap<String, String>,
    /// The number of the keys in the function.
    key_count: Rc<Cell<usize>>,
    /// The place behind each variable that holds a `&mut`, by key. A write
    /// through the reference is a write to the place.
    links: FxHashMap<String, String>,
    /// The value of each variable, and of each field that the code writes, by
    /// key. The key of a field is for example `user#1.password`.
    vars: FxHashMap<String, Value>,
    /// The keys in `vars` that are fields.
    fields: BTreeSet<String>,
    /// What the open scopes changed, in order.
    changes: Vec<Change>,
    /// The start in `changes` of each open scope.
    scopes: Vec<usize>,
    /// The new values from each branch so far, for each open `if` and `match`.
    branches: Vec<Vec<FxHashMap<String, Value>>>,
    /// The values at each `return` of each open closure and `async` block.
    returns: Vec<Vec<(String, Value)>>,
    /// The places that the open statement gives to a function as `&mut`.
    lent: Vec<String>,
    /// The values of the expressions that must not be read again, by place: a
    /// `take`, which leaves an empty variable, and the input of a `match`.
    recorded: FxHashMap<TextRange, Value>,
    /// What is left of [`MAX_WORK`] for the function.
    work: Rc<Cell<usize>>,
}

/// How the code after a scope can come from the scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The scope always runs.
    Always,
    /// The code after the scope can also run without the scope.
    Maybe,
    /// The scope is one branch of the last [`Flow::fork`].
    Branch,
    /// The scope leaves the function, so nothing in it changes the code after it.
    Never,
}

/// One change of a variable in an open scope.
enum Change {
    /// A new variable with the name, its key, and the key that the name had.
    Bound(String, String, Option<String>),
    /// The variable with the key got a new value. This is the old one.
    Updated(String, Value),
}

impl<'a> Flow<'a> {
    /// The start of a function. A parameter with the type of a web extractor
    /// holds outside data.
    pub fn new(
        names: &'a Names,
        consts: &'a FxHashMap<String, Text>,
        function: Option<&ast::Fn>,
    ) -> Self {
        let mut flow = Self {
            names,
            consts,
            outer: None,
            keys: FxHashMap::default(),
            key_count: Rc::default(),
            links: FxHashMap::default(),
            vars: FxHashMap::default(),
            fields: BTreeSet::new(),
            changes: Vec::new(),
            scopes: Vec::new(),
            branches: Vec::new(),
            returns: Vec::new(),
            lent: Vec::new(),
            recorded: FxHashMap::default(),
            work: Rc::new(Cell::new(MAX_WORK)),
        };
        let params = function
            .and_then(ast::Fn::param_list)
            .into_iter()
            .flat_map(|list| list.params());
        for param in params {
            let Some(pat) = param.pat() else {
                continue;
            };
            let mut value = Value::given();
            flow.bind(&pat, &value);
            let Some(ast::Type::PathType(ty)) = param.ty() else {
                continue;
            };
            let full = ty.path().map_or_default(|path| names.resolve(&path));
            let web = matches!(full.first().map(String::as_str), Some("axum" | "actix_web"));
            let extractor = matches!(
                full.last().map(String::as_str),
                Some("Query" | "Path" | "Json" | "Form" | "RawQuery")
            );
            if web && extractor {
                value.taint = Some(Origin {
                    what: format!("the request data of `{}`", full.join("::")),
                    at: param.syntax().text_range().start(),
                });
                flow.bind(&pat, &value);
            }
        }
        flow
    }

    /// A scope inside this one, for the value of one expression.
    fn child(&self) -> Flow<'_> {
        Flow {
            names: self.names,
            consts: self.consts,
            outer: Some(self),
            keys: FxHashMap::default(),
            key_count: Rc::clone(&self.key_count),
            links: FxHashMap::default(),
            vars: FxHashMap::default(),
            fields: BTreeSet::new(),
            changes: Vec::new(),
            scopes: Vec::new(),
            branches: Vec::new(),
            returns: Vec::new(),
            lent: Vec::new(),
            recorded: FxHashMap::default(),
            work: Rc::clone(&self.work),
        }
    }

    /// Counts the work for the statements in `node`.
    fn can_read(&self, node: &SyntaxNode) -> bool {
        self.can_work(node.text_range().len().into())
    }

    /// Counts some work. False when the function has no work left.
    fn can_work(&self, size: usize) -> bool {
        let left = self.work.get().checked_sub(size);
        self.work.set(left.unwrap_or(0));
        left.is_some()
    }

    /// Starts a scope of the body.
    pub fn open(&mut self) {
        self.scopes.push(self.changes.len());
    }

    /// Gives each name of the last scope back to the variable that it hides.
    /// The result has the outer variables that the scope changed, each with its
    /// value before the scope.
    fn unwind(&mut self) -> Vec<(String, Value)> {
        let start = self.scopes.last().copied().unwrap_or(0);
        let mut changed: FxHashMap<String, Value> = FxHashMap::default();
        let mut ended: FxHashSet<String> = FxHashSet::default();
        for change in self.changes.drain(start..).rev() {
            match change {
                Change::Bound(name, key, hidden) => {
                    self.vars.remove(&key);
                    match hidden {
                        Some(hidden) => self.keys.insert(name, hidden),
                        None => self.keys.remove(&name),
                    };
                    ended.insert(key);
                }
                // The first change has the value from before the scope.
                Change::Updated(key, old) => {
                    changed.insert(key, old);
                }
            }
        }
        // The fields of a variable end with it.
        changed.retain(|key, _| !ended.contains(root(key)));
        changed.into_iter().collect()
    }

    /// Ends the names of the last scope, which stays open: the names of an
    /// `if let` end with its first block.
    pub fn end_names(&mut self) {
        let start = self.scopes.last().copied().unwrap_or(0);
        if let Some(branch) = self.branches.last_mut().and_then(|all| all.last_mut()) {
            let changes = self.changes[start..].iter();
            let ended: FxHashSet<&str> = changes
                .filter_map(|change| match change {
                    Change::Bound(_, key, _) => Some(key.as_str()),
                    Change::Updated(..) => None,
                })
                .collect();
            branch.retain(|key, _| !ended.contains(root(key)));
        }
        let changed = self.unwind();
        let changed = changed.into_iter();
        self.changes
            .extend(changed.map(|(name, old)| Change::Updated(name, old)));
    }

    /// Ends the last scope.
    pub fn close(&mut self, exit: Exit) {
        let changed = self.unwind();
        self.scopes.pop();
        let mut branch = FxHashMap::default();
        for (name, old) in changed {
            let new = self.vars.get(&name).cloned().unwrap_or_default();
            match exit {
                Exit::Always => self.changes.push(Change::Updated(name, old)),
                Exit::Maybe => {
                    self.vars.insert(name.clone(), old.clone().or(new));
                    self.changes.push(Change::Updated(name, old));
                }
                Exit::Branch => {
                    self.vars.insert(name.clone(), old);
                    branch.insert(name, new);
                }
                Exit::Never => {
                    if let Some(values) = self.returns.last_mut() {
                        values.push((name.clone(), new));
                    }
                    self.vars.insert(name, old);
                }
            }
        }
        if exit == Exit::Branch
            && let Some(all) = self.branches.last_mut()
        {
            all.push(branch);
        }
    }

    /// Starts a closure or an `async` block.
    pub fn enter_body(&mut self) {
        self.returns.push(Vec::new());
    }

    /// Ends the last closure or `async` block. The function goes on after a
    /// `return` in it.
    pub fn leave_body(&mut self) {
        for (name, value) in self.returns.pop().unwrap_or_default() {
            if let Some(old) = self.vars.get(&name).cloned() {
                self.vars.insert(name.clone(), old.clone().or(value));
                self.changes.push(Change::Updated(name, old));
            }
        }
    }

    /// Records that a function gets `&mut place`, and can write to it.
    pub fn lend(&mut self, place: &ast::Expr) {
        self.lent.extend(self.key(place));
    }

    /// The analysis knows what the function writes to `expr`.
    pub fn keep(&mut self, expr: &ast::Expr) {
        let mut key = self.key(expr);
        while let Some(known) = key.filter(|_| self.can_work(EVAL_WORK)) {
            self.lent.retain(|lent| *lent != known);
            key = self.behind(&known);
        }
    }

    /// The statement ends: the functions have written to their arguments.
    pub fn take_lent(&mut self) {
        for key in std::mem::take(&mut self.lent) {
            let old = self.value_at(&key);
            self.change(key, old, Value::overwritten);
        }
    }

    /// Reads a use of a variable. The code can give a reference to other code,
    /// and that code can write to the place behind the reference. `applies`
    /// tells whether the flow applies a write that the syntax shows.
    pub fn read_use(&mut self, path: &ast::PathExpr, applies: impl Fn(&SyntaxNode) -> bool) {
        let is_reference = path
            .path()
            .filter(|path| path.qualifier().is_none())
            .and_then(|path| path.segment()?.name_ref())
            .is_some_and(|name| self.is_reference(&plain(&name)));
        if !is_reference {
            return;
        }
        let (expr, access) = access(path);
        let is_known = match access {
            Access::Read => true,
            Access::Write => expr
                .syntax()
                .parent()
                .is_some_and(|parent| applies(&parent)),
            Access::Unknown => false,
        };
        if !is_known && let Some(key) = self.key(&expr) {
            self.lent.extend(self.behind(&key));
        }
    }

    /// Reads the uses of references in a macro call. The parser gives only the
    /// tokens, so each use can be a write.
    pub fn read_macro(&mut self, call: &ast::MacroCall) {
        let has_links = std::iter::successors(Some(&*self), |flow| flow.outer)
            .any(|flow| !flow.links.is_empty());
        if !has_links {
            return;
        }
        for place in macro_places(call) {
            if self.is_reference(root(&place)) {
                let key = self.key_of(&place);
                self.lent.extend(self.behind(&key));
            }
        }
    }

    /// Keeps the value that an expression has now. The code after it can change
    /// the variables in the expression.
    pub fn record(&mut self, expr: &ast::Expr) {
        let value = self.eval(expr);
        self.recorded.insert(expr.syntax().text_range(), value);
    }

    /// The value that [`Self::record`] has for an expression.
    fn recorded(&self, expr: &SyntaxNode) -> Option<&Value> {
        let range = expr.text_range();
        std::iter::successors(Some(self), |flow| flow.outer)
            .find_map(|flow| flow.recorded.get(&range))
    }

    /// Starts an `if` or a `match`. Each branch starts with the values from
    /// before it.
    pub fn fork(&mut self) {
        self.branches.push(Vec::new());
    }

    /// Ends the last `if` or `match`: a variable has the value of one of the
    /// branches. `can_skip` is true when the code can run no branch.
    pub fn join(&mut self, can_skip: bool) {
        let mut all = self.branches.pop().unwrap_or_default();
        if can_skip {
            all.push(FxHashMap::default());
        }
        let names: BTreeSet<&String> = all.iter().flat_map(FxHashMap::keys).collect();
        for name in names {
            let old = self.vars.get(name).cloned().unwrap_or_default();
            let new = all
                .iter()
                .map(|branch| branch.get(name).unwrap_or(&old).clone())
                .reduce(Value::or);
            self.vars.insert(name.clone(), new.unwrap_or_default());
            self.changes.push(Change::Updated(name.clone(), old));
        }
    }

    /// Gives `value` to each name of a pattern.
    pub fn bind(&mut self, pat: &ast::Pat, value: &Value) {
        let names = pattern_names(pat);
        let whole = matches!(pat, ast::Pat::IdentPat(ident) if ident.pat().is_none());
        let is_part = names.len() > 1
            || pat.syntax().descendants().any(|node| {
                ast::TuplePat::can_cast(node.kind())
                    || ast::RecordPat::can_cast(node.kind())
                    || ast::SlicePat::can_cast(node.kind())
            });
        for name in names {
            let value = if whole {
                value.clone()
            } else {
                // The name of a whole value says nothing about one part.
                Value {
                    secret: value.secret.clone().filter(|_| !is_part),
                    secret_is_given: value.secret_is_given && !is_part,
                    text: None,
                    hasher: None,
                    shell: None,
                    ..value.clone()
                }
            };
            let count = self.key_count.get() + 1;
            self.key_count.set(count);
            let key = format!("{name}#{count}");
            self.vars.insert(key.clone(), value);
            let hidden = self.keys.insert(name.clone(), key.clone());
            self.changes.push(Change::Bound(name, key, hidden));
        }
    }

    /// Binds a pattern to the value of `expr`. What the code wrote into the
    /// fields of `expr` stays in the fields of the new name.
    pub fn bind_to(&mut self, pat: &ast::Pat, expr: Option<&ast::Expr>, value: &Value) {
        let mut parts = Vec::new();
        if let Some(from) = expr.and_then(|expr| self.key(expr)) {
            self.written_parts(pat, &from, &mut parts);
        }
        self.bind(pat, value);
        for (name, value) in parts {
            let key = self.key_of(&name);
            if key.contains('.') {
                self.fields.insert(key.clone());
            }
            self.vars.insert(key, value);
        }
    }

    /// Binds the names of a `let`. `is_sure` is false for a `let` that not each
    /// build has.
    pub fn bind_let(&mut self, statement: &ast::LetStmt, value: &Value, is_sure: bool) {
        let Some(pat) = statement.pat() else {
            return;
        };
        // The new name can hide the place.
        let target = borrowed(statement).and_then(|found| {
            let key = self.key(&found.place)?;
            Some((found, key))
        });
        if is_sure {
            self.bind_to(&pat, statement.initializer().as_ref(), value);
        } else {
            self.bind_in_some_builds(&pat, value);
        }
        let Some((reference, key)) = target else {
            return;
        };
        if is_sure && !reference.can_move && !has_index(&reference.place) {
            self.links.insert(self.key_of(&reference.name), key);
        } else {
            self.lent.push(key);
        }
    }

    /// The names and the fields that a pattern makes from the written fields
    /// of `from`.
    fn written_parts(&self, pat: &ast::Pat, from: &str, into: &mut Vec<(String, Value)>) {
        if let Some(name) = whole_name(pat) {
            let scopes = std::iter::successors(Some(self), |flow| flow.outer);
            for field in scopes.flat_map(|flow| flow.written_fields(from)) {
                let value = self.stored(&field).cloned();
                let copy = format!("{name}{}", &field[from.len()..]);
                into.extend(value.map(|value| (copy, value)));
            }
        }
        let ast::Pat::RecordPat(record) = pat else {
            return;
        };
        let fields = record.record_pat_field_list().into_iter();
        for field in fields.flat_map(|list| list.fields()) {
            let (Some(name), Some(pat)) = (field.field_name(), field.pat()) else {
                continue;
            };
            let from = format!("{from}.{}", name.text().trim_start_matches("r#"));
            let written = whole_name(&pat).zip(self.stored(&from).cloned());
            into.extend(written);
            self.written_parts(&pat, &from, into);
        }
    }

    /// Binds the names of a `let` that not each build has.
    fn bind_in_some_builds(&mut self, pat: &ast::Pat, value: &Value) {
        let before: Vec<(String, Value)> = pattern_names(pat)
            .into_iter()
            .filter_map(|name| Some((name.clone(), self.var(&name)?.clone())))
            .collect();
        self.bind(pat, value);
        for (name, old) in before {
            let key = self.key_of(&name);
            let new = self.vars.remove(&key).unwrap_or_default();
            self.vars.insert(key, old.or(new));
        }
    }

    /// The keys of the fields of a variable or a field that the code writes.
    fn written_fields(&self, key: &str) -> Vec<String> {
        let start = format!("{key}.");
        let fields = self.fields.range(start.clone()..);
        fields
            .take_while(|field| field.starts_with(&start))
            .cloned()
            .collect()
    }

    /// The value that a variable has, when the analysis knows it.
    pub fn var(&self, name: &str) -> Option<&Value> {
        self.stored(self.key_of_name(name).unwrap_or(name))
    }

    /// The value with a key.
    fn stored(&self, key: &str) -> Option<&Value> {
        std::iter::successors(Some(self), |flow| flow.outer).find_map(|flow| flow.vars.get(key))
    }

    /// The key of the variable that a name means here.
    fn key_of_name(&self, name: &str) -> Option<&str> {
        std::iter::successors(Some(self), |flow| flow.outer)
            .find_map(|flow| flow.keys.get(name))
            .map(String::as_str)
    }

    /// The key of a place such as `user.password`. A name that is no variable of
    /// the function is its own key.
    fn key_of(&self, place: &str) -> String {
        let name = root(place);
        let key = self.key_of_name(name).unwrap_or(name);
        format!("{key}{}", &place[name.len()..])
    }

    /// The key of the variable or the field that `expr` names.
    fn key(&self, expr: &ast::Expr) -> Option<String> {
        place(expr).map(|place| self.key_of(&place))
    }

    /// The place behind the variable with a key, when it holds a `&mut`.
    fn link(&self, key: &str) -> Option<&str> {
        std::iter::successors(Some(self), |flow| flow.outer)
            .find_map(|flow| flow.links.get(key))
            .map(String::as_str)
    }

    /// True for the name of a variable that holds a `&mut` to a known place.
    fn is_reference(&self, name: &str) -> bool {
        self.key_of_name(name)
            .is_some_and(|key| self.link(key).is_some())
    }

    /// The key of the place that `key` reaches through one reference.
    fn behind(&self, key: &str) -> Option<String> {
        let name = root(key);
        let target = self.link(name)?;
        Some(format!("{target}{}", &key[name.len()..]))
    }

    /// The value of the variable or the field with a key.
    fn value_at(&self, key: &str) -> Value {
        if let Some(value) = self.stored(key) {
            return value.clone();
        }
        let Some((base, field)) = key.rsplit_once('.') else {
            return Value {
                at_run_time: key == "self",
                ..Value::default()
            };
        };
        self.value_at(base).field(field)
    }

    /// Changes the value of the variable or the field that `expr` names, for
    /// example the buffer in `read_line(&mut text)`.
    pub fn update(&mut self, expr: &ast::Expr, change: impl Fn(Value) -> Value) {
        let Some(key) = self.key(expr) else {
            return;
        };
        let old = if key.contains('.') {
            self.eval(expr)
        } else {
            self.stored(&key).cloned().unwrap_or_default()
        };
        self.change(key, old, change);
    }

    /// Changes the value with a key, and the value of each place behind it.
    fn change(&mut self, mut key: String, mut old: Value, change: impl Fn(Value) -> Value) {
        loop {
            let next = self.behind(&key);
            self.write(key, old.clone(), change(old));
            let Some(target) = next.filter(|_| self.can_work(EVAL_WORK)) else {
                return;
            };
            old = self.value_at(&target);
            key = target;
        }
    }

    /// Gives the value with a key a new value.
    fn write(&mut self, key: String, old: Value, new: Value) {
        if key.contains('.') {
            self.fields.insert(key.clone());
        }
        // A write to the whole value also writes each field.
        for field in self.written_fields(&key) {
            if let Some(old) = self.vars.remove(&field) {
                self.changes.push(Change::Updated(field, old));
            }
        }
        self.changes.push(Change::Updated(key.clone(), old));
        self.vars.insert(key, new);
    }

    /// Applies what a true condition says: a text that `is_empty()` holds no
    /// password, and the code after the condition can fill it.
    pub fn assume(&mut self, condition: &ast::Expr) {
        for place in empty_places(condition) {
            // A constant has its value in no variable.
            let is_known = self
                .key(&place)
                .is_some_and(|key| key.contains('.') || self.stored(&key).is_some());
            if is_known {
                self.update(&place, |_| Value::empty());
            }
        }
    }

    /// The value of an expression.
    pub fn eval(&self, expr: &ast::Expr) -> Value {
        if let Some(value) = self.recorded(expr.syntax()) {
            return value.clone();
        }
        if !self.can_work(EVAL_WORK) {
            return Value::default();
        }
        match expr {
            ast::Expr::Literal(literal) => literal_value(literal),
            ast::Expr::PathExpr(path) => self.path(path),
            ast::Expr::ClosureExpr(closure) => Value {
                // The fixed text of a closure is not the value of its caller.
                fixed: false,
                ..self.closure(closure, &Value::default())
            },
            ast::Expr::IndexExpr(index) => self.inner(index.base()).without_text(),
            ast::Expr::CastExpr(cast) => Value {
                weak_random: self.inner(cast.expr()).weak_random,
                ..Value::fixed()
            },
            ast::Expr::FieldExpr(field) => {
                let name = field.name_ref().map_or_default(|name| plain(&name));
                if let Some(written) = self.key(expr).and_then(|key| self.stored(&key)) {
                    return written.clone().named(&name);
                }
                self.inner(field.expr()).field(&name)
            }
            ast::Expr::MethodCallExpr(call) => self.method(call),
            ast::Expr::CallExpr(call) => self.call(call),
            ast::Expr::BinExpr(bin) => self.binary(bin),
            ast::Expr::ArrayExpr(array) => match array.kind() {
                ast::ArrayExprKind::ElementList(items) => self.merged(items).without_text(),
                ast::ArrayExprKind::Repeat { .. } => Value::fixed(),
            },
            ast::Expr::BlockExpr(block) => self.block(block),
            ast::Expr::IfExpr(branch) => self.branches(branch),
            ast::Expr::MatchExpr(found) => self.arms(found),
            ast::Expr::MacroExpr(call) => macro_value(call),
            _ => self.inner(wrapped(expr)),
        }
    }

    /// The value at the end of a block, after its statements.
    fn block(&self, block: &ast::BlockExpr) -> Value {
        let Some(list) = block.stmt_list() else {
            return Value::default();
        };
        let mut scope = self.child();
        for statement in list.statements() {
            scope.replay(&statement);
        }
        scope.inner(list.tail_expr())
    }

    /// Applies what a statement of a block does to the variables.
    fn replay(&mut self, statement: &ast::Stmt) {
        if !self.can_read(statement.syntax()) {
            return;
        }
        self.lend_places(statement);
        match statement {
            ast::Stmt::LetStmt(statement) => {
                let first = statement.initializer();
                let value = first.map_or_else(Value::unset, |expr| self.eval(&expr));
                self.take_lent();
                self.bind_let(statement, &value, true);
            }
            ast::Stmt::ExprStmt(statement) => match statement.expr() {
                Some(ast::Expr::BinExpr(bin)) => assign(self, &bin),
                Some(ast::Expr::MethodCallExpr(call)) => read_into(self, &call),
                _ => self.replay_inner(statement.syntax()),
            },
            ast::Stmt::Item(_) => {}
        }
        self.take_lent();
    }

    /// Lends each place that code in the statement can write through `&mut` or
    /// through a reference.
    fn lend_places(&mut self, statement: &ast::Stmt) {
        let node = statement.syntax();
        for place in lent_places(node, |expr| self.is_replaced(expr)) {
            self.lend(&place);
        }
        // The parts of the statement whose writes `replay` applies.
        let whole = match statement {
            ast::Stmt::ExprStmt(statement) => statement.expr(),
            _ => None,
        };
        let applies = |write: &SyntaxNode| match &whole {
            _ if ast::RefExpr::can_cast(write.kind()) => true,
            Some(whole @ (ast::Expr::BinExpr(_) | ast::Expr::MethodCallExpr(_))) => {
                whole.syntax() == write
            }
            Some(_) => true,
            None => false,
        };
        for node in node.descendants() {
            if let Some(path) = ast::PathExpr::cast(node.clone()) {
                self.read_use(&path, applies);
            } else if let Some(call) = ast::MacroCall::cast(node) {
                self.read_macro(&call);
            }
        }
    }

    /// True for an argument of `mem::take`, `mem::replace` or `mem::swap`, which
    /// write to the place behind it.
    fn is_replaced(&self, expr: &ast::Expr) -> bool {
        let list = expr.syntax().parent().and_then(ast::ArgList::cast);
        let call = list.and_then(|list| ast::CallExpr::cast(list.syntax().parent()?));
        call.is_some_and(|call| self.replaced(&call).contains(expr))
    }

    /// The arguments that `mem::take`, `mem::replace` or `mem::swap` writes to.
    pub fn replaced(&self, call: &ast::CallExpr) -> Vec<ast::Expr> {
        let callee = self.callee(call).unwrap_or_default();
        let count = match callee.as_slice() {
            [.., module, name] if module == "mem" => match name.as_str() {
                "take" | "replace" => 1,
                "swap" => 2,
                _ => 0,
            },
            _ => 0,
        };
        let mut args = arguments(call);
        args.truncate(count);
        args
    }

    /// Applies the writes inside a statement that does not always run them, for
    /// example in an `if`: a variable has the old or the new value.
    fn replay_inner(&mut self, statement: &SyntaxNode) {
        for node in statement.descendants() {
            if let Some(bin) = ast::BinExpr::cast(node.clone()) {
                let writes = matches!(bin.op_kind(), Some(ast::BinaryOp::Assignment { op: None }));
                if let (true, Some(left), Some(right)) = (writes, bin.lhs(), bin.rhs())
                    && !is_named_argument(&bin)
                {
                    let new = self.eval(&right);
                    self.update(&left, |old| old.or(new.clone()));
                }
            } else if let Some(call) = ast::MethodCallExpr::cast(node)
                && (removes(&call) || fills_empty(&call))
                && let Some(receiver) = call.receiver()
            {
                self.update(&receiver, |old| old.or(Value::default()));
            }
        }
    }

    /// The result of a closure whose parameters have the value `input`: the
    /// value at its end, or the value of a `return` in it.
    fn closure(&self, closure: &ast::ClosureExpr, input: &Value) -> Value {
        let mut scope = self.child();
        scope.bind_params(closure, input);
        let Some(body) = closure.body() else {
            return Value::default();
        };
        let mut values = Vec::new();
        scope.returned(body.syntax(), &mut values);
        let last = (!leaves(&body, true)).then(|| scope.eval(&body));
        let all = last.into_iter().chain(values);
        all.reduce(Value::or).unwrap_or_default()
    }

    /// Adds the value of each `return` in `node`, with the variables that the
    /// code before it has made.
    fn returned(&self, node: &SyntaxNode, values: &mut Vec<Value>) {
        if !self.can_read(node) {
            values.push(Value::default());
            return;
        }
        if !has_return(node) {
            return;
        }
        if let Some(block) = ast::BlockExpr::cast(node.clone()) {
            let mut scope = self.child();
            let list = block.stmt_list().into_iter();
            for part in list.flat_map(|list| list.syntax().children()) {
                scope.returned(&part, values);
                if let Some(statement) = ast::Stmt::cast(part) {
                    scope.replay(&statement);
                }
            }
            return;
        }
        if let Some(value) = ast::ReturnExpr::cast(node.clone()).and_then(|found| found.expr())
            && !self.is_no_text(&value)
        {
            values.push(self.eval(&value));
        }
        let inner = self.with_names_of(node);
        // The `else` of an `if let` does not see the names of the pattern.
        let branch = ast::IfExpr::cast(node.clone());
        let last = branch.and_then(|branch| match branch.else_branch()? {
            ast::ElseBranch::Block(block) => Some(block.syntax().clone()),
            ast::ElseBranch::IfExpr(next) => Some(next.syntax().clone()),
        });
        for part in node.children() {
            let is_else = last.as_ref() == Some(&part);
            let scope = inner.as_ref().filter(|_| !is_else).unwrap_or(self);
            scope.returned(&part, values);
        }
    }

    /// A scope with the names that a condition, a match arm or a `for` loop
    /// gives to its code.
    fn with_names_of(&self, node: &SyntaxNode) -> Option<Flow<'_>> {
        let (pat, from) = if let Some(branch) = ast::IfExpr::cast(node.clone()) {
            let mut scope = self.child();
            let condition = branch.condition()?;
            scope.bind_condition(&condition);
            scope.assume(&condition);
            return Some(scope);
        } else if let Some(arm) = ast::MatchArm::cast(node.clone()) {
            let found = node.ancestors().find_map(ast::MatchExpr::cast)?;
            (arm.pat()?, found.expr())
        } else {
            let found = ast::ForExpr::cast(node.clone())?;
            (found.pat()?, found.iterable())
        };
        let mut scope = self.child();
        scope.bind(&pat, &self.inner(from));
        Some(scope)
    }

    /// Gives `input` to the parameters of a closure.
    pub fn bind_params(&mut self, closure: &ast::ClosureExpr, input: &Value) {
        let params = closure.param_list().into_iter();
        for pat in params
            .flat_map(|list| list.params())
            .filter_map(|p| p.pat())
        {
            self.bind(&pat, input);
        }
    }

    /// The value that the parameters of `closure` get from the method that
    /// calls it, for example from `password.map(|text| ..)`.
    pub fn closure_input(&mut self, closure: &ast::ClosureExpr) -> Value {
        let call = closure
            .syntax()
            .ancestors()
            .nth(2)
            .and_then(ast::MethodCallExpr::cast);
        let Some(call) = call else {
            return Value::given();
        };
        // Each closure of a chain of calls needs the value of the calls before it.
        let receiver = call.receiver();
        if let Some(expr @ ast::Expr::MethodCallExpr(_)) = &receiver {
            self.record(expr);
        }
        let receiver = self.inner(receiver).without_text();
        let gives = call
            .name_ref()
            .is_some_and(|name| name.text() == "for_each" || TRANSFORMS.contains(&name.text()));
        if gives {
            receiver
        } else {
            Value {
                at_run_time: receiver.at_run_time,
                ..Value::default()
            }
        }
    }

    /// The result of the function that a method such as `map` gets.
    fn apply(&self, function: Option<&ast::Expr>, input: Value) -> Value {
        match function {
            Some(ast::Expr::ClosureExpr(closure)) => self.closure(closure, &input),
            Some(ast::Expr::PathExpr(path)) => {
                let last = path
                    .path()
                    .and_then(|path| path.segment()?.name_ref())
                    .map_or_default(|name| name.text().to_string());
                let keeps = KEEPS.contains(&last.as_str())
                    || matches!(last.as_str(), "from" | "new" | "Some" | "Ok" | "from_utf8");
                if keeps {
                    input
                } else {
                    Value {
                        weak_random: input.weak_random,
                        at_run_time: input.at_run_time,
                        ..Value::default()
                    }
                }
            }
            _ => Value::default(),
        }
    }

    fn branches(&self, branch: &ast::IfExpr) -> Value {
        let mut scope = self.child();
        if let Some(condition) = branch.condition() {
            scope.bind_condition(&condition);
            scope.assume(&condition);
        }
        let first = branch.then_branch().map(ast::Expr::BlockExpr);
        let first = first
            .filter(|block| !leaves(block, true))
            .map(|block| scope.eval(&block));
        let next = match branch.else_branch() {
            Some(ast::ElseBranch::Block(block)) => Some(ast::Expr::BlockExpr(block)),
            Some(ast::ElseBranch::IfExpr(next)) => Some(ast::Expr::IfExpr(next)),
            None => None,
        };
        let next = next
            .filter(|block| !leaves(block, true))
            .map(|block| self.eval(&block));
        first
            .into_iter()
            .chain(next)
            .reduce(Value::or)
            .unwrap_or_default()
    }

    /// Binds the names of each `let` in the condition of an `if`.
    fn bind_condition(&mut self, condition: &ast::Expr) {
        match condition {
            ast::Expr::LetExpr(condition) => {
                if let Some(pat) = condition.pat() {
                    let value = self.inner(condition.expr());
                    self.bind(&pat, &value);
                }
            }
            ast::Expr::BinExpr(bin) => {
                for side in [bin.lhs(), bin.rhs()].into_iter().flatten() {
                    self.bind_condition(&side);
                }
            }
            _ => {}
        }
    }

    fn arms(&self, found: &ast::MatchExpr) -> Value {
        let input = self.inner(found.expr());
        let arms = found
            .match_arm_list()
            .into_iter()
            .flat_map(|list| list.arms())
            .filter_map(|arm| Some((arm.pat()?, arm.expr()?)));
        arms.filter(|(_, expr)| !leaves(expr, true))
            .map(|(pat, expr)| {
                let mut scope = self.child();
                scope.bind(&pat, &input);
                scope.eval(&expr)
            })
            .reduce(Value::or)
            .unwrap_or_else(Value::fixed)
    }

    fn inner(&self, expr: Option<ast::Expr>) -> Value {
        expr.map_or_default(|expr| self.eval(&expr))
    }

    fn merged(&self, exprs: impl Iterator<Item = ast::Expr>) -> Value {
        exprs
            .map(|expr| self.eval(&expr))
            .reduce(Value::with)
            .unwrap_or_else(Value::fixed)
    }

    fn path(&self, path: &ast::PathExpr) -> Value {
        let Some(path) = path.path() else {
            return Value::default();
        };
        let Some(last) = path.segment().and_then(|segment| segment.name_ref()) else {
            return Value::default();
        };
        let last = plain(&last);
        if path.qualifier().is_none()
            && let Some(value) = self.var(&last)
        {
            return value.clone().named(&last);
        }
        let constant = last.chars().any(|c| c.is_ascii_uppercase())
            && !last.chars().any(|c| c.is_ascii_lowercase());
        let value = Value {
            at_run_time: last == "self",
            text: constant.then(|| self.consts.get(&last).cloned()).flatten(),
            fixed: constant,
            ..Value::default()
        };
        value.named(&last)
    }

    fn method(&self, call: &ast::MethodCallExpr) -> Value {
        let receiver = self.inner(call.receiver());
        let name = call
            .name_ref()
            .map_or_default(|name| name.text().to_string());
        if TRANSFORMS.contains(&name.as_str()) {
            let function = arguments(call).into_iter().next();
            return self.apply(function.as_ref(), receiver).without_text();
        }
        let args = arguments(call);
        if let ("map_or" | "map_or_else", [missing, function]) = (name.as_str(), args.as_slice()) {
            let found = self.apply(Some(function), receiver).without_text();
            return if self.is_no_text(missing) {
                found
            } else {
                found.or(self.eval(missing))
            };
        }
        let has_arguments = !args.is_empty();
        let args = self.merged(args.into_iter());
        let weak_random = receiver
            .weak_random
            .clone()
            .or_else(|| args.weak_random.clone());
        if CLEANS.contains(&name.as_str()) {
            return Value {
                weak_random,
                ..Value::fixed()
            };
        }
        let text = KEEPS_TEXT
            .contains(&name.as_str())
            .then(|| receiver.text.clone())
            .flatten();
        let mut value = match name.as_str() {
            "unwrap_or" | "unwrap_or_else" | "or" | "or_else" => {
                let first = arguments(call).into_iter().next();
                if first.is_some_and(|arg| self.is_no_text(&arg)) {
                    receiver
                } else {
                    receiver.or(args)
                }
            }
            // The receiver decides only whether there is a value.
            "and" => args,
            "join" | "concat" => Value {
                composed: receiver.taint.is_some(),
                ..receiver.with(args)
            },
            _ if KEEPS.contains(&name.as_str()) => receiver,
            _ => {
                let value = Value {
                    at_run_time: receiver.at_run_time || args.at_run_time,
                    ..Value::default()
                };
                // A method with arguments, for example `verify_password`, can
                // give something about the secret.
                if has_arguments {
                    value
                } else {
                    value.named(&name)
                }
            }
        };
        value.text = text;
        value.weak_random = weak_random;
        value
    }

    /// True for an alternative with no text of its own: an empty text, an error
    /// and a closure that leaves the function.
    fn is_no_text(&self, expr: &ast::Expr) -> bool {
        let tail = |path: Option<ast::Path>| {
            path.map_or_default(|path| self.names.resolve(&path).join("::"))
        };
        let callee = match expr {
            ast::Expr::Literal(literal) => {
                let text = literal_value(literal).text;
                return text.is_some_and(|text| text.text.is_empty());
            }
            ast::Expr::ClosureExpr(closure) => {
                let Some(body) = closure.body() else {
                    return false;
                };
                // A `return` gives the closure another value.
                let nodes = body.syntax().descendants();
                let mut returns = nodes.filter_map(ast::ReturnExpr::cast);
                return returns.all(|found| found.expr().is_some_and(|e| self.is_no_text(&e)))
                    && (leaves(&body, true) || self.is_no_text(&body));
            }
            ast::Expr::ArrayExpr(array) => {
                return match array.kind() {
                    ast::ArrayExprKind::ElementList(mut items) => items.next().is_none(),
                    ast::ArrayExprKind::Repeat { .. } => false,
                };
            }
            ast::Expr::RefExpr(inner) => {
                return inner.expr().is_some_and(|inner| self.is_no_text(&inner));
            }
            ast::Expr::MethodCallExpr(call) => {
                let name = call.name_ref();
                let keeps = name.is_some_and(|name| KEEPS_TEXT.contains(&name.text()));
                let receiver = call.receiver().filter(|_| keeps);
                return receiver.is_some_and(|receiver| self.is_no_text(&receiver));
            }
            ast::Expr::BlockExpr(block) => {
                let last = block.stmt_list().and_then(|list| list.tail_expr());
                return last.is_some_and(|last| self.is_no_text(&last));
            }
            ast::Expr::PathExpr(path) => tail(path.path()),
            ast::Expr::CallExpr(call) => match (call.expr(), arguments(call).as_slice()) {
                (Some(ast::Expr::PathExpr(path)), args) => {
                    let callee = tail(path.path());
                    if let ("Some" | "Ok", [text]) = (callee.as_str(), args) {
                        return self.is_no_text(text);
                    }
                    callee
                }
                _ => return false,
            },
            _ => return false,
        };
        matches!(
            callee.as_str(),
            "Default::default" | "Err" | "None" | "String::default" | "String::new" | "Vec::new"
        )
    }

    fn call(&self, call: &ast::CallExpr) -> Value {
        let args = arguments(call);
        let Some(full) = self.callee(call) else {
            return Value::default();
        };
        let at = call.syntax().text_range().start();
        let tail = full.join("::");
        if let Some(what) = outside_source(&tail) {
            return Value {
                taint: Some(Origin {
                    what: what.to_owned(),
                    at,
                }),
                ..Value::given()
            };
        }
        if let Some(generator) = weak_generator(&full) {
            return Value {
                weak_random: Some(generator),
                ..Value::default()
            };
        }
        let last = full.last().map_or("", String::as_str);
        if last == "format" && is_macro(call) {
            return self.format(&args);
        }
        let shell = matches!(
            full.first().map(String::as_str),
            Some("shlex" | "shell_escape" | "shell_words" | "shell_quote")
        );
        if shell && QUOTES.contains(&last) {
            return Value::fixed();
        }
        if args.len() == 1
            && WRAPS
                .iter()
                .any(|name| tail == *name || tail.ends_with(&format!("::{name}")))
        {
            return self.eval(&args[0]);
        }
        let args = self.merged(args.into_iter());
        Value {
            weak_random: args.weak_random,
            at_run_time: args.at_run_time,
            ..Value::default()
        }
    }

    /// The path of the function that a call names.
    pub fn callee(&self, call: &ast::CallExpr) -> Option<Vec<String>> {
        match call.expr()? {
            ast::Expr::PathExpr(path) => Some(self.names.resolve(&path.path()?)),
            _ => None,
        }
    }

    /// The value of `format!(..)`. A placeholder can hold the name of a
    /// variable.
    fn format(&self, args: &[ast::Expr]) -> Value {
        let Some((first, rest)) = args.split_first() else {
            return Value::fixed();
        };
        let Some(text) = self.eval(first).text else {
            return Value::default();
        };
        let (mut names, literal) = placeholders(&text.text);
        // `name = value` is a named argument, and no variable of the function.
        names.retain(|name| {
            !rest
                .iter()
                .any(|arg| named_argument(arg).as_ref() == Some(name))
        });
        let mut value = self.merged(rest.iter().map(|arg| match arg {
            ast::Expr::BinExpr(bin) if named_argument(arg).is_some() => {
                bin.rhs().unwrap_or_else(|| arg.clone())
            }
            _ => arg.clone(),
        }));
        for name in names {
            value = value.with(self.variable(&name));
        }
        value.composed |= !literal.is_empty();
        value.text = Some(text);
        value
    }

    /// The value of a variable, or an unknown value.
    fn variable(&self, name: &str) -> Value {
        self.var(name).cloned().unwrap_or_default().named(name)
    }

    fn binary(&self, bin: &ast::BinExpr) -> Value {
        use ast::{ArithOp, BinaryOp};
        let (left, right) = (self.inner(bin.lhs()), self.inner(bin.rhs()));
        match bin.op_kind() {
            Some(BinaryOp::ArithOp(ArithOp::Add)) => {
                let text = left.text.clone();
                let literal = left.text.is_some() || right.text.is_some();
                let mut value = left.with(right);
                value.composed |= literal;
                value.text = text;
                value
            }
            Some(BinaryOp::ArithOp(_)) => left.with(right),
            _ => Value::fixed(),
        }
    }
}

/// True for a call that is a macro in the source. The scan puts a space in the
/// place of the `!`.
pub fn is_macro(call: &ast::CallExpr) -> bool {
    call.expr()
        .zip(call.arg_list())
        .is_some_and(|(callee, list)| {
            let name = match &callee {
                ast::Expr::PathExpr(path) => path.path().and_then(|path| path.segment()),
                _ => None,
            };
            let name = name.and_then(|segment| segment.name_ref());
            name.is_some_and(|name| EXPRESSION_MACROS.contains(&name.text()))
                && callee.syntax().text_range().end() < list.syntax().text_range().start()
        })
}

/// The name in `name = value`.
pub fn named_argument(arg: &ast::Expr) -> Option<String> {
    let ast::Expr::BinExpr(bin) = arg else {
        return None;
    };
    let is_named = matches!(bin.op_kind(), Some(ast::BinaryOp::Assignment { op: None }));
    variable(&bin.lhs().filter(|_| is_named)?)
}

/// The names of the variables that a pattern makes. A name in upper case is a
/// constant or a variant.
pub fn pattern_names(pat: &ast::Pat) -> Vec<String> {
    pat.syntax()
        .descendants()
        .filter_map(ast::IdentPat::cast)
        .filter_map(|ident| ident.name())
        .map(|name| plain_name(&name))
        .filter(|name| !name.starts_with(char::is_uppercase))
        .collect()
}

/// The name that a pattern gives to the whole value, also in `name @ Some(_)`.
fn whole_name(pat: &ast::Pat) -> Option<String> {
    match pat {
        ast::Pat::IdentPat(ident) => Some(plain_name(&ident.name()?)),
        _ => None,
    }
}

/// The arguments of a call.
pub fn arguments(call: &impl HasArgList) -> Vec<ast::Expr> {
    call.arg_list()
        .into_iter()
        .flat_map(|list| list.args())
        .collect()
}

/// The variable at the base of `&mut name`, `&mut name[..]` or `name`.
pub fn variable(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::RefExpr(inner) => variable(&inner.expr()?),
        ast::Expr::ParenExpr(inner) => variable(&inner.expr()?),
        ast::Expr::IndexExpr(inner) => variable(&inner.base()?),
        ast::Expr::PathExpr(path) => {
            let path = path.path()?;
            if path.qualifier().is_some() {
                return None;
            }
            Some(plain(&path.segment()?.name_ref()?))
        }
        _ => None,
    }
}

/// The variable or the field that `expr` names, for example `user.password`.
/// A reference and the value behind it are one place.
pub fn place(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::FieldExpr(field) => {
            let base = place(&field.expr()?)?;
            Some(format!("{base}.{}", plain(&field.name_ref()?)))
        }
        ast::Expr::RefExpr(inner) => place(&inner.expr()?),
        ast::Expr::ParenExpr(inner) => place(&inner.expr()?),
        ast::Expr::IndexExpr(inner) => place(&inner.base()?),
        ast::Expr::PrefixExpr(inner) if inner.op_kind() == Some(ast::UnaryOp::Deref) => {
            place(&inner.expr()?)
        }
        _ => variable(expr),
    }
}

/// The variable of a place or a key such as `user.password`.
pub fn root(place: &str) -> &str {
    place.split_once('.').map_or(place, |(root, _)| root)
}

/// The text of a name with no `r#`.
pub fn plain(name: &ast::NameRef) -> String {
    name.text().trim_start_matches("r#").to_owned()
}

/// True when the code after `expr` never runs. With `jumps`, a jump inside the
/// function counts too: the expression then gives no value.
pub fn leaves(expr: &ast::Expr, jumps: bool) -> bool {
    let stops = |name: Option<String>| {
        name.is_some_and(|name| {
            matches!(
                name.as_str(),
                "panic" | "bail" | "todo" | "unimplemented" | "unreachable"
            )
        })
    };
    match expr {
        ast::Expr::ReturnExpr(_) => true,
        ast::Expr::BreakExpr(_) | ast::Expr::ContinueExpr(_) => jumps,
        ast::Expr::MacroExpr(call) => stops(
            call.macro_call()
                .and_then(|call| Some(plain(&call.path()?.segment()?.name_ref()?))),
        ),
        // The scan makes a call of `panic!`.
        ast::Expr::CallExpr(call) => stops(call.expr().and_then(|callee| variable(&callee))),
        ast::Expr::BlockExpr(block) => {
            let last = block.stmt_list().and_then(|list| {
                list.tail_expr()
                    .or_else(|| match list.statements().last()? {
                        ast::Stmt::ExprStmt(statement) => statement.expr(),
                        _ => None,
                    })
            });
            last.is_some_and(|last| leaves(&last, jumps))
        }
        ast::Expr::IfExpr(branch) => {
            let first = branch.then_branch().map(ast::Expr::BlockExpr);
            let next = branch.else_branch().map(|next| match next {
                ast::ElseBranch::Block(block) => ast::Expr::BlockExpr(block),
                ast::ElseBranch::IfExpr(next) => ast::Expr::IfExpr(next),
            });
            [first, next]
                .iter()
                .all(|part| part.as_ref().is_some_and(|part| leaves(part, jumps)))
        }
        ast::Expr::MatchExpr(found) => {
            let mut arms = found
                .match_arm_list()
                .into_iter()
                .flat_map(|list| list.arms())
                .peekable();
            arms.peek().is_some()
                && arms.all(|arm| arm.expr().is_some_and(|expr| leaves(&expr, jumps)))
        }
        _ => false,
    }
}

/// The expression inside one that gives the same value.
fn wrapped(expr: &ast::Expr) -> Option<ast::Expr> {
    match expr {
        ast::Expr::ParenExpr(inner) => inner.expr(),
        ast::Expr::RefExpr(inner) => inner.expr(),
        ast::Expr::TryExpr(inner) => inner.expr(),
        ast::Expr::AwaitExpr(inner) => inner.expr(),
        ast::Expr::PrefixExpr(inner) => inner.expr(),
        _ => None,
    }
}

/// The value of a macro call that is no `format!`.
fn macro_value(call: &ast::MacroExpr) -> Value {
    let name = call
        .macro_call()
        .and_then(|call| call.path())
        .and_then(|path| path.segment())
        .and_then(|segment| segment.name_ref())
        .map(|name| name.text().to_string());
    match name.as_deref() {
        Some("concat" | "include_str" | "env" | "stringify" | "cfg" | "matches") => Value::fixed(),
        _ => Value::default(),
    }
}

fn secret_name(name: &str) -> Option<String> {
    (rank(name) == Rank::Secret).then(|| name.to_owned())
}

fn literal_value(literal: &ast::Literal) -> Value {
    let text = match literal.kind() {
        LiteralKind::String(text) => text.value().ok().map(|value| Text {
            text: value.into_owned(),
            at: text.syntax().text_range().start(),
        }),
        LiteralKind::ByteString(text) => text.value().ok().map(|value| Text {
            text: String::from_utf8_lossy(&value).into_owned(),
            at: text.syntax().text_range().start(),
        }),
        LiteralKind::CString(text) => text.value().ok().map(|value| Text {
            text: String::from_utf8_lossy(&value).into_owned(),
            at: text.syntax().text_range().start(),
        }),
        _ => None,
    };
    Value {
        text,
        ..Value::fixed()
    }
}

/// The outside source that a call reads.
fn outside_source(callee: &str) -> Option<&'static str> {
    match callee {
        "std::env::var" | "std::env::var_os" => Some("an environment variable"),
        "std::env::args" | "std::env::args_os" => Some("the command line"),
        "std::io::stdin" => Some("the standard input"),
        _ => None,
    }
}

/// The generator of a call that gives numbers from a weak source or a seed.
fn weak_generator(full: &[String]) -> Option<Generator> {
    let first = full.first().map(String::as_str)?;
    let last = full.last().map(String::as_str)?;
    let predictable = match first {
        "crate" | "self" | "super" | "Self" => return None,
        "fastrand" => last != "seed",
        "oorandom" | "nanorand" | "rand_pcg" | "rand_xoshiro" | "rand_xorshift" => true,
        "libc" => matches!(last, "rand" | "random" | "drand48" | "lrand48"),
        _ => full.iter().any(|name| name == "SmallRng"),
    };
    (predictable || last == "seed_from_u64").then(|| Generator {
        name: full.join("::"),
        predictable,
    })
}

/// The variable names in the placeholders of a format text, and the text
/// without the placeholders.
pub fn placeholders(text: &str) -> (Vec<String>, String) {
    let (mut names, mut literal) = (Vec::new(), String::new());
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        literal.push_str(&rest[..at]);
        let tail = &rest[at..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            literal.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        let Some(end) = tail.find('}').filter(|_| tail.starts_with('{')) else {
            rest = &tail[1..];
            continue;
        };
        let name = tail[1..end].split(':').next().unwrap_or("").trim();
        if name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            names.push(name.to_owned());
        }
        rest = &tail[end + 1..];
    }
    literal.push_str(rest);
    (names, literal)
}

/// Writes the value of an assignment.
pub fn assign(flow: &mut Flow<'_>, bin: &ast::BinExpr) {
    let Some(ast::BinaryOp::Assignment { op }) = bin.op_kind() else {
        return;
    };
    let (Some(left), Some(right)) = (bin.lhs(), bin.rhs()) else {
        return;
    };
    if is_named_argument(bin) {
        return;
    }
    let new = flow.eval(&right);
    // The right side can empty the variable that gets its result.
    flow.take_lent();
    // A write to one element keeps the rest of the value.
    let mut target = left.clone();
    while let Some(inner) = match &target {
        ast::Expr::ParenExpr(inner) => inner.expr(),
        ast::Expr::PrefixExpr(inner) => inner.expr(),
        _ => None,
    } {
        target = inner;
    }
    let whole = matches!(target, ast::Expr::PathExpr(_) | ast::Expr::FieldExpr(_));
    flow.update(&left, |old| match op {
        None if whole => new.clone(),
        _ => appended(old, new.clone()),
    });
}

/// The value after the text of `new` goes after the text of `old`.
fn appended(old: Value, new: Value) -> Value {
    if old.unset {
        return new;
    }
    let literal = old.text.is_some() || new.text.is_some();
    let text = old.text.clone();
    let both = old.with(new);
    Value {
        text,
        composed: both.composed || literal,
        ..both
    }
}

/// True for `name = value` in the arguments of a macro, which writes nothing.
fn is_named_argument(bin: &ast::BinExpr) -> bool {
    let list = bin.syntax().parent().and_then(ast::ArgList::cast);
    let call = list.and_then(|list| ast::CallExpr::cast(list.syntax().parent()?));
    call.is_some_and(|call| is_macro(&call))
        && named_argument(&ast::Expr::BinExpr(bin.clone())).is_some()
}

/// True for code with a `return` that leaves the function around the code, and
/// not only a closure in it.
fn has_return(node: &SyntaxNode) -> bool {
    let mut walk = node.preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if ast::ReturnExpr::can_cast(node.kind()) {
            return true;
        }
        if ast::ClosureExpr::can_cast(node.kind()) || ast::Fn::can_cast(node.kind()) {
            walk.skip_subtree();
        }
    }
    false
}

/// The calls that write into an argument or into the receiver.
pub fn read_into(flow: &mut Flow<'_>, call: &ast::MethodCallExpr) {
    let Some(name) = call.name_ref() else {
        return;
    };
    let Some(receiver) = call.receiver() else {
        return;
    };
    let first = call.arg_list().and_then(|list| list.args().next());
    match name.text() {
        _ if removes(call) => flow.update(&receiver, |_| Value::default()),
        "truncate" => flow.update(&receiver, |old| Value { text: None, ..old }),
        // `Option::take` leaves nothing. The one of an iterator has a count.
        "take" if first.is_none() => {
            flow.record(&ast::Expr::MethodCallExpr(call.clone()));
            flow.lend(&receiver);
        }
        _ => {}
    }
    let Some(first) = first else {
        return;
    };
    match name.text() {
        "read_line" | "read_to_string" | "read_to_end" => {
            if let Some(origin) = flow.eval(&receiver).taint {
                flow.keep(&first);
                flow.update(&first, |value| Value {
                    taint: Some(origin.clone()),
                    text: None,
                    fixed: false,
                    at_run_time: true,
                    ..value
                });
            }
        }
        _ if appends(call) => {
            let new = flow.eval(&first);
            flow.update(&receiver, |old| appended(old, new.clone()));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_format_text_gives_its_names_and_its_fixed_text() {
        let (names, literal) = placeholders("ls {folder:?} {{x}} {} {0} {a}!");
        assert_eq!(names, ["folder", "a"]);
        assert_eq!(literal, "ls  {x}   !");
        assert_eq!(placeholders("{}"), (Vec::new(), String::new()));
    }
}
