//! `weak-crypto`: a broken hash on a secret, and a broken cipher.

use cargo_metadata::{DependencyKind, Metadata, Package};
use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode, TextSize};
use rustc_hash::FxHashSet;

use crate::attrs::plain_name;
use crate::security::Rule;
use crate::security::flow::{Flow, arguments};
use crate::security::names::{Rank, is_password, is_password_word, rank, words};
use crate::security::scan::{Candidate, Scan};

/// The broken hash that a path names.
fn weak_hash(full: &[String]) -> Option<&'static str> {
    let first = full.first().map(String::as_str)?;
    let has = |names: &[&str]| {
        full.iter()
            .skip(1)
            .any(|name| names.contains(&name.as_str()))
    };
    match first {
        "md5" if has(&["compute", "Context"]) => Some("MD5"),
        "md5" | "md_5" | "crypto" if has(&["Md5"]) => Some("MD5"),
        "md4" if has(&["Md4"]) => Some("MD4"),
        "md2" if has(&["Md2"]) => Some("MD2"),
        "sha1" | "sha_1" | "sha1_smol" | "crypto" if has(&["Sha1"]) => Some("SHA-1"),
        "openssl" if has(&["hash", "sha", "md", "md5"]) || has(&["MessageDigest"]) => {
            if has(&["md5", "Md5"]) {
                Some("MD5")
            } else if has(&["sha1", "Sha1"]) {
                Some("SHA-1")
            } else {
                None
            }
        }
        "ring" | "aws_lc_rs" if has(&["SHA1_FOR_LEGACY_USE_ONLY"]) => Some("SHA-1"),
        _ => None,
    }
}

/// Words of a path or a function for a format, a protocol or old data that
/// fixes the algorithm.
const FORMAT_WORDS: [&str; 44] = [
    "advent",
    "aoc",
    "client",
    "compat",
    "compatibility",
    "crypt",
    "ctf",
    "docs",
    "docx",
    "hibp",
    "import",
    "kerberos",
    "lab",
    "legacy",
    "md4crypt",
    "md5crypt",
    "messages",
    "migrate",
    "migration",
    "mongodb",
    "mysql",
    "ntlm",
    "offcrypto",
    "office",
    "ovba",
    "pdf",
    "pem",
    "pgp",
    "php",
    "phpass",
    "pkcs",
    "postgres",
    "protocol",
    "pwned",
    "radius",
    "scrobble",
    "sip",
    "ssh",
    "stun",
    "subsonic",
    "turn",
    "vnc",
    "xls",
    "xlsx",
];
/// Crates of a web server.
const SERVERS: [&str; 10] = [
    "actix-web",
    "axum",
    "ntex",
    "poem",
    "rocket",
    "salvo",
    "tide",
    "tonic",
    "viz",
    "warp",
];
/// Crates that store data.
const STORES: [&str; 13] = [
    "deadpool-postgres",
    "diesel",
    "mongodb",
    "mysql",
    "mysql_async",
    "postgres",
    "rbatis",
    "redis",
    "rusqlite",
    "sea-orm",
    "sqlx",
    "surrealdb",
    "tokio-postgres",
];

/// The crates that the production code of a package can name.
pub fn libraries(package: &Package) -> FxHashSet<String> {
    package
        .dependencies
        .iter()
        .filter(|dep| dep.kind == DependencyKind::Normal)
        // `extern crate` can give a renamed crate its first name again.
        .flat_map(|dep| {
            let library = match dep.name.as_str() {
                "rust-crypto" => "crypto",
                name => name,
            };
            [Some(library), dep.rename.as_deref()]
        })
        .flatten()
        .map(plain_library)
        .collect()
}

/// The name of a crate without its `-` and `_`. The package `md-5` has the
/// library `md5`.
pub fn plain_library(name: &str) -> String {
    name.replace(['-', '_'], "")
}

/// True when the workspace has a web server and a store, so its passwords can
/// be the accounts of the server. A client or a tool hashes a password in the
/// way that another program expects.
pub fn keeps_accounts(metadata: &Metadata) -> bool {
    let uses = |names: &[&str]| {
        metadata
            .workspace_packages()
            .iter()
            .flat_map(|package| &package.dependencies)
            .any(|dep| dep.kind == DependencyKind::Normal && names.contains(&dep.name.as_str()))
    };
    uses(&SERVERS) && uses(&STORES)
}

