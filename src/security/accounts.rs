//! Where the digest of a password goes: the evidence that the code keeps or
//! checks the password of an account with it.
//!
//! A login and a wire protocol both compare a digest. A login compares it with
//! the stored password, and a protocol with a token or a response that the
//! client made. So the name of the other side decides.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use ra_ap_syntax::ast::{self, HasArgList, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::attrs::plain_name;
use crate::security::flow::{arguments, named_argument, placeholders};
use crate::security::names::{is_password, is_password_word, words};
use crate::security::places::is_macro;
use crate::security::select::Selectors;
use crate::structure::cfg::{Attribute, is_removed};
use crate::structure::imports::Names;

/// What the names around a digest say about the password in the hash.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Evidence {
    /// The code compares the digest with a stored password, or keeps the digest
    /// as a password, or its function makes the digest of its input.
    pub keeps: bool,
    /// The function checks a password, and compares the digest with a stored
    /// hash. So the data in the hash is the password, also with another name.
    pub verifies: bool,
    /// The code shows that the digest is no stored password: another hash
    /// protects it, or its other side is a value of a client or of a list. This
    /// is stronger than a name.
    pub refuted: bool,
}

/// The work for the variables of one function: a statement or a use that the
/// search reads. After the limit there is no evidence.
const MAX_STEPS: usize = 50_000;

/// The uses of each variable of one function.
pub struct Uses<'a> {
    imports: &'a Names,
    /// The body of the function.
    range: TextRange,
    names: FxHashMap<String, Vec<SyntaxNode>>,
    scopes: RefCell<FxHashMap<SyntaxNode, Rc<Scope>>>,
    selectors: Rc<Selectors>,
    steps: Cell<usize>,
}

/// What a node says about the code in it, or after it for a `let`.
struct Scope {
    /// Only some builds have the node.
    has_condition: bool,
    /// The variables that its patterns make.
    names: FxHashSet<String>,
    /// The nodes in the patterns.
    size: usize,
}

/// Words of a value that another party makes, or that is no password hash.
const PROTOCOL_WORDS: [&str; 33] = [
    "api",
    "app",
    "auth",
    "authenticator",
    "challenge",
    "client",
    "device",
    "fingerprint",
    "ha1",
    "handshake",
    "key",
    "nonce",
    "params",
    "proof",
    "proto",
    "provided",
    "query",
    "realm",
    "received",
    "request",
    "response",
    "scramble",
    "session",
    "sig",
    "sign",
    "signature",
    "supplied",
    "timestamp",
    "token",
    "ts",
    "url",
    "verifier",
    "wire",
];
/// Names of the data that a client sent.
const SENT: [&str; 9] = [
    "body", "data", "form", "input", "params", "payload", "query", "req", "request",
];
/// Words of a longer name for such data, as in `login_request`, and of a value
/// that the other side of a protocol made.
const SENT_WORDS: [&str; 15] = [
    "challenge",
    "form",
    "nonce",
    "params",
    "payload",
    "proof",
    "provided",
    "received",
    "req",
    "request",
    "response",
    "sig",
    "signature",
    "supplied",
    "token",
];
/// Methods that give their receiver a new value.
const REPLACES: [&str; 7] = [
    "clear",
    "clone_from",
    "clone_from_slice",
    "copy_from_slice",
    "fill",
    "replace_range",
    "swap_with_slice",
];
/// Words of a function that feeds or reads the hash object it borrows.
const FEED_WORDS: [&str; 10] = [
    "consume", "copy", "digest", "feed", "finalize", "hash", "input", "result", "update", "write",
];
/// Methods that give a value of their receiver.
const READS: [&str; 4] = ["get", "get_str", "try_get", "unwrap_or"];
/// Methods that give a part of a text.
const TEXT_PARTS: [&str; 9] = [
    "next",
    "nth",
    "rsplit",
    "rsplit_once",
    "split",
    "split_once",
    "splitn",
    "strip_prefix",
    "strip_suffix",
];
/// First words of a function that keeps its argument, searches for it or compares
/// it, as in `set_password_hash`.
const STORES: [&str; 17] = [
    "add", "check", "fetch", "find", "from", "insert", "load", "put", "query", "save", "search",
    "select", "set", "store", "update", "with", "write",
];
/// Methods that read each value of a list, and tests whether a list has a value.
const LIST_METHODS: [&str; 12] = [
    "all",
    "any",
    "filter",
    "filter_map",
    "find",
    "find_map",
    "flat_map",
    "fold",
    "for_each",
    "position",
    "skip_while",
    "take_while",
];
const MEMBER_METHODS: [&str; 7] = [
    "binary_search",
    "contains",
    "contains_key",
    "ends_with",
    "get",
    "remove",
    "starts_with",
];
/// Words of a function that makes a digest of its input.
const DIGEST_WORDS: [&str; 8] = [
    "digest", "encrypt", "hash", "hashed", "hasher", "md5", "sha1", "sha",
];
/// Words of a function that checks a password.
const CHECK_WORDS: [&str; 9] = [
    "check", "compare", "is", "match", "matches", "valid", "validate", "verify", "verified",
];
/// Words of a stored password hash that do not name the password.
const STORED_WORDS: [&str; 5] = ["hash", "hashed", "pass", "saved", "stored"];
/// Words of a function that makes a strong hash of the digest, or checks one.
const HASHER_WORDS: [&str; 14] = [
    "argon", "argon2", "bcrypt", "compute", "derive", "digest", "encrypt", "hash", "hasher",
    "hmac", "pbkdf2", "protect", "scrypt", "verify",
];
/// Methods that give the digest of a hash object, or the digest in another
/// form.
const KEEPS: [&str; 42] = [
    "and_then",
    "as_bytes",
    "as_deref",
    "as_ref",
    "as_slice",
    "as_str",
    "chain",
    "chain_update",
    "clone",
    "collect",
    "compute",
    "concat",
    "copied",
    "digest",
    "encode_hex",
    "expect",
    "finalize",
    "finalize_fixed",
    "finalize_reset",
    "finish",
    "hexdigest",
    "into",
    "into_bytes",
    "into_iter",
    "iter",
    "join",
    "map",
    "ok",
    "result",
    "result_str",
    "to_ascii_lowercase",
    "to_ascii_uppercase",
    "to_hex",
    "to_lowercase",
    "to_owned",
    "to_string",
    "to_uppercase",
    "to_vec",
    "trim",
    "unwrap",
    "unwrap_or_default",
    "unwrap_or_else",
];
/// Functions that give their argument in another form, or a wrapper of it.
const WRAPS: [&str; 14] = [
    "Ok",
    "Set",
    "Some",
    "encode",
    "encode_config",
    "encode_lower",
    "encode_upper",
    "encode_block",
    "finalize",
    "format",
    "from",
    "from_utf8",
    "from_utf8_lossy",
    "to_hex",
];

