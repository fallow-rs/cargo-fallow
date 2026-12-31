//! `weak-crypto`: a broken hash on a secret, and a broken cipher.

use cargo_metadata::{DependencyKind, Metadata, Package};
use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode, TextSize};
use rustc_hash::FxHashSet;

use crate::attrs::plain_name;
use crate::security::Rule;
use crate::security::accounts::{Evidence, Start};
use crate::security::flow::{Flow, arguments};
use crate::security::names::{Rank, is_password, is_password_word, rank, words};
use crate::security::scan::{Candidate, DigestUse, Proven, Scan};
use crate::security::value::Value;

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
const FORMAT_TEXTS: [&str; 26] = [
    "advent of code",
    "argon2",
    "backward",
    "bcrypt",
    "challenge",
    "compatib",
    "deprecated",
    "evp_bytestokey",
    "handshake",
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

/// Texts of a file whose `pwd` is the working directory.
const FOLDER_TEXTS: [&str; 5] = [
    "\"PWD\"",
    "current_dir",
    "pwd: PathBuf",
    "pwd: &Path",
    "pwd: &std::path::Path",
];

/// True when `pwd` in the text of a file is the working directory.
pub fn pwd_is_a_folder(text: &str) -> bool {
    FOLDER_TEXTS.iter().any(|found| text.contains(found))
}

/// The words of the names around a hash: its file, its function and the name
/// that gets the hash.
fn near(path: &str, function: &str, role: &str) -> Vec<String> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let file = file.strip_suffix(".rs").unwrap_or(file);
    [file, function, role]
        .iter()
        .flat_map(|name| words(name))
        .collect()
}

/// True when the names around a hash say that another party fixes it.
pub fn follows_a_format(path: &str, function: &str, role: &str) -> bool {
    words(path)
        .iter()
        .chain(&near(path, function, role))
        .any(|word| {
            FORMAT_WORDS.contains(&word.as_str()) || matches!(word.as_str(), "jks" | "keystore")
        })
}

/// True when the names around a hash say that the code stores a password with
/// it. `role` is the name that gets the hash.
pub fn stores_a_password(path: &str, function: &str, role: &str) -> bool {
    let near = near(path, function, role);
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

/// The role without a name that says nothing. Each hash object can have the name
/// `hasher`, and each result `digest`. In a file about passwords, that is no
/// password hash yet.
pub fn own_role<'a>(function: &str, role: &'a str) -> &'a str {
    if matches!(role, "digest" | "hasher") && !is_password(function) {
        ""
    } else {
        role
    }
}

/// What the code around a hash call says about its use.
#[derive(Default)]
struct Use {
    /// True when `pwd` in the file is the working directory.
    pwd_is_a_folder: bool,
    /// The secret that the hash reads.
    input: Option<Input>,
    /// True when the hash reads a value that the function gets.
    reads_given: bool,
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
    let start = Use {
        pwd_is_a_folder: scan.pwd_is_a_folder,
        ..Use::default()
    };
    let mut found = use_of(start, flow, path, &full);
    found.is_identifier |= is_identifier(function);
    let is_fixed = scan.names_a_format || scan.has_http_client;
    let weak = !found.fixed_by_protocol && !found.is_identifier && !is_fixed;
    let is_open = weak && !scan.selectors.select(path.syntax());
    let evidence = if is_open && is_measured(name) {
        let start = Start {
            path,
            is_algorithm: is_algorithm(&full),
        };
        Evidence::of(
            &mut scan.uses,
            scan.names,
            &scan.selectors,
            function,
            &start,
        )
    } else {
        Evidence::default()
    };
    let input = found.input.as_ref();
    let secret = input.map(|input| input.name.as_str());
    let account = is_open && found.reads_given && evidence.holds(secret);
    let high = account || (is_open && secret.is_some_and(|secret| is_proof(name, secret)));
    let proof = Proven::of(high, account, weak && Input::is_named(input, name));
    let secret = found
        .input
        .map(|input| input.name)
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
        digest: DigestUse {
            role: found.role.unwrap_or_default(),
            evidence,
            proof,
        },
        library: full.into_iter().next(),
    });
}

