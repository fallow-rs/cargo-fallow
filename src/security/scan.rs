//! Reads the security candidates of one parsed file.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{
    AstNode, AstToken, NodeOrToken, SyntaxKind, SyntaxNode, TextRange, TextSize, WalkEvent,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::attrs::{item_path, plain_name};
use crate::parse::{Edition, with_parsed};
use crate::security::flow::{
    EXPRESSION_MACROS, Exit, Flow, Origin, Text, Value, assign, leaves, read_into,
};
use crate::security::places::borrowed;
use crate::security::{Rule, commands, crypto, randomness, secrets, transport};
use crate::structure::cfg::{Attribute, Condition, is_removed};
use crate::structure::imports::Names;
use crate::structure::source::LineIndex;

/// One candidate with its offset.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The rule.
    pub rule: Rule,
    /// True when the evidence is strong enough for a run without `--candidates`.
    pub high: bool,
    /// The offset of the sink.
    pub at: TextSize,
    /// The part of the finding id that names the candidate: never a secret.
    pub subject: String,
    /// What is wrong.
    pub message: String,
    /// The origin of outside data that reaches the sink.
    pub origin: Option<Origin>,
    /// The name that gets the result of a hash, or an empty text.
    pub role: String,
    /// The library that the code names, or `None` when the rule does not
    /// depend on one.
    pub library: Option<String>,
}

/// One candidate as plain data.
#[derive(Debug, Clone)]
pub struct Hit {
    /// The candidate.
    pub candidate: Candidate,
    /// The function around the candidate, or an empty text.
    pub function: String,
    /// The path of the item with the candidate, for the id of a finding.
    pub item: String,
    /// The `cfg` conditions around the candidate, in the same file.
    pub conditions: Vec<Condition>,
    /// The conditions around each later call that makes the candidate sure. The
    /// list is empty when the candidate itself has the evidence.
    pub proofs: Vec<Vec<Condition>>,
    /// The line and the column of the sink.
    pub place: (u32, u32),
    /// The line and the column of the source.
    pub source: Option<(u32, u32)>,
}

/// The state of the scan of one file.
pub struct Scan<'a> {
    /// The names of the file.
    pub names: &'a Names,
    /// The candidates so far.
    pub found: Vec<Candidate>,
    /// The index in `found` of each hash object that a `let` names, by the
    /// start of the `let`.
    pub hashers: FxHashMap<TextSize, usize>,
    /// The offsets of the later calls that give a password to a hash object, by
    /// the index of the object in `found`.
    pub proofs: FxHashMap<usize, Vec<TextSize>>,
    /// The offsets of the string literals that a request already used.
    pub used_texts: FxHashSet<TextSize>,
    /// True when the text of the file names a format that fixes a hash.
    pub names_a_format: bool,
    /// True when the file uses an HTTP client.
    pub has_http_client: bool,
}

/// Reads the candidates of `file`.
pub fn scan(file: &ast::SourceFile, text: &str, edition: Edition) -> Vec<Hit> {
    if !mentions_a_rule(text) {
        return Vec::new();
    }
    // The parser gives the arguments of a macro as tokens. The same text with
    // a function call has the same offsets, and it gives expressions.
    let calls = macros_as_calls(file, text);
    with_parsed(&calls, edition, scan_tree).unwrap_or_else(|_| scan_tree(file, text))
}

/// True when the text has a word that at least one rule needs.
fn mentions_a_rule(text: &str) -> bool {
    const WORDS: [&str; 24] = [
        "http://",
        "md5",
        "Md5",
        "md4",
        "md2",
        "sha1",
        "Sha1",
        "SHA1",
        "des",
        "rc4",
        "rc2",
        "ecb",
        "blowfish",
        "cast5",
        "Command",
        "libc",
        "Library",
        "fastrand",
        "SmallRng",
        "seed_from_u64",
        "nanorand",
        "oorandom",
        "rand_",
        "\"",
    ];
    WORDS.iter().any(|word| text.contains(word))
}