/// The hash path where the search starts.
pub struct Start<'a> {
    pub path: &'a ast::PathExpr,
    /// The path names only the algorithm for another call.
    pub is_algorithm: bool,
}

impl Evidence {
    /// The evidence for the digest that starts at a hash path in `function`.
    pub fn of<'a>(
        uses: &mut Option<Uses<'a>>,
        imports: &'a Names,
        selectors: &Rc<Selectors>,
        function: &str,
        start: &Start<'_>,
    ) -> Self {
        let around = words(function);
        let has = |list: &[&str]| around.iter().any(|word| list.contains(&word.as_str()));
        let is_own = !is_foreign(&around);
        let checks =
            is_own && has(&CHECK_WORDS) && around.iter().any(|word| is_password_word(word));
        let makes = is_own && has(&DIGEST_WORDS);
        let start = if start.is_algorithm {
            hash_call(start.path.syntax())
        } else {
            Some(start.path.syntax().clone())
        };
        let places = start.map_or_default(|start| places_of(uses, imports, selectors, &start));
        let has_place = |wanted: Place| places.contains(&wanted);
        let is_hashed = has_place(Place::Hashed);
        // A write to an account stays true next to a search in a list.
        let is_stored = has_place(Place::Stored) || (has_place(Place::Written) && !is_hashed);
        let refuted = has_place(Place::Foreign) || is_hashed;
        // The names of the function and the variables say less than the uses.
        let is_open = refuted || has_place(Place::Unknown);
        Self {
            keeps: is_stored || (!is_open && (makes || has_place(Place::Kept))),
            verifies: has_place(Place::Stored) && checks,
            refuted: refuted && !is_stored,
        }
    }

    /// True when the evidence holds for a hash that reads `input`. The digest of
    /// a digest is often a step of a protocol.
    pub fn holds(self, input: Option<&str>) -> bool {
        match input.filter(|name| is_password(name)) {
            Some(name) => {
                let words = words(name);
                let is_digest = words
                    .iter()
                    .any(|word| DIGEST_WORDS.contains(&word.as_str()));
                // In a function that checks a password, this is the password
                // that it gets.
                let is_given =
                    |word: &String| matches!(word.as_str(), "provided" | "received" | "supplied");
                let is_foreign = words
                    .iter()
                    .any(|word| !is_given(word) && PROTOCOL_WORDS.contains(&word.as_str()));
                (self.keeps || self.verifies) && !is_digest && !is_foreign
            }
            None => self.verifies,
        }
    }
}

/// True for a path or a name with a weak hash.
fn is_weak(path: &str) -> bool {
    words(path)
        .iter()
        .any(|word| matches!(word.as_str(), "md5" | "sha1"))
}

/// True for words that name a value of a protocol.
fn is_foreign(words: &[String]) -> bool {
    words
        .iter()
        .any(|word| PROTOCOL_WORDS.contains(&word.as_str()))
}

fn is_stored_password(words: &[String]) -> bool {
    words.iter().any(|word| is_password_word(word)) && !is_foreign(words)
}

fn is_stored_hash(words: &[String]) -> bool {
    words
        .iter()
        .any(|word| STORED_WORDS.contains(&word.as_str()))
        && !is_foreign(words)
}

/// The places that the digest from `start` reaches in its function.
fn places_of<'a>(
    uses: &mut Option<Uses<'a>>,
    imports: &'a Names,
    selectors: &Rc<Selectors>,
    start: &SyntaxNode,
) -> Vec<Place> {
    let function = start.ancestors().find_map(ast::Fn::cast);
    let Some(body) = function.and_then(|function| function.body()) else {
        return Vec::new();
    };
    let range = body.syntax().text_range();
    let known = uses.take().filter(|uses| uses.range == range);
    uses.insert(known.unwrap_or_else(|| Uses::of(&body, imports, selectors)))
        .places(start)
}

/// A place that a digest reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A variable with the name of a password gets the digest.
    Kept,
    /// A field with the name of a password gets the digest.
    Written,
    /// The code compares the digest with a stored password.
    Stored,
    /// The code compares the digest with a value that a client sent, or with
    /// the elements of a list.
    Foreign,
    /// The search cannot read this use.
    Unknown,
    /// Another hash function gets the digest.
    Hashed,
}

impl Place {
    /// The place for a field that gets the digest. The program can send a
    /// request, or keep it.
    fn field(is_request: bool) -> Self {
        if is_request {
            Self::Unknown
        } else {
            Self::Written
        }
    }

    /// True for a use that shows a stored password.
    fn is_for_an_account(self) -> bool {
        matches!(self, Self::Kept | Self::Written | Self::Stored)
    }

    /// This place, when `name` is the name of a stored password.
    fn named(self, name: &str) -> Option<Self> {
        is_stored_password(&words(name)).then_some(self)
    }

    /// The place when only some builds have the use. It is no evidence for an
    /// account, and it still is evidence against one.
    fn in_some_builds(self) -> Self {
        match self {
            Self::Foreign | Self::Hashed => self,
            Self::Kept | Self::Written | Self::Stored | Self::Unknown => Self::Unknown,
        }
    }

    /// The place for a comparison with the value `name`. An element of a list
    /// with only a `hash` can be a refused password.
    fn other_side(name: &str, in_list: bool) -> Self {
        let words = words(name);
        if is_stored_password(&words) || (!in_list && is_stored_hash(&words)) {
            Self::Stored
        } else if in_list || is_foreign(&words) {
            Self::Foreign
        } else {
            Self::Unknown
        }
    }