/// Texts of a file for a breach lookup, a challenge of a protocol, a request
/// to another service, or a strong hash next to the old one.
const FORMAT_TEXTS: [&str; 25] = [
    "advent of code",
    "argon2",
    "backward",
    "bcrypt",
    "challenge",
    "compatib",
    "deprecated",
    "evp_bytestokey",
    "haveibeenpwned",
    "hibp",
    "legacy",
    "migrat",
    "nonce",
    "pbkdf2",
    "pgcrypto",
    "phpass",
    "protocol",
    "pwned",
    "realm",
    "reqwest",
    "rfc",
    "scrypt",
    "subsonic",
    "ureq",
    "vulnerab",
];

/// True when the text of a file says that another party fixes the algorithm.
pub fn names_a_format(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    FORMAT_TEXTS.iter().any(|word| lower.contains(word))
}

/// True when the names around a hash say that the code stores a password with
/// it. `role` is the name that gets the hash.
pub fn stores_a_password(path: &str, function: &str, role: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    let file = file.strip_suffix(".rs").unwrap_or(file);
    let near: Vec<String> = [file, function, role]
        .iter()
        .flat_map(|name| words(name))
        .collect();
    let hashes = near.iter().any(|word| {
        matches!(
            word.as_str(),
            "hash"
                | "hashed"
                | "hasher"
                | "md5"
                | "sha1"
                | "digest"
                | "encrypt"
                | "encrypted"
                | "encode"
                | "encoded"
                | "encoder"
                | "crypto"
        )
    });
    hashes
        && near.iter().any(|word| is_password_word(word))
        && !words(path)
            .iter()
            .chain(&near)
            .any(|word| FORMAT_WORDS.contains(&word.as_str()))
}

/// What the code around a hash call says about its use.
#[derive(Default)]
struct Use {
    /// The name of the secret that the hash reads.
    input: Option<String>,
    /// The name of the secret that the hash makes.
    output: Option<String>,
    /// The variable or the field that gets the result.
    role: Option<String>,
    /// The start of the `let` that names the hash object.
    binding: Option<TextSize>,
    /// The kind of the value at this step of the climb.
    stage: Stage,
    /// True inside a construction that does not depend on collisions, or a
    /// protocol that fixes the hash: HMAC, PBKDF2, OAEP or a signature.
    fixed_by_protocol: bool,
    /// True when the hash gives a key or an id and protects nothing.
    is_identifier: bool,
}

/// What the expression around a hash path gives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    /// The name of an algorithm that a function of its crate can use.
    Algorithm,
    /// A hash object that can read more data.
    Object,
    /// A digest, or something else. Data that a later call gets is not in the
    /// hash.
    #[default]
    Done,
}

impl Stage {
    /// The stage after a call of the hash path itself.
    fn after_call(self, full: &[String]) -> Self {
        match self {
            Self::Algorithm => Self::Algorithm,
            _ if makes_an_object(full) => Self::Object,
            _ => Self::Done,
        }
    }
}

/// Words of a call that builds on the hash function.
const PROTOCOL_WORDS: [&str; 14] = [
    "hmac",
    "pbkdf2",
    "hkdf",
    "oaep",
    "mgf",
    "mgf1",
    "sign",
    "signer",
    "verify",
    "verifier",
    "x509",
    "cert",
    "certificate",
    "pkcs5",
];
/// Methods that give data to a hash object.
const FEEDS: [&str; 7] = [
    "update",
    "chain_update",
    "input",
    "input_str",
    "consume",
    "chain",
    "digest",
];

/// Checks one path expression for a broken hash.
pub fn hash(scan: &mut Scan<'_>, flow: &Flow<'_>, function: &str, path: &ast::PathExpr) {
    let Some(full) = path.path().map(|path| flow.names.resolve(&path)) else {
        return;
    };
    let Some(name) = weak_hash(&full) else {
        return;
    };
    let mut found = use_of(flow, path, &full);
    found.is_identifier |= is_identifier(function);
    let is_fixed = scan.names_a_format || scan.has_http_client;
    let weak = !found.fixed_by_protocol && !found.is_identifier && !is_fixed;
    let high = weak
        && found
            .input
            .as_deref()
            .is_some_and(|input| is_proof(name, input));
    let secret = found
        .input
        .or(found.output)
        .or_else(|| names_a_hash(function).then(|| function.to_owned()));
    if let Some(binding) = found.binding
        && weak
    {
        scan.hashers.insert(binding, scan.found.len());
    }
    scan.found.push(Candidate {
        rule: Rule::WeakCrypto,
        high,
        at: path.syntax().text_range().start(),
        subject: name.to_owned(),
        message: hash_message(name, secret.as_deref()),
        origin: None,
        role: found.role.unwrap_or_default(),
        library: full.into_iter().next(),
    });
}

/// True when the input of a hash shows a weak password hash. MD2 and MD4 are too
/// rare in the measured projects to have a precision.
fn is_proof(hash: &str, input: &str) -> bool {
    matches!(hash, "MD5" | "SHA-1") && is_password(input)
}