/// The text with each macro of [`EXPRESSION_MACROS`] as a call, and each
/// `vec![..]` as a reference to an array.
fn macros_as_calls(file: &ast::SourceFile, text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    // A macro of the file can have the name of a macro of the library.
    let own: Vec<String> = file
        .syntax()
        .descendants()
        .filter_map(ast::MacroRules::cast)
        .filter_map(|rules| Some(plain_name(&rules.name()?)))
        .collect();
    let tokens = file
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token);
    let mut last: [Option<ra_ap_syntax::SyntaxToken>; 2] = [None, None];
    for token in tokens {
        if let [Some(name), Some(bang)] = &last
            && bang.kind() == SyntaxKind::BANG
            && name.kind() == SyntaxKind::IDENT
        {
            let start = usize::from(name.text_range().start());
            let end = usize::from(bang.text_range().end());
            let list = matches!(token.kind(), SyntaxKind::L_BRACK) && name.text() == "vec";
            let known = EXPRESSION_MACROS.contains(&name.text())
                && !own.iter().any(|own| own == name.text());
            if token.kind() == SyntaxKind::L_PAREN && known {
                bytes[end - 1] = b' ';
            } else if list {
                bytes[start..end].fill(b' ');
                bytes[end - 1] = b'&';
            }
        }
        last = [last[1].take(), Some(token)];
    }
    // Each change replaces ASCII bytes with ASCII bytes.
    String::from_utf8(bytes).unwrap_or_else(|_| text.to_owned())
}

fn scan_tree(file: &ast::SourceFile, text: &str) -> Vec<Hit> {
    let names = Names::of(file);
    let consts = string_constants(file);
    let mut scan = Scan {
        names: &names,
        found: Vec::new(),
        hashers: FxHashMap::default(),
        proofs: FxHashMap::default(),
        used_texts: FxHashSet::default(),
        names_a_format: crypto::names_a_format(text),
        has_http_client: transport::has_client(file, &names),
    };
    let mut walk = file.syntax().preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if is_no_production_code(&node) {
            walk.skip_subtree();
        } else if let Some(function) = ast::Fn::cast(node.clone()) {
            if let Some(body) = function.body() {
                read_body(&mut scan, &consts, &function, &body);
            }
        } else if let Some(path) = ast::Path::cast(node) {
            crypto::cipher(&mut scan, &path);
        }
    }
    // The literals come last: a request has more evidence than its URL alone.
    read_literals(&mut scan, file);
    hits(scan.found, &scan.proofs, file, &LineIndex::new(text))
}

/// Reads each string literal of the production code outside the attributes.
fn read_literals(scan: &mut Scan<'_>, file: &ast::SourceFile) {
    let mut walk = file.syntax().preorder_with_tokens();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(node))
                if is_no_production_code(&node) || node.kind() == SyntaxKind::ATTR =>
            {
                walk.skip_subtree();
            }
            WalkEvent::Enter(NodeOrToken::Token(token)) => {
                if let Some(literal) = literal_text(&token) {
                    secrets::literal(scan, &token, &literal);
                    transport::literal(scan, &literal);
                }
            }
            _ => {}
        }
    }
}