    /// The place for a call of the function `path` with the digest, when it hashes
    /// again. A second weak hash protects nothing.
    fn hashed(path: &str, name: &str) -> Option<Self> {
        // A constructor such as `PasswordHash(digest)` keeps the digest.
        if name.starts_with(char::is_uppercase) {
            return None;
        }
        let is_encoder = name == "encode" && is_password(path);
        (is_encoder || is_hasher(&words(name))).then_some(if is_weak(path) {
            Self::Unknown
        } else {
            Self::Hashed
        })
    }
}

/// The code that gives a variable its value.
struct Source {
    /// `None` when the code does not show the value.
    value: Option<ast::Expr>,
    /// The variable is an element of the value.
    is_element: bool,
    /// The field of the value that a struct pattern gives to the variable.
    field: Option<String>,
}

impl<'a> Uses<'a> {
    fn of(body: &ast::BlockExpr, imports: &'a Names, selectors: &Rc<Selectors>) -> Self {
        let mut names: FxHashMap<String, Vec<SyntaxNode>> = FxHashMap::default();
        let paths = body.syntax().descendants().filter_map(ast::PathExpr::cast);
        for path in paths {
            if let Some(name) = variable(&path) {
                names.entry(name).or_default().push(path.syntax().clone());
            }
        }
        let calls = body.syntax().descendants().filter_map(ast::CallExpr::cast);
        for call in calls.filter(is_macro) {
            for (name, text) in captured(&call) {
                names.entry(name).or_default().push(text);
            }
        }
        Self {
            imports,
            range: body.syntax().text_range(),
            names,
            scopes: RefCell::default(),
            selectors: Rc::clone(selectors),
            steps: Cell::new(MAX_STEPS),
        }
    }

    /// Counts one step. False when the function has no steps left.
    fn step(&self) -> bool {
        self.charge(1)
    }

    fn charge(&self, steps: usize) -> bool {
        let left = self.steps.get().checked_sub(steps);
        self.steps.set(left.unwrap_or(0));
        left.is_some()
    }

    /// The places that the digest from `start` reaches, also through variables.
    fn places(&self, start: &SyntaxNode) -> Vec<Place> {
        let mut places = Vec::new();
        let mut seen: FxHashSet<TextSize> = FxHashSet::default();
        let mut open = vec![(start.clone(), false, false)];
        while let Some((from, is_conditional, was_selected)) = open.pop() {
            let mut found = Vec::new();
            let statement = self.climb(from.clone(), &mut found);
            let is_end = statement.is_none() && found.is_empty();
            let is_selected = was_selected || self.selectors.select(&from);
            if let Some(statement) = statement
                && seen.insert(statement.syntax().text_range().start())
            {
                let uses = self.uses_of(&statement, &mut found).into_iter();
                open.extend(uses.map(|place| {
                    let in_some = is_conditional || self.is_conditional(&place, &statement);
                    (place, in_some, is_selected)
                }));
            }
            // The use says nothing about new passwords when the data selects the
            // algorithm, also through a variable.
            if is_selected && found.iter().any(|place| place.is_for_an_account()) {
                found = vec![Place::Foreign];
            } else if is_selected && is_end {
                // The function returns the digest only for some of the data.
                found.push(Place::Unknown);
            }
            places.extend(found.into_iter().map(|place| {
                if is_conditional {
                    place.in_some_builds()
                } else {
                    place
                }
            }));
        }
        if self.steps.get() == 0 {
            places = vec![Place::Unknown];
        }
        places
    }

    /// The uses of the variable that gets the digest in `statement`.
    fn uses_of(&self, statement: &ast::LetStmt, places: &mut Vec<Place>) -> Vec<SyntaxNode> {
        let Some(name) = statement.pat().as_ref().and_then(whole_name) else {
            return Vec::new();
        };
        places.extend(Place::Kept.named(&name));
        let all = self.names.get(&name).into_iter().flatten();
        let mut uses: Vec<SyntaxNode> = all
            .filter(|place| self.names_the_variable(place, statement, &name))
            .cloned()
            .collect();
        // After a new value, the variable is not the digest. The new value itself
        // can still read it.
        let end = uses
            .iter()
            .filter_map(replacement)
            .map(|change| change.text_range().end())
            .min();
        if let Some(end) = end {
            uses.retain(|place| place.text_range().end() <= end);
            places.push(Place::Unknown);
        }
        uses
    }

    /// Climbs from a value to the code that uses it. The result is the `let`
    /// that names the value.
    fn climb(&self, mut node: SyntaxNode, places: &mut Vec<Place>) -> Option<ast::LetStmt> {
        while self.step() {
            let parent = node.parent()?;
            if let Some(statement) = ast::LetStmt::cast(parent.clone()) {
                return Some(statement);
            }
            if let Some(field) = ast::RecordExprField::cast(parent.clone()) {
                let name = field.field_name()?;
                let record = parent.ancestors().find_map(ast::RecordExpr::cast);
                let kind = record.and_then(|record| record.path()?.segment()?.name_ref());
                let is_request = kind.is_some_and(|kind| has_sent_word(&plain(&kind)));
                places.extend(Place::field(is_request).named(&plain(&name)));
                return None;
            }
            node = self.around(&node, &parent, places)?;
        }
        None
    }

    /// True when `place` is a use of the variable that `statement` makes.
    fn names_the_variable(&self, place: &SyntaxNode, statement: &ast::LetStmt, name: &str) -> bool {
        let of = statement.syntax();
        if place.text_range().start() < of.text_range().end() {
            return false;
        }
        for node in place.ancestors() {
            if !self.step() || ast::Fn::can_cast(node.kind()) {
                return false;
            }
            let scope = self.scope(&node);
            // The value of a `let` can still use the variable that it hides.
            let hides = scope.names.contains(name) && !ast::LetStmt::can_cast(node.kind());
            if hides {
                return false;
            }
            let parent = node.parent().map(|parent| parent.kind());
            if parent.is_some_and(ast::StmtList::can_cast)
                && let Some(last) = self.last_let(&node, name)
            {
                return last == *of;
            }
        }
        false
    }