fn hash_message(name: &str, secret: Option<&str>) -> String {
    secret.map_or_else(
        || format!("The code uses {name}, which is not safe for a security decision."),
        |secret| format!("{name} is too weak to protect `{secret}`."),
    )
}

/// True for the name of a digest that only tells two values apart.
fn is_identifier(name: &str) -> bool {
    words(name).iter().any(|word| {
        matches!(
            word.as_str(),
            "etag" | "checksum" | "cache" | "fingerprint" | "id" | "identity" | "identifier"
        )
    })
}

/// True for a name that says that a hash protects a secret, for example
/// `hash_password`. A name such as `find_password` does not say it.
fn names_a_hash(name: &str) -> bool {
    rank(name) == Rank::Secret
        && words(name).iter().any(|word| {
            matches!(
                word.as_str(),
                "hash"
                    | "hashed"
                    | "digest"
                    | "md5"
                    | "sha1"
                    | "encrypt"
                    | "encrypted"
                    | "encode"
                    | "verify"
                    | "check"
                    | "store"
            )
        })
}

/// Climbs from the hash path through the calls around it.
fn use_of(flow: &Flow<'_>, path: &ast::PathExpr, full: &[String]) -> Use {
    let mut found = Use::default();
    let algorithm = |name: &String| {
        matches!(
            name.as_str(),
            "MessageDigest" | "Md" | "SHA1_FOR_LEGACY_USE_ONLY"
        )
    };
    if full.iter().any(algorithm) {
        found.stage = Stage::Algorithm;
    }
    let mut node = path.syntax().clone();
    while let Some(parent) = node.parent() {
        if let Some(call) = ast::CallExpr::cast(parent.clone()) {
            // The path is the callee, for example `md5::compute(text)`.
            read_secret(flow, &mut found, &arguments(&call));
            found.stage = found.stage.after_call(full);
        } else if let Some(call) = ast::MethodCallExpr::cast(parent.clone()) {
            found.read_method(flow, &call);
        } else if ast::ArgList::can_cast(parent.kind()) {
            let Some(call) = parent.parent() else {
                break;
            };
            found.read_call(flow, &call, full, &node);
            node = call;
            continue;
        } else if !is_transparent(&parent) {
            found.read_target(&parent);
            break;
        }
        node = parent;
    }
    found
}

/// True for the path of a constructor of a hash object.
fn makes_an_object(full: &[String]) -> bool {
    full.last()
        .is_some_and(|name| matches!(name.as_str(), "new" | "default" | "new_with_prefix"))
}

/// True for a method that gives data to a hash object.
fn feeds(call: &ast::MethodCallExpr) -> bool {
    call.name_ref()
        .is_some_and(|name| FEEDS.contains(&name.text()))
}

impl Use {
    /// Reads a method on the hash object.
    fn read_method(&mut self, flow: &Flow<'_>, call: &ast::MethodCallExpr) {
        if self.stage == Stage::Object && feeds(call) {
            read_secret(flow, self, &arguments(call));
        }
        let is_digest = call.name_ref().is_some_and(|name| name.text() == "digest");
        if is_digest || !feeds(call) {
            self.stage = Stage::Done;
        }
    }

    /// Reads a call that gets the hash or its result as the argument `own`.
    /// Only a function of the crate that names the algorithm can hash its
    /// other arguments.
    fn read_call(&mut self, flow: &Flow<'_>, call: &SyntaxNode, hash: &[String], own: &SyntaxNode) {
        let name = called(call);
        let words = words(&name);
        let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
        self.fixed_by_protocol |= has(&PROTOCOL_WORDS);
        let stage = std::mem::take(&mut self.stage);
        let Some(call) = ast::CallExpr::cast(call.clone()).filter(|_| stage == Stage::Algorithm)
        else {
            return;
        };
        let callee = flow.callee(&call).unwrap_or_default();
        if callee.first() != hash.first() {
            return;
        }
        if makes_an_object(&callee) {
            self.stage = Stage::Object;
        } else if matches!(
            callee.last().map(String::as_str),
            Some("hash" | "hash2" | "digest")
        ) {
            let mut args = arguments(&call);
            args.retain(|arg| arg.syntax() != own);
            read_secret(flow, self, &args);
        }
    }

    /// Reads the name of the variable or the field that gets the value.
    fn read_target(&mut self, node: &SyntaxNode) {
        let name = if let Some(statement) = ast::LetStmt::cast(node.clone()) {
            let Some(ast::Pat::IdentPat(ident)) = statement.pat() else {
                return;
            };
            self.binding =
                (self.stage == Stage::Object).then(|| statement.syntax().text_range().start());
            ident.name().map(|name| plain_name(&name))
        } else {
            ast::RecordExprField::cast(node.clone())
                .and_then(|field| field.field_name())
                .map(|name| name.text().to_string())
        };
        self.is_identifier |= name.as_deref().is_some_and(is_identifier);
        self.role.clone_from(&name);
        self.output = name.filter(|name| names_a_hash(name));
    }
}