/// The candidates with their places, sorted by line, rule, subject and column.
fn hits(
    found: Vec<Candidate>,
    proofs: &FxHashMap<usize, Vec<TextSize>>,
    file: &ast::SourceFile,
    index: &LineIndex<'_>,
) -> Vec<Hit> {
    let regions = regions(file);
    let conditions = |at: TextSize| -> Vec<Condition> {
        regions_at(&regions, at)
            .flat_map(|region| region.conditions.iter().cloned())
            .collect()
    };
    let mut hits: Vec<Hit> = found
        .into_iter()
        .enumerate()
        .map(|(position, candidate)| Hit {
            function: regions_at(&regions, candidate.at)
                .find_map(|region| region.function.clone())
                .unwrap_or_default(),
            item: file
                .syntax()
                .token_at_offset(candidate.at)
                .right_biased()
                .and_then(|token| token.parent())
                .map_or_default(|node| item_path(&node)),
            conditions: conditions(candidate.at),
            proofs: proofs
                .get(&position)
                .into_iter()
                .flatten()
                .map(|&at| conditions(at))
                .collect(),
            place: index.position(candidate.at),
            source: candidate
                .origin
                .as_ref()
                .map(|origin| index.position(origin.at)),
            candidate,
        })
        .collect();
    hits.sort_by_key(|hit| {
        (
            hit.place.0,
            hit.candidate.rule,
            hit.candidate.subject.clone(),
            hit.place.1,
        )
    });
    hits
}

/// A node that says something about the code in it: a function, or a node with
/// a `cfg` condition.
struct Region {
    range: TextRange,
    /// The index of the region around this one.
    parent: Option<usize>,
    /// The name of a function.
    function: Option<String>,
    conditions: Vec<Condition>,
}

/// The regions of a file, sorted by their start, the outer ones first. One
/// walk finds them, because a search from the root for each candidate reads
/// the statements of a long function again and again.
fn regions(file: &ast::SourceFile) -> Vec<Region> {
    let mut regions: Vec<Region> = Vec::new();
    for node in file.syntax().descendants() {
        let conditions: Vec<Condition> = node
            .children()
            .filter_map(ast::Attr::cast)
            .filter_map(|attr| Attribute::of(&attr)?.condition())
            .collect();
        let function = ast::Fn::cast(node.clone())
            .and_then(|function| function.name())
            .map(|name| plain_name(&name));
        if function.is_none() && conditions.is_empty() {
            continue;
        }
        let range = node.text_range();
        let mut parent = regions.len().checked_sub(1);
        while let Some(at) = parent
            && !regions[at].range.contains_range(range)
        {
            parent = regions[at].parent;
        }
        regions.push(Region {
            range,
            parent,
            function,
            conditions,
        });
    }
    regions
}

/// The regions around an offset, the inner ones first.
fn regions_at(regions: &[Region], at: TextSize) -> impl Iterator<Item = &Region> {
    let after = regions.partition_point(|region| region.range.start() <= at);
    std::iter::successors(
        after.checked_sub(1).and_then(|index| regions.get(index)),
        |region| regions.get(region.parent?),
    )
    .filter(move |region| region.range.contains(at))
}

/// True for a test item, an item that no build compiles and a macro
/// definition, whose code belongs to the caller.
fn is_no_production_code(node: &SyntaxNode) -> bool {
    matches!(node.kind(), SyntaxKind::MACRO_RULES | SyntaxKind::MACRO_DEF) || is_removed(node)
}

/// The text of a string token.
fn literal_text(token: &ra_ap_syntax::SyntaxToken) -> Option<Text> {
    let at = token.text_range().start();
    let text = match token.kind() {
        SyntaxKind::STRING => ast::String::cast(token.clone())?.value().ok()?.into_owned(),
        SyntaxKind::BYTE_STRING => {
            let bytes = ast::ByteString::cast(token.clone())?;
            String::from_utf8_lossy(&bytes.value().ok()?).into_owned()
        }
        _ => return None,
    };
    Some(Text { text, at })
}

/// The string constants of the production code, by name. A name with two
/// different texts has no entry.
fn string_constants(file: &ast::SourceFile) -> FxHashMap<String, Text> {
    let mut found: FxHashMap<String, Option<Text>> = FxHashMap::default();
    let mut walk = file.syntax().preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if is_no_production_code(&node) {
            walk.skip_subtree();
        } else if let Some((name, text)) = string_constant(node) {
            found
                .entry(name)
                .and_modify(|old| {
                    if old.as_ref().is_some_and(|old| old.text != text.text) {
                        *old = None;
                    }
                })
                .or_insert(Some(text));
        }
    }
    found
        .into_iter()
        .filter_map(|(name, text)| Some((name, text?)))
        .collect()
}