    /// True when only some of the builds with `statement` have `place`.
    fn is_conditional(&self, place: &SyntaxNode, statement: &ast::LetStmt) -> bool {
        let block = statement.syntax().parent();
        place
            .ancestors()
            .take_while(|node| Some(node) != block.as_ref())
            .any(|node| self.step() && self.scope(&node).has_condition)
    }

    /// The last statement before `node` in its block that makes a variable with
    /// the name in a production build.
    fn last_let(&self, node: &SyntaxNode, name: &str) -> Option<SyntaxNode> {
        let mut before = std::iter::successors(node.prev_sibling(), SyntaxNode::prev_sibling);
        before.find(|sibling| {
            self.step()
                && ast::LetStmt::can_cast(sibling.kind())
                && !is_removed(sibling)
                && self.scope(sibling).names.contains(name)
        })
    }

    /// The scope of `node`. A node costs its size once, and then nothing.
    fn scope(&self, node: &SyntaxNode) -> Rc<Scope> {
        if let Some(scope) = self.scopes.borrow().get(node) {
            return Rc::clone(scope);
        }
        let mut size = 0;
        let has_condition = node
            .children()
            .inspect(|_| size += 1)
            .filter_map(ast::Attr::cast)
            .any(|attr| {
                Attribute::of(&attr)
                    .and_then(Attribute::condition)
                    .is_some()
            });
        let names = patterns(node)
            .iter()
            .flat_map(SyntaxNode::descendants)
            .inspect(|_| size += 1)
            .filter_map(ast::IdentPat::cast)
            .filter_map(|ident| ident.name())
            .map(|name| plain_name(&name))
            .collect();
        self.charge(size);
        let scope = Rc::new(Scope {
            has_condition,
            names,
            size,
        });
        let mut scopes = self.scopes.borrow_mut();
        scopes.insert(node.clone(), Rc::clone(&scope));
        scope
    }

    /// The code that gives the variable `name` its value at `place`.
    fn source(&self, place: &SyntaxNode, name: &str) -> Option<Source> {
        for node in place.ancestors() {
            if !self.step() || ast::Fn::can_cast(node.kind()) {
                return None;
            }
            let scope = self.scope(&node);
            if !ast::LetStmt::can_cast(node.kind())
                && scope.names.contains(name)
                && self.charge(scope.size)
                && let Some(source) = binding(&node, place, name)
            {
                let field = patterns(&node).and_then(|pattern| pattern_field(&pattern, name));
                return Some(Source { field, ..source });
            }
            let parent = node.parent().map(|parent| parent.kind());
            if parent.is_some_and(ast::StmtList::can_cast)
                && let Some(last) = self.last_let(&node, name)
            {
                let field = patterns(&last).and_then(|pattern| pattern_field(&pattern, name));
                return Some(Source {
                    value: ast::LetStmt::cast(last)?.initializer(),
                    is_element: false,
                    field,
                });
            }
        }
        None
    }

    /// The place for a comparison of the digest with `other`. A digest that the
    /// function makes itself is not stored.
    fn compared(&self, other: Option<&ast::Expr>) -> Place {
        match self.other_side(other) {
            Place::Stored if self.is_made_here(other) => Place::Unknown,
            place => place,
        }
    }

    /// The place that the origin of `other` gives.
    fn other_side(&self, other: Option<&ast::Expr>) -> Place {
        let mut in_list = false;
        // A part of a value has a name of its own.
        let mut is_part = false;
        let mut is_account = false;
        // The expression before this one is a field with the name of a password.
        let mut is_field = false;
        let mut next = other.cloned();
        while let Some(value) = next.filter(|_| self.step()) {
            let source = self.source_of(&value);
            if let Some(field) = source.as_ref().and_then(|source| source.field.as_deref()) {
                is_part = true;
                is_account |= is_stored_password(&words(field));
            }
            let is_element =
                source.as_ref().is_some_and(|source| source.is_element) || is_list_index(&value);
            // In a web service, `data` is often the state of the program, and
            // `data.password` is often a value from the request.
            let is_known = source.is_some() || (is_part && !is_field && is_data(&value));
            if is_sent(&value, is_known) || (is_element && !is_part) {
                return Place::Foreign;
            }
            in_list |= is_element;
            is_field = false;
            if reads_a_part(&value) {
                let name = name_of(&value);
                let is_password = name.is_some_and(|name| is_stored_password(&words(&name)));
                is_part = true;
                is_account |= is_password;
                is_field = is_password && matches!(value, ast::Expr::FieldExpr(_));
            }
            next = source.map_or_else(|| base(&value), |source| source.value);
        }
        let name = other.and_then(name_of);
        // The field `password_hash` of an element is no refused password.
        let in_list = in_list && !is_account;
        name.map_or(Place::Unknown, |name| Place::other_side(&name, in_list))
    }

    /// True when the function makes the value of `expr` with a weak hash.
    fn is_made_here(&self, expr: Option<&ast::Expr>) -> bool {
        let mut next = expr.cloned();
        while let Some(value) = next.filter(|value| self.step() && !reads_a_part(value)) {
            if self.makes_a_weak_hash(&value) {
                return true;
            }
            next = match self.source_of(&value) {
                Some(source) if source.field.is_some() => None,
                Some(source) => source.value,
                None => base(&value),
            };
        }
        false
    }

    /// True for a call such as `md5::compute(input)`, also in a `format!`.
    fn makes_a_weak_hash(&self, value: &ast::Expr) -> bool {
        let mut open = vec![(value.clone(), false)];
        while let Some((value, in_text)) = open.pop() {
            if !self.step() {
                return false;
            }
            if let ast::Expr::CallExpr(call) = &value
                && let Some(ast::Expr::PathExpr(callee)) = call.expr()
                && let Some(path) = callee.path()
            {
                let mut names = self.imports.resolve(&path);
                names.push(callee.syntax().text().to_string());
                if names.iter().any(|name| is_weak(name)) {
                    return true;
                }
                if !in_text && is_macro(call) && names.iter().any(|name| name == "format") {
                    open.extend(arguments(call).into_iter().map(|arg| (arg, true)));
                    continue;
                }
            }
            if in_text {
                open.extend(base(&value).map(|value| (value, true)));
            }
        }
        false
    }