/// The text of the callee of a call.
fn called(call: &SyntaxNode) -> String {
    if let Some(call) = ast::MethodCallExpr::cast(call.clone()) {
        return call
            .name_ref()
            .map_or_default(|name| name.text().to_string());
    }
    ast::CallExpr::cast(call.clone())
        .and_then(|call| call.expr())
        .map_or_default(|callee| callee.syntax().text().to_string())
}

/// An expression that gives the value of its inner expression.
fn is_transparent(node: &SyntaxNode) -> bool {
    use ra_ap_syntax::SyntaxKind as K;
    matches!(
        node.kind(),
        K::REF_EXPR
            | K::TRY_EXPR
            | K::PAREN_EXPR
            | K::AWAIT_EXPR
            | K::PREFIX_EXPR
            | K::INDEX_EXPR
            | K::FIELD_EXPR
            | K::CAST_EXPR
    )
}

fn read_secret(flow: &Flow<'_>, found: &mut Use, args: &[ast::Expr]) {
    if found.input.is_none() {
        found.input = args.iter().find_map(|arg| flow.eval(arg).person_secret());
    }
}

/// Checks the data that a later statement gives to a hash object.
pub fn feed(scan: &mut Scan<'_>, flow: &Flow<'_>, call: &ast::MethodCallExpr) {
    let Some(index) = call
        .receiver()
        .filter(|_| feeds(call))
        .and_then(|receiver| flow.eval(&receiver).hasher)
    else {
        return;
    };
    let secret = arguments(call)
        .iter()
        .find_map(|arg| flow.eval(arg).person_secret());
    if let Some(secret) = secret
        && let Some(candidate) = scan.found.get_mut(index)
        && (!candidate.high || scan.proofs.contains_key(&index))
    {
        let is_sure = is_proof(&candidate.subject, &secret);
        if is_sure {
            let at = call.syntax().text_range().start();
            scan.proofs.entry(index).or_default().push(at);
        }
        if !candidate.high {
            candidate.high = is_sure;
            candidate.message = hash_message(&candidate.subject, Some(&secret));
        }
    }
}

/// Checks one path for a broken cipher.
pub fn cipher(scan: &mut Scan<'_>, path: &ast::Path) {
    let inner = path
        .syntax()
        .parent()
        .is_some_and(|parent| ast::Path::can_cast(parent.kind()));
    if inner
        || path
            .syntax()
            .ancestors()
            .any(|node| ast::Use::can_cast(node.kind()))
    {
        return;
    }
    let full = scan.names.resolve(path);
    let Some(name) = weak_cipher(&full) else {
        return;
    };
    scan.found.push(Candidate {
        rule: Rule::WeakCrypto,
        high: false,
        at: path.syntax().text_range().start(),
        subject: name.to_owned(),
        message: format!("{name} is a cipher or a mode that does not protect the data."),
        origin: None,
        role: String::new(),
        library: full.into_iter().next(),
    });
}

/// The broken cipher that a path names. A library must often support it for
/// old data, so a cipher is never a high-confidence candidate.
fn weak_cipher(full: &[String]) -> Option<&'static str> {
    let first = full.first().map(String::as_str)?;
    let last = full.last().map(String::as_str)?;
    match first {
        "des" if last.starts_with("Tdes") => Some("Triple DES"),
        "des" if last == "Des" => Some("DES"),
        "rc4" if full.len() > 1 => Some("RC4"),
        "rc2" if last == "Rc2" => Some("RC2"),
        "blowfish" if last.starts_with("Blowfish") => Some("Blowfish"),
        "cast5" if last == "Cast5" => Some("CAST5"),
        "ecb" if matches!(last, "Encryptor" | "Decryptor") => Some("ECB"),
        "openssl" if full.iter().any(|name| name == "Cipher") => weak_openssl_cipher(last),
        _ => None,
    }
}

/// The broken cipher that a function of `openssl::symm::Cipher` gives.
fn weak_openssl_cipher(function: &str) -> Option<&'static str> {
    const STARTS: [(&str, &str); 4] = [
        ("des_ede3", "Triple DES"),
        ("des_", "DES"),
        ("rc4", "RC4"),
        ("bf_", "Blowfish"),
    ];
    STARTS
        .iter()
        .find(|(start, _)| function.starts_with(start))
        .map(|(_, name)| *name)
        .or_else(|| function.ends_with("_ecb").then_some("ECB"))
}