/// True for a hash with a measured precision. MD2 and MD4 are too rare in the
/// projects.
fn is_measured(hash: &str) -> bool {
    matches!(hash, "MD5" | "SHA-1")
}

/// True when the input of a hash shows a weak password hash.
fn is_proof(hash: &str, input: &str) -> bool {
    is_measured(hash) && is_password(input)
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

/// True for a path that names an algorithm for a function of its crate.
fn is_algorithm(full: &[String]) -> bool {
    full.iter().any(|name| {
        matches!(
            name.as_str(),
            "MessageDigest" | "Md" | "SHA1_FOR_LEGACY_USE_ONLY"
        )
    })
}

/// Climbs from the hash path through the calls around it.
fn use_of(mut found: Use, flow: &Flow<'_>, path: &ast::PathExpr, full: &[String]) -> Use {
    if is_algorithm(full) {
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

/// The name of a secret in the data of a hash.
struct Input {
    name: String,
    /// True when only the word `pwd` says that it is a password.
    is_pwd: bool,
}

impl Input {
    /// True for the name of a password in a hash with a measured precision.
    fn is_named(input: Option<&Self>, hash: &str) -> bool {
        input.is_some_and(|input| !input.is_pwd && is_proof(hash, &input.name))
    }
}

/// The secret in the data of a hash, and whether the function gets the data
/// when it runs.
fn secret_in(flow: &Flow<'_>, args: &[ast::Expr], pwd_is_a_folder: bool) -> (Option<Input>, bool) {
    let values: Vec<Value> = args.iter().map(|arg| flow.eval(arg)).collect();
    let given = values.iter().any(|value| value.at_run_time);
    let pwd = values.iter().find_map(|value| value.pwd.clone());
    let secret = values.into_iter().find_map(Value::person_secret);
    let input = |is_pwd| move |name| Input { name, is_pwd };
    let secret = secret
        .map(input(false))
        .or_else(|| pwd.filter(|_| !pwd_is_a_folder).map(input(true)));
    (secret, given)
}

fn read_secret(flow: &Flow<'_>, found: &mut Use, args: &[ast::Expr]) {
    // A later argument can say more than `pwd`.
    if found.input.as_ref().is_none_or(|input| input.is_pwd) {
        let (input, given) = secret_in(flow, args, found.pwd_is_a_folder);
        found.input = input.or_else(|| found.input.take());
        found.reads_given |= given;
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
    let (input, given) = secret_in(flow, &arguments(call), scan.pwd_is_a_folder);
    // The data can select the algorithm after the code makes the hash object.
    let is_open = !scan.selectors.select(call.syntax());
    let Some(candidate) = scan.found.get_mut(index) else {
        return;
    };
    let hash = &candidate.subject;
    let name = input.as_ref().map(|input| input.name.as_str());
    let account = is_open && given && candidate.digest.evidence.holds(name);
    let high = account || (is_open && name.is_some_and(|name| is_proof(hash, name)));
    let proven = Proven::of(high, account, Input::is_named(input.as_ref(), hash));
    let proofs = scan.proofs.entry(index).or_default();
    let was_sure = candidate.high || proofs.iter().any(|(_, proof)| proof.is_high);
    let was_named =
        candidate.digest.proof.is_named || proofs.iter().any(|(_, proof)| proof.is_named);
    if proven.is_high || proven.is_named {
        proofs.push((call.syntax().text_range().start(), proven));
    }
    // The message names the password that proves the most. A password that a name
    // proves keeps its place, also when the data selects the algorithm.
    if name.is_some() && !was_named && (proven.is_named || !was_sure) {
        candidate.message = hash_message(hash, name);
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
        digest: DigestUse::default(),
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