fn string_constant(node: SyntaxNode) -> Option<(String, Text)> {
    let (name, body) = match ast::Item::cast(node)? {
        ast::Item::Const(item) => (item.name()?, item.body()?),
        ast::Item::Static(item) => (item.name()?, item.body()?),
        _ => return None,
    };
    let ast::Expr::Literal(literal) = body else {
        return None;
    };
    Some((plain_name(&name), literal_text(&literal.token())?))
}

/// Reads one function body in source order. A nested function has its own
/// variables, so the walk skips it.
fn read_body(
    scan: &mut Scan<'_>,
    consts: &FxHashMap<String, Text>,
    function: &ast::Fn,
    body: &ast::BlockExpr,
) {
    let names = scan.names;
    let mut flow = Flow::new(names, consts, Some(function));
    let name = function.name().map_or_default(|name| plain_name(&name));
    let mut skipped = None;
    let mut walk = body.syntax().preorder();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(node) => {
                if ast::Fn::can_cast(node.kind()) || is_no_production_code(&node) {
                    walk.skip_subtree();
                    skipped = Some(node);
                    continue;
                }
                enter(&mut flow, &node);
                if let Some(path) = ast::PathExpr::cast(node.clone()) {
                    crypto::hash(scan, &flow, &name, &path);
                    flow.read_use(&path, |_| true);
                } else if let Some(call) = ast::MacroCall::cast(node) {
                    flow.read_macro(&call);
                }
            }
            // The walk also leaves a node that it skips.
            WalkEvent::Leave(node) if skipped.as_ref() == Some(&node) => skipped = None,
            WalkEvent::Leave(node) => {
                read_call(scan, &mut flow, &node);
                randomness::leave(scan, &flow, &name, &node, body.syntax());
                bind_after(scan, &mut flow, &node);
                leave(&mut flow, &node);
            }
        }
    }
}

/// Reads a call after its arguments.
fn read_call(scan: &mut Scan<'_>, flow: &mut Flow<'_>, node: &SyntaxNode) {
    if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
        commands::method(scan, flow, &call);
        crypto::feed(scan, flow, &call);
        randomness::fill(scan, flow, &call);
        read_into(flow, &call);
        transport::method(scan, flow, &call);
    } else if let Some(call) = ast::CallExpr::cast(node.clone()) {
        commands::call(scan, flow, &call);
        transport::call(scan, flow, &call);
        let replaced = flow.replaced(&call);
        for place in &replaced {
            flow.lend(place);
        }
        if !replaced.is_empty() {
            flow.record(&ast::Expr::CallExpr(call));
        }
    }
}

/// True for a node whose variables end with it.
fn is_scope(node: &SyntaxNode) -> bool {
    use SyntaxKind as K;
    matches!(
        node.kind(),
        K::BLOCK_EXPR | K::CLOSURE_EXPR | K::FOR_EXPR | K::IF_EXPR | K::MATCH_ARM | K::WHILE_EXPR
    ) || (node.kind() == K::EXPR_STMT && is_in_some_builds(node))
}

