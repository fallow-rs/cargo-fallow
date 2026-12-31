//! Reads the security candidates of one parsed file.

use std::rc::Rc;

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{
    AstNode, AstToken, NodeOrToken, SyntaxKind, SyntaxNode, TextRange, TextSize, WalkEvent,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::attrs::{item_path, plain_name};
use crate::call::key_at;
use crate::parse::{Edition, with_parsed};
use crate::security::accounts::{Evidence, Uses};
use crate::security::flow::{EXPRESSION_MACROS, Flow, read_into};
use crate::security::select::Selectors;
use crate::security::value::{Origin, Text};
use crate::security::{Rule, commands, crypto, randomness, secrets, transport, walk};
use crate::structure::cfg::{Attribute, Condition, is_removed};
use crate::structure::imports::Names;
use crate::structure::source::LineIndex;

/// One candidate with its offset.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The rule.
    pub rule: Rule,
    /// True when the evidence in the call of the candidate is strong.
    pub high: bool,
    /// The offset of the sink.
    pub at: TextSize,
    /// The part of the finding id that names the candidate: never a secret.
    pub subject: String,
    /// What is wrong.
    pub message: String,
    /// The origin of outside data that reaches the sink.
    pub origin: Option<Origin>,
    /// What the code does with the result of a hash.
    pub digest: DigestUse,
    /// The library that the code names, or `None` when the rule does not
    /// depend on one.
    pub library: Option<String>,
}

/// What the code does with the result of a hash.
#[derive(Debug, Clone, Default)]
pub struct DigestUse {
    /// The name that gets the result, or an empty text.
    pub role: String,
    /// Where the result goes.
    pub evidence: Evidence,
    /// What the data in the call of the candidate proves.
    pub proof: Proven,
}

/// What the data in a hash proves about a password.
#[derive(Debug, Clone, Copy, Default)]
pub struct Proven {
    /// The evidence is strong. It is not when the data selects the algorithm.
    pub is_high: bool,
    /// The data and the use of the digest show the password of an account.
    pub is_account: bool,
    /// The data has the name of a password. The name `pwd` is not enough: it is
    /// often the working directory.
    pub is_named: bool,
    /// The data has the name of a password, and the evidence is strong.
    pub is_named_and_high: bool,
}

impl Proven {
    /// What one call proves.
    pub fn of(is_high: bool, is_account: bool, is_named: bool) -> Self {
        Self {
            is_high,
            is_account,
            is_named,
            is_named_and_high: is_named && is_high,
        }
    }
}

/// A later call that makes a candidate sure.
#[derive(Debug, Clone)]
pub struct Proof {
    /// The conditions around the call.
    pub conditions: Vec<Condition>,
    /// What the data of the call proves.
    pub proven: Proven,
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
    /// The call of the sink, for the id of a finding.
    pub call: String,
    /// The `cfg` conditions around the candidate, in the same file.
    pub conditions: Vec<Condition>,
    /// Each later call that makes the candidate sure.
    pub proofs: Vec<Proof>,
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
    pub proofs: FxHashMap<usize, Vec<(TextSize, Proven)>>,
    /// The uses of the variables in the last function with a weak hash.
    pub uses: Option<Uses<'a>>,
    /// The conditions and patterns that name a weak hash.
    pub selectors: Rc<Selectors>,
    /// The offsets of the string literals that a request already used.
    pub used_texts: FxHashSet<TextSize>,
    /// True when `pwd` in the file is the working directory.
    pub pwd_is_a_folder: bool,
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
        uses: None,
        selectors: Rc::default(),
        used_texts: FxHashSet::default(),
        names_a_format: crypto::names_a_format(text),
        pwd_is_a_folder: crypto::pwd_is_a_folder(text),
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
    proofs: &FxHashMap<usize, Vec<(TextSize, Proven)>>,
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
            call: key_at(file.syntax(), candidate.at),
            conditions: conditions(candidate.at),
            proofs: proofs
                .get(&position)
                .into_iter()
                .flatten()
                .map(|&(at, proven)| Proof {
                    conditions: conditions(at),
                    proven,
                })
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
                if walk::is_skipped(&node) {
                    walk.skip_subtree();
                    skipped = Some(node);
                    continue;
                }
                walk::enter(&mut flow, &node);
                if let Some(path) = ast::PathExpr::cast(node) {
                    crypto::hash(scan, &flow, &name, &path);
                }
            }
            // The walk also leaves a node that it skips.
            WalkEvent::Leave(node) if skipped.as_ref() == Some(&node) => skipped = None,
            WalkEvent::Leave(node) => {
                read_call(scan, &mut flow, &node);
                randomness::leave(scan, &flow, &name, &node, body.syntax());
                let start = node.text_range().start();
                let hasher = scan.hashers.get(&start).copied();
                walk::bind_after(&mut flow, &node, hasher);
                walk::leave(&mut flow, &node);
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
        walk::replace(flow, &call);
    }
}