    /// The code that gives a variable its value, when `expr` is one.
    fn source_of(&self, expr: &ast::Expr) -> Option<Source> {
        let ast::Expr::PathExpr(path) = expr else {
            return None;
        };
        self.source(path.syntax(), &variable(path)?)
    }

    /// The expression that gives the value of `node` in another form. The places
    /// that end the way go to `places`.
    fn around(
        &self,
        node: &SyntaxNode,
        parent: &SyntaxNode,
        places: &mut Vec<Place>,
    ) -> Option<SyntaxNode> {
        if let Some(bin) = ast::BinExpr::cast(parent.clone()) {
            return self.operand(node, &bin, places);
        }
        if let Some(call) = ast::MethodCallExpr::cast(parent.clone()) {
            if is_comparison(call.name_ref()?.text()) {
                places.push(self.compared(arguments(&call).first()));
                return None;
            }
            if self.hashes_again(&call) {
                places.push(Place::Hashed);
                return None;
            }
            return keeps(&call).then(|| parent.clone());
        }
        if ast::ArgList::can_cast(parent.kind()) {
            return self.argument(node, &parent.parent()?, places);
        }
        // The function that calls the closure gives its result.
        if ast::ClosureExpr::can_cast(parent.kind()) {
            let call = ast::MethodCallExpr::cast(parent.parent()?.parent()?)?;
            return keeps(&call).then(|| call.syntax().clone());
        }
        gives_the_value(node, parent).then(|| parent.clone())
    }

    /// True when a method such as `map` gives its receiver to another hash
    /// function.
    fn hashes_again(&self, call: &ast::MethodCallExpr) -> bool {
        let is_map = call
            .name_ref()
            .is_some_and(|name| matches!(name.text(), "and_then" | "map"));
        let Some(list) = call.arg_list().filter(|_| is_map) else {
            return false;
        };
        list.syntax()
            .descendants()
            .any(|node| self.step() && self.calls_a_hasher(&node, &list))
    }

    /// Reads an operator on the digest.
    fn operand(
        &self,
        node: &SyntaxNode,
        bin: &ast::BinExpr,
        places: &mut Vec<Place>,
    ) -> Option<SyntaxNode> {
        let (left, right) = (bin.lhs()?, bin.rhs()?);
        let is_left = left.syntax() == node;
        match bin.op_kind()? {
            ast::BinaryOp::CmpOp(ast::CmpOp::Eq { .. }) => {
                places.push(self.compared(Some(if is_left { &right } else { &left })));
                None
            }
            ast::BinaryOp::ArithOp(ast::ArithOp::Add) => Some(bin.syntax().clone()),
            ast::BinaryOp::Assignment { op: None } if !is_left => {
                // `name = value` in a macro call is an argument.
                if bin
                    .syntax()
                    .parent()
                    .is_some_and(|list| ast::ArgList::can_cast(list.kind()))
                {
                    return Some(bin.syntax().clone());
                }
                let place = if matches!(left, ast::Expr::PathExpr(_)) {
                    Place::Kept
                } else {
                    Place::field(base(&left).is_some_and(|base| is_sent(&base, false)))
                };
                places.extend(name_of(&left).and_then(|name| place.named(&name)));
                None
            }
            _ => None,
        }
    }

    /// Reads a method call with the digest as an argument.
    fn method_argument(
        &self,
        call: &ast::MethodCallExpr,
        places: &mut Vec<Place>,
    ) -> Option<SyntaxNode> {
        let name = call.name_ref()?;
        let name = name.text();
        let is_encoder = name == "encode";
        if is_comparison(name) {
            places.push(self.compared(call.receiver().as_ref()));
        } else if MEMBER_METHODS.contains(&name) {
            places.push(Place::Foreign);
        } else if is_hash_method(name) || (is_encoder && has_password_name(call.receiver())) {
            places.push(Place::Hashed);
        } else if is_encoder {
            return Some(call.syntax().clone());
        }
        None
    }

    /// Reads a call with the digest as an argument.
    fn argument(
        &self,
        node: &SyntaxNode,
        outer: &SyntaxNode,
        places: &mut Vec<Place>,
    ) -> Option<SyntaxNode> {
        if let Some(call) = ast::MethodCallExpr::cast(outer.clone()) {
            return self.method_argument(&call, places);
        }
        let call = ast::CallExpr::cast(outer.clone())?;
        let ast::Expr::PathExpr(callee) = call.expr()? else {
            return None;
        };
        let name = plain(&callee.path()?.segment()?.name_ref()?);
        let args = arguments(&call);
        // Each use of the digest in one long call reads all of its arguments.
        if !self.charge(args.len()) {
            return None;
        }
        if let [one, two] = args.as_slice()
            && compares(&name)
        {
            let other = if one.syntax() == node { two } else { one };
            places.push(self.compared(Some(other)));
            return None;
        }
        if let Some(place) = self.hashed(&callee, &name, Some(node)) {
            places.push(place);
            return None;
        }
        WRAPS.contains(&name.as_str()).then(|| outer.clone())
    }

    /// The place for a call of `callee` with the digest in the argument `own`, when
    /// it hashes again.
    fn hashed(
        &self,
        callee: &ast::PathExpr,
        name: &str,
        own: Option<&SyntaxNode>,
    ) -> Option<Place> {
        // An import can hide the crate of the function.
        let mut path = format!(
            "{}::{}",
            callee.syntax().text(),
            self.imports.resolve(&callee.path()?).join("::")
        );
        // Another argument can name the algorithm, as `MessageDigest::md5()` does.
        let call = callee.syntax().parent().and_then(ast::CallExpr::cast);
        for arg in call.iter().flat_map(arguments) {
            if Some(arg.syntax()) == own {
                continue;
            }
            let mut value = arg;
            while let Some(next) = self.source_of(&value).and_then(|source| source.value) {
                value = next;
            }
            if let Some(algorithm) = algorithm_path(&value) {
                path.push_str("::");
                path.push_str(&algorithm.syntax().text().to_string());
            }
        }
        Place::hashed(&path, name)
    }