/// Opens the scope of a node, and binds the names that its code can use from
/// the start: the parameters of a closure and the patterns of a match arm and
/// of a `for` loop.
fn enter(flow: &mut Flow<'_>, node: &SyntaxNode) {
    if ast::MatchArmList::can_cast(node.kind()) {
        // Each arm sees the value from before the first arm.
        let found = node.parent().and_then(ast::MatchExpr::cast);
        if let Some(value) = found.and_then(|found| found.expr()) {
            flow.record(&value);
        }
        return;
    }
    if ast::IfExpr::can_cast(node.kind()) || ast::MatchExpr::can_cast(node.kind()) {
        flow.fork();
    }
    if runs_later(node) {
        flow.enter_body();
    }
    let bound = if let Some(closure) = ast::ClosureExpr::cast(node.clone()) {
        let input = flow.closure_input(&closure);
        flow.open();
        flow.bind_params(&closure, &input);
        return;
    } else if let Some(arm) = ast::MatchArm::cast(node.clone()) {
        let found = node.ancestors().find_map(ast::MatchExpr::cast);
        arm.pat().zip(found.and_then(|found| found.expr()))
    } else if ast::BlockExpr::can_cast(node.kind()) {
        // The body of a loop has the names, and the iterable has not.
        node.parent()
            .and_then(ast::ForExpr::cast)
            .and_then(|found| found.pat().zip(found.iterable()))
    } else {
        None
    };
    let bound = bound.map(|(pat, expr)| {
        let value = flow.eval(&expr);
        (pat, expr, value)
    });
    if is_scope(node) {
        if !is_closure_body(node) {
            flow.take_lent();
        }
        flow.open();
    }
    if let Some((pat, expr, value)) = bound {
        flow.bind_to(&pat, Some(&expr), &value);
    }
    let branch = node.parent().and_then(ast::IfExpr::cast);
    let is_then = |branch: &ast::IfExpr| {
        let then = branch.then_branch();
        then.is_some_and(|then| then.syntax() == node)
    };
    if let Some(condition) = branch.filter(is_then).and_then(|found| found.condition()) {
        flow.assume(&condition);
    }
}

/// Closes the scope of a node. The names of an `if let` end with its first
/// block, and the `else` does not see them.
fn leave(flow: &mut Flow<'_>, node: &SyntaxNode) {
    if let Some(branch) = ast::IfExpr::cast(node.clone()) {
        flow.join(branch.else_branch().is_none());
    } else if ast::MatchExpr::can_cast(node.kind()) {
        flow.join(false);
    }
    let ends_statement =
        ast::LetStmt::can_cast(node.kind()) || ast::ExprStmt::can_cast(node.kind());
    if ends_statement || (is_scope(node) && !is_closure_body(node)) {
        flow.take_lent();
    }
    if !is_scope(node) {
        return;
    }
    flow.close(exit_of(node));
    if runs_later(node) {
        flow.leave_body();
    }
    let is_then = node
        .parent()
        .and_then(ast::IfExpr::cast)
        .and_then(|branch| branch.then_branch())
        .is_some_and(|block| block.syntax() == node);
    if is_then {
        flow.end_names();
    }
}

/// True for a closure and an `async` block: a `return` leaves only that code,
/// and the function can end without it.
fn runs_later(node: &SyntaxNode) -> bool {
    ast::ClosureExpr::can_cast(node.kind())
        || ast::BlockExpr::cast(node.clone()).is_some_and(|block| block.async_token().is_some())
}

/// True for a closure and its block, which are a part of the statement around
/// them.
fn is_closure_body(node: &SyntaxNode) -> bool {
    let parent = node.parent().map(|parent| parent.kind());
    ast::ClosureExpr::can_cast(node.kind()) || parent.is_some_and(ast::ClosureExpr::can_cast)
}

/// True for the right side of `&&` and `||`.
fn is_short_circuit(node: &SyntaxNode) -> bool {
    let mut around = node.ancestors();
    let outer = around.find(|outer| {
        let parent = outer.parent().map(|parent| parent.kind());
        !parent.is_some_and(ast::ParenExpr::can_cast)
    });
    let bin = around.next().and_then(ast::BinExpr::cast);
    bin.is_some_and(|bin| {
        matches!(bin.op_kind(), Some(ast::BinaryOp::LogicOp(_)))
            && bin.rhs().map(|right| right.syntax().clone()) == outer
    })
}