    /// True when `node` calls another hash function. An argument in `list` is a
    /// function that the method with this list calls.
    fn calls_a_hasher(&self, node: &SyntaxNode, list: &ast::ArgList) -> bool {
        if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
            return call
                .name_ref()
                .is_some_and(|name| is_hash_method(&plain(&name)));
        }
        let is_called = node.parent().is_some_and(|parent| {
            ast::CallExpr::can_cast(parent.kind()) || parent == *list.syntax()
        });
        let path = ast::PathExpr::cast(node.clone()).filter(|_| is_called);
        path.and_then(|path| {
            let name = plain(&path.path()?.segment()?.name_ref()?);
            self.hashed(&path, &name, None)
        }) == Some(Place::Hashed)
    }
}

/// True for an element of a list, as in `list[index]`. A text is the name of a
/// column, and a range or a number gives a part of one value.
fn is_list_index(expr: &ast::Expr) -> bool {
    let ast::Expr::IndexExpr(index) = expr else {
        return false;
    };
    let index = index.index();
    index.is_some_and(|index| !matches!(index, ast::Expr::Literal(_) | ast::Expr::RangeExpr(_)))
}

/// The text of the column in `row["password"]`.
fn column(index: &ast::IndexExpr) -> Option<String> {
    let ast::Expr::Literal(column) = index.index()? else {
        return None;
    };
    let text = column.syntax().text().to_string();
    text.starts_with('"').then_some(text)
}

/// The variables in the placeholders of a macro call, each with the text that
/// reads it.
fn captured(call: &ast::CallExpr) -> Vec<(String, SyntaxNode)> {
    let args = arguments(call);
    let own: Vec<String> = args.iter().filter_map(named_argument).collect();
    args.iter()
        .filter(|arg| matches!(arg, ast::Expr::Literal(_)))
        .flat_map(|text| {
            let (names, _) = placeholders(&text.syntax().text().to_string());
            names.into_iter().map(|name| (name, text.syntax().clone()))
        })
        .filter(|(name, _)| !own.contains(name))
        .collect()
}

/// True for a function such as `hex::decode`.
fn is_decoder(name: &str) -> bool {
    words(name).iter().any(|word| word == "decode")
}

/// The expression that `expr` reads its value from.
fn base(expr: &ast::Expr) -> Option<ast::Expr> {
    match expr {
        ast::Expr::RefExpr(inner) => inner.expr(),
        ast::Expr::ParenExpr(inner) => inner.expr(),
        ast::Expr::PrefixExpr(inner) => inner.expr(),
        ast::Expr::TryExpr(inner) => inner.expr(),
        ast::Expr::AwaitExpr(inner) => inner.expr(),
        ast::Expr::IndexExpr(inner) => inner.base(),
        ast::Expr::FieldExpr(field) => field.expr(),
        ast::Expr::CallExpr(call) => {
            let ast::Expr::PathExpr(callee) = call.expr()? else {
                return None;
            };
            let name = plain(&callee.path()?.segment()?.name_ref()?);
            let mut args = arguments(call);
            let gives_it = WRAPS.contains(&name.as_str()) || is_decoder(&name);
            (args.len() == 1 && gives_it).then(|| args.remove(0))
        }
        ast::Expr::MethodCallExpr(call) => {
            let name = plain(&call.name_ref()?);
            if is_decoder(&name) {
                return arguments(call)
                    .into_iter()
                    .next()
                    .or_else(|| call.receiver());
            }
            // A call with arguments, such as a query, often gives a new value.
            let reads = arguments(call).is_empty()
                || KEEPS.contains(&name.as_str())
                || LIST_METHODS.contains(&name.as_str())
                || READS.contains(&name.as_str())
                || TEXT_PARTS.contains(&name.as_str());
            call.receiver().filter(|_| reads)
        }
        _ => None,
    }
}

/// True for a field, a column or a getter. A part of a text is none of them.
fn reads_a_part(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::FieldExpr(_) => true,
        ast::Expr::IndexExpr(index) => column(index).is_some(),
        ast::Expr::MethodCallExpr(call) => call.name_ref().is_some_and(|name| {
            !KEEPS.contains(&name.text()) && !TEXT_PARTS.contains(&name.text())
        }),
        _ => false,
    }
}

fn has_sent_word(name: &str) -> bool {
    words(name)
        .iter()
        .any(|word| SENT_WORDS.contains(&word.as_str()))
}

fn is_data(expr: &ast::Expr) -> bool {
    matches!(expr, ast::Expr::PathExpr(path) if variable(path).as_deref() == Some("data"))
}

/// True for a value with the name of data that a client sent, as in
/// `self.form.password`. A local variable with the name `data` or `response` can
/// have any value, and a field `data` is a part of the value that has it. A
/// database also has a method `query`.
fn is_sent(expr: &ast::Expr, is_local: bool) -> bool {
    if let ast::Expr::MethodCallExpr(call) = expr
        && call
            .name_ref()
            .is_some_and(|name| matches!(name.text(), "data" | "query"))
    {
        return call
            .receiver()
            .is_some_and(|receiver| !is_data(&receiver) && is_sent(&receiver, false));
    }
    let name = match expr {
        ast::Expr::PathExpr(path) => variable(path),
        ast::Expr::FieldExpr(field) => field.name_ref().map(|name| plain(&name)),
        ast::Expr::MethodCallExpr(call) => call.name_ref().map(|name| plain(&name)),
        _ => None,
    };
    let is_field = matches!(expr, ast::Expr::FieldExpr(_));
    name.is_some_and(|name| {
        if is_field && name == "data" {
            return false;
        }
        let is_named = SENT.contains(&name.as_str()) || has_sent_word(&name);
        is_named && !(is_local && matches!(name.as_str(), "data" | "response"))
    })
}

/// True when `parent` has the value of `node`, or passes it on.
fn gives_the_value(node: &SyntaxNode, parent: &SyntaxNode) -> bool {
    use SyntaxKind as K;
    let is = |part: Option<ast::Expr>| part.is_some_and(|part| part.syntax() == node);
    match parent.kind() {
        // A statement with a `;` gives no value.
        K::STMT_LIST => !ast::Stmt::can_cast(node.kind()),
        K::REF_EXPR
        | K::TRY_EXPR
        | K::PAREN_EXPR
        | K::AWAIT_EXPR
        | K::PREFIX_EXPR
        | K::FIELD_EXPR
        | K::CAST_EXPR
        | K::BLOCK_EXPR
        | K::MATCH_ARM_LIST
        // The path of a call is its function.
        | K::CALL_EXPR => true,
        K::INDEX_EXPR => is(ast::IndexExpr::cast(parent.clone()).and_then(|found| found.base())),
        K::IF_EXPR => !is(ast::IfExpr::cast(parent.clone()).and_then(|found| found.condition())),
        K::MATCH_ARM => is(ast::MatchArm::cast(parent.clone()).and_then(|arm| arm.expr())),
        K::MATCH_EXPR => !is(ast::MatchExpr::cast(parent.clone()).and_then(|found| found.expr())),
        _ => false,
    }
}

/// The call that hashes with the algorithm that `path` names, for example
/// `hash(MessageDigest::md5(), password)`.
fn hash_call(path: &SyntaxNode) -> Option<SyntaxNode> {
    let list = path.ancestors().skip(1).find(|node| {
        !matches!(
            node.kind(),
            SyntaxKind::CALL_EXPR | SyntaxKind::REF_EXPR | SyntaxKind::PAREN_EXPR
        )
    })?;
    ast::ArgList::cast(list)?.syntax().parent()
}

fn has_password_name(expr: Option<ast::Expr>) -> bool {
    expr.and_then(|expr| name_of(&expr))
        .is_some_and(|name| is_password(&name))
}

/// True for a method that hashes its argument. The setter `password_hash` keeps
/// it, and `hash_password` hashes it.
fn is_hash_method(name: &str) -> bool {
    let words = words(name);
    let is_setter = words
        .iter()
        .skip_while(|word| !is_password_word(word) && *word != "pass")
        .any(|word| matches!(word.as_str(), "digest" | "hash"));
    !is_setter && is_hasher(&words)
}

fn is_hasher(words: &[String]) -> bool {
    let stores = words
        .first()
        .is_some_and(|word| STORES.contains(&word.as_str()))
        // As in `find_by_hash` and `digest_to_hex`.
        || words.iter().any(|word| matches!(word.as_str(), "by" | "to"));
    !stores
        && words
            .iter()
            .any(|word| HASHER_WORDS.contains(&word.as_str()))
}

fn keeps(call: &ast::MethodCallExpr) -> bool {
    call.name_ref()
        .is_some_and(|name| KEEPS.contains(&name.text()))
}

/// True for a method that compares its receiver with its argument.
fn is_comparison(name: &str) -> bool {
    matches!(name, "eq" | "ne" | "eq_ignore_ascii_case" | "ct_eq")
}

/// True for the name of a function that compares its two arguments, for example
/// `constant_time_eq`.
fn compares(name: &str) -> bool {
    words(name)
        .iter()
        .any(|word| matches!(word.as_str(), "eq" | "equal" | "equals" | "compare"))
}