/// How the code after a scope can come from it.
fn exit_of(node: &SyntaxNode) -> Exit {
    use SyntaxKind as K;
    let Some(parent) = node.parent() else {
        return Exit::Always;
    };
    let body = ast::MatchArm::cast(node.clone())
        .map_or_else(|| ast::Expr::cast(node.clone()), |arm| arm.expr());
    let returns = !runs_later(node) && body.is_some_and(|body| leaves(&body, false));
    let is_branch = ast::MatchArm::can_cast(node.kind())
        || ast::IfExpr::cast(parent.clone()).is_some_and(|branch| {
            branch
                .condition()
                .is_none_or(|condition| condition.syntax() != node)
        });
    let label = ast::BlockExpr::cast(node.clone()).and_then(|block| block.label());
    let can_skip = label.is_some()
        || is_in_some_builds(node)
        || runs_later(node)
        || is_short_circuit(node)
        || matches!(node.kind(), K::FOR_EXPR | K::WHILE_EXPR)
        || matches!(
            parent.kind(),
            K::FOR_EXPR | K::WHILE_EXPR | K::LOOP_EXPR | K::LET_ELSE
        );
    if is_branch {
        if returns { Exit::Never } else { Exit::Branch }
    } else if !can_skip {
        Exit::Always
    } else if returns {
        Exit::Never
    } else {
        Exit::Maybe
    }
}

/// True for a statement or an expression with a `cfg` attribute.
fn is_in_some_builds(node: &SyntaxNode) -> bool {
    // The parser gives the attribute to the first expression in the statement.
    let owner = node
        .first_token()
        .filter(|token| token.kind() == SyntaxKind::POUND)
        .and_then(|token| token.parent()?.parent());
    owner.is_some_and(|owner| {
        owner.children().filter_map(ast::Attr::cast).any(|attr| {
            Attribute::of(&attr)
                .and_then(Attribute::condition)
                .is_some()
        })
    })
}

/// Binds the names of a `let`, an `if let` and an assignment.
fn bind_after(scan: &Scan<'_>, flow: &mut Flow<'_>, node: &SyntaxNode) {
    if let Some(statement) = ast::LetStmt::cast(node.clone()) {
        bind_let(scan, flow, &statement);
    } else if let Some(condition) = ast::LetExpr::cast(node.clone()) {
        if let (Some(pat), Some(expr)) = (condition.pat(), condition.expr()) {
            let value = flow.eval(&expr);
            flow.take_lent();
            flow.bind_to(&pat, Some(&expr), &value);
        }
    } else if let Some(reference) = ast::RefExpr::cast(node.clone()) {
        // The function that gets `&mut value` can change the value.
        // For `let me = &mut *self`, see `Flow::bind_let`.
        let statement = reference.syntax().parent().and_then(ast::LetStmt::cast);
        let is_name = statement.is_some_and(|statement| borrowed(&statement).is_some());
        let writes = reference.mut_token().is_some() && !is_name;
        if let Some(inner) = reference.expr().filter(|_| writes) {
            flow.lend(&inner);
        }
    } else if let Some(statement) = ast::ExprStmt::cast(node.clone()) {
        if let Some(expr) = statement.expr() {
            commands::update(flow, &expr);
        }
    } else if let Some(bin) = ast::BinExpr::cast(node.clone()) {
        assign(flow, &bin);
    }
}

fn bind_let(scan: &Scan<'_>, flow: &mut Flow<'_>, statement: &ast::LetStmt) {
    let value = statement.initializer().map_or_else(Value::unset, |expr| {
        let value = flow.eval(&expr);
        let start = statement.syntax().text_range().start();
        Value {
            hasher: scan.hashers.get(&start).copied().or(value.hasher),
            shell: commands::shell_of(flow, &expr),
            ..value
        }
    });
    // The new name can hide a variable that the statement empties.
    flow.take_lent();
    flow.bind_let(statement, &value, !is_in_some_builds(statement.syntax()));
}