/// The name of a value: the last field, variable, constant or column, or the
/// column in `row.get("password")`.
fn name_of(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::RefExpr(inner) => name_of(&inner.expr()?),
        ast::Expr::ParenExpr(inner) => name_of(&inner.expr()?),
        ast::Expr::PrefixExpr(inner) => name_of(&inner.expr()?),
        ast::Expr::TryExpr(inner) => name_of(&inner.expr()?),
        ast::Expr::AwaitExpr(inner) => name_of(&inner.expr()?),
        ast::Expr::IndexExpr(inner) => column(inner).or_else(|| name_of(&inner.base()?)),
        ast::Expr::PathExpr(path) => Some(plain(&path.path()?.segment()?.name_ref()?)),
        ast::Expr::FieldExpr(field) => Some(plain(&field.name_ref()?)),
        ast::Expr::CallExpr(call) => {
            let args = arguments(call);
            match (&call.expr()?, args.as_slice()) {
                (ast::Expr::PathExpr(callee), [arg]) => {
                    let name = plain(&callee.path()?.segment()?.name_ref()?);
                    WRAPS.contains(&name.as_str()).then(|| name_of(arg))?
                }
                _ => None,
            }
        }
        ast::Expr::MethodCallExpr(call) => {
            let name = plain(&call.name_ref()?);
            let args = arguments(call);
            match (name.as_str(), args.as_slice()) {
                ("get" | "try_get" | "get_str", [ast::Expr::Literal(column)]) => {
                    Some(column.syntax().text().to_string())
                }
                (_, []) if KEEPS.contains(&name.as_str()) => name_of(&call.receiver()?),
                (_, []) => Some(name),
                ("expect" | "unwrap_or" | "unwrap_or_else", _) => name_of(&call.receiver()?),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The name in a path with one segment.
fn variable(path: &ast::PathExpr) -> Option<String> {
    let path = path.path()?;
    if path.qualifier().is_some() {
        return None;
    }
    Some(plain(&path.segment()?.name_ref()?))
}

fn plain(name: &ast::NameRef) -> String {
    name.text().trim_start_matches("r#").to_owned()
}

/// The name that a pattern gives to the whole value.
fn whole_name(pat: &ast::Pat) -> Option<String> {
    match pat {
        ast::Pat::IdentPat(ident) if ident.pat().is_none() => Some(plain_name(&ident.name()?)),
        _ => None,
    }
}

/// The code that can give the variable at `place` a new value: an assignment, a
/// method such as `clear`, or a `&mut` that goes to a variable or a function. A
/// function such as `Digest::update` only feeds the hash.
fn replacement(place: &SyntaxNode) -> Option<SyntaxNode> {
    use SyntaxKind as K;
    let mut node = place.clone();
    let mut is_borrowed = false;
    let mut parent = node.parent()?;
    while matches!(
        parent.kind(),
        K::PAREN_EXPR | K::TUPLE_EXPR | K::ARRAY_EXPR | K::PREFIX_EXPR | K::REF_EXPR
    ) {
        let borrow = ast::RefExpr::cast(parent.clone());
        is_borrowed |= borrow.is_some_and(|borrow| borrow.mut_token().is_some());
        node = parent;
        parent = node.parent()?;
    }
    if let Some(bin) = ast::BinExpr::cast(parent.clone()) {
        let is_new = matches!(bin.op_kind(), Some(ast::BinaryOp::Assignment { op: None }))
            && (is_borrowed || bin.lhs().is_some_and(|left| *left.syntax() == node));
        return is_new.then_some(parent);
    }
    if let Some(call) = ast::MethodCallExpr::cast(parent.clone()) {
        let name = call.name_ref()?;
        return REPLACES.contains(&name.text()).then_some(parent);
    }
    if !is_borrowed {
        return None;
    }
    if !ast::ArgList::can_cast(parent.kind()) {
        return Some(parent);
    }
    let call = parent.parent()?;
    (!feeds(&call)).then_some(call)
}

/// True for a call that reads or feeds the hash object in its `&mut` argument.
fn feeds(call: &SyntaxNode) -> bool {
    let name = match (
        ast::MethodCallExpr::cast(call.clone()),
        ast::CallExpr::cast(call.clone()),
    ) {
        (Some(method), _) => method.name_ref(),
        (_, Some(call)) => match call.expr() {
            Some(ast::Expr::PathExpr(callee)) => {
                callee.path().and_then(|path| path.segment()?.name_ref())
            }
            _ => None,
        },
        _ => None,
    };
    name.is_some_and(|name| {
        words(&plain(&name))
            .iter()
            .any(|word| FEED_WORDS.contains(&word.as_str()))
    })
}

/// True when a pattern in `node` makes a variable with the name.
fn has_name(node: &SyntaxNode, name: &str) -> bool {
    node.descendants()
        .filter_map(ast::IdentPat::cast)
        .filter_map(|ident| ident.name())
        .any(|found| plain_name(&found) == name)
}

/// The parts of `node` with the patterns whose variables it has.
fn patterns(node: &SyntaxNode) -> Option<SyntaxNode> {
    use SyntaxKind as K;
    let syntax = |part: ast::Pat| part.syntax().clone();
    let node = node.clone();
    match node.kind() {
        K::CLOSURE_EXPR => Some(ast::ClosureExpr::cast(node)?.param_list()?.syntax().clone()),
        K::MATCH_ARM => ast::MatchArm::cast(node)?.pat().map(syntax),
        K::FOR_EXPR => ast::ForExpr::cast(node)?.pat().map(syntax),
        K::LET_STMT => ast::LetStmt::cast(node)?.pat().map(syntax),
        K::IF_EXPR => Some(ast::IfExpr::cast(node)?.condition()?.syntax().clone()),
        K::WHILE_EXPR => Some(ast::WhileExpr::cast(node)?.condition()?.syntax().clone()),
        _ => None,
    }
}

/// The field that a struct pattern gives to the variable `name`, as in
/// `User { password_hash: name, .. }`.
fn pattern_field(pattern: &SyntaxNode, name: &str) -> Option<String> {
    let ident = pattern
        .descendants()
        .filter_map(ast::IdentPat::cast)
        .find(|ident| ident.name().is_some_and(|found| plain_name(&found) == name))?;
    let field = ident
        .syntax()
        .ancestors()
        .find_map(ast::RecordPatField::cast)?;
    let field = field.field_name()?.to_string();
    Some(field.trim_start_matches("r#").to_owned())
}

/// The value of the variable `name` that `node` makes, for the code at `place`.
/// `None` when the variable does not exist at `place`.
fn binding(node: &SyntaxNode, place: &SyntaxNode, name: &str) -> Option<Source> {
    let at = place.text_range();
    let is_in = |part: &SyntaxNode| part.text_range().contains_range(at);
    let source = |value, is_element| {
        Some(Source {
            value,
            is_element,
            field: None,
        })
    };
    if ast::ClosureExpr::can_cast(node.kind()) {
        let call = node.parent().and_then(|list| list.parent());
        let call = call.and_then(ast::MethodCallExpr::cast);
        let name = call.as_ref().and_then(ast::MethodCallExpr::name_ref);
        let is_element = name.is_some_and(|name| LIST_METHODS.contains(&name.text()));
        return source(call.and_then(|call| call.receiver()), is_element);
    }
    if ast::MatchArm::can_cast(node.kind()) {
        let found = node.ancestors().find_map(ast::MatchExpr::cast);
        return source(found.and_then(|found| found.expr()), false);
    }
    if let Some(found) = ast::ForExpr::cast(node.clone()) {
        let list = found.iterable()?;
        return source(Some(list.clone()), true).filter(|_| !is_in(list.syntax()));
    }
    let condition = patterns(node)?;
    // The variable of an `if let` does not exist in the `else` branch.
    let other = ast::IfExpr::cast(node.clone()).and_then(|found| found.else_branch());
    let is_other = other.is_some_and(|other| match other {
        ast::ElseBranch::Block(block) => is_in(block.syntax()),
        ast::ElseBranch::IfExpr(inner) => is_in(inner.syntax()),
    });
    let lets = condition.descendants().filter_map(ast::LetExpr::cast);
    let found = lets
        .filter(|found| !is_other && found.syntax().text_range().end() <= at.start())
        .filter(|found| found.pat().is_some_and(|pat| has_name(pat.syntax(), name)))
        .last()?;
    let value = found.expr();
    let is_element = matches!(
        &value,
        Some(ast::Expr::MethodCallExpr(call))
            if call.name_ref().is_some_and(|name| name.text() == "next")
    );
    source(value, is_element && ast::WhileExpr::can_cast(node.kind()))
}

/// The path of an algorithm in an argument such as `MessageDigest::md5()` or
/// `&digest::SHA256`. A variable has a path of one name.
fn algorithm_path(arg: &ast::Expr) -> Option<ast::Path> {
    let path = match arg {
        ast::Expr::RefExpr(inner) => return algorithm_path(&inner.expr()?),
        ast::Expr::CallExpr(call) if arguments(call).is_empty() => match call.expr()? {
            ast::Expr::PathExpr(path) => path.path()?,
            _ => return None,
        },
        ast::Expr::PathExpr(path) => path.path()?,
        _ => return None,
    };
    path.qualifier().is_some().then_some(path)
}
