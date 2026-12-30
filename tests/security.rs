//! Contract tests of `cargo fallow security`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// The dependencies of the test project.
const STUBS: [&str; 13] = [
    "axum", "sqlx", "aes", "blowfish", "des", "ecb", "md-5", "md2", "md4", "md5", "openssl", "rc4",
    "sha1",
];

/// A web service with a database, with `source` as its library and `extra`
/// files next to it.
fn project(source: &str, extra: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a folder");
    let mut manifest = String::from(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\nexclude = [\"stubs\"]\n\n[features]\nfull = [\"std\"]\nstd = []\n\n[dependencies]\n",
    );
    for name in STUBS {
        manifest.push_str(name);
        manifest.push_str(" = { path = \"stubs/");
        manifest.push_str(name);
        manifest.push_str("\" }\n");
        let stub =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
        write(dir.path(), &format!("stubs/{name}/Cargo.toml"), &stub);
        write(dir.path(), &format!("stubs/{name}/src/lib.rs"), "");
    }
    write(dir.path(), "Cargo.toml", &manifest);
    write(dir.path(), "src/lib.rs", source);
    for (path, text) in extra {
        write(dir.path(), path, text);
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent folder")).expect("create the folder");
    fs::write(full, text).expect("write the file");
}

fn run(root: &Path, args: &[&str]) -> (i32, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .arg("fallow")
        .args(args)
        .arg("--quiet")
        // `report` runs no Cargo command, so it refuses the Cargo flags.
        .args((args.first() != Some(&"report")).then_some("--offline"))
        .output()
        .expect("run the binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).expect("the output is UTF-8"),
    )
}

fn json(root: &Path, args: &[&str]) -> (i32, Value) {
    let mut all = args.to_vec();
    all.extend(["--format", "json"]);
    let (code, text) = run(root, &all);
    let value = serde_json::from_str(&text).unwrap_or_else(|err| panic!("{err}: {text}"));
    (code, value)
}

/// The `(rule, line)` of each finding.
fn found(doc: &Value) -> Vec<(String, u64)> {
    doc["findings"]
        .as_array()
        .expect("the findings")
        .iter()
        .map(|row| {
            (
                row["rule"].as_str().unwrap_or_default().to_owned(),
                row["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

/// The rules that a source reports at the line with the `HIT` comment, with
/// and without `--candidates`. Each other line must have no finding.
#[track_caller]
fn check(source: &str, default: &[&str], candidates: &[&str]) {
    let dir = project(source, &[]);
    let hits: Vec<u64> = source
        .lines()
        .zip(1..)
        .filter(|(line, _)| line.contains("// HIT"))
        .map(|(_, line)| line)
        .collect();
    for (args, rules) in [
        (&["security"][..], default),
        (&["security", "--candidates"][..], candidates),
    ] {
        let (code, doc) = json(dir.path(), args);
        assert_eq!(code, 0, "{doc:#}");
        let expected: Vec<(String, u64)> = rules
            .iter()
            .zip(&hits)
            .map(|(rule, line)| ((*rule).to_owned(), *line))
            .collect();
        assert_eq!(found(&doc), expected, "{args:?}: {doc:#}");
    }
}

/// A token in the format of a provider. The parts keep the text of this file
/// free of a string that looks like a credential.
fn provider_token() -> String {
    ["gh", "p_", "k3JdP0sWqZ7bNfTxY1mCgVh5RuLa9eOi2BtK"].concat()
}

#[test]
fn hardcoded_secret_reports_provider_tokens_and_not_placeholders() {
    let token = provider_token();
    let source = format!(
        r#"
pub const KEY: &str = "{token}"; // HIT
pub const DOCS: &str = "{}{}";
pub const REPEATED: &str = "{}{}";
pub const PREFIX: &str = "{}";
#[cfg(test)]
mod tests {{
    const KEY: &str = "{token}";
}}
"#,
        "AKIA",
        "IOSFODNN7EXAMPLE",
        ["gh", "p_"].concat(),
        "A".repeat(36),
        ["gh", "p_"].concat(),
    );
    check(&source, &[], &["hardcoded-secret"]);
    let dir = project(&source, &[]);
    for format in ["human", "json", "sarif"] {
        let (_, text) = run(
            dir.path(),
            &["security", "--candidates", "--format", format],
        );
        assert!(text.contains("hardcoded-secret"), "{text}");
        assert!(
            !text.contains(&token),
            "the report shows the secret: {text}"
        );
    }
}

#[test]
fn hardcoded_secret_candidates_need_a_secret_name_and_a_random_value() {
    let random = ["q8Zr2", "Lw7Xk", "9Vb4N", "t6Pd1"].concat();
    let source = format!(
        r#"
pub fn login() {{
    let api_secret = "{random}"; // HIT
    let password = "password";
    let title = "{random}";
    let _ = (api_secret, password, title);
}}
"#
    );
    check(&source, &[], &["hardcoded-secret"]);
}

#[test]
fn weak_crypto_needs_a_security_role_for_a_hash() {
    check(
        r"
use md5::{Digest, Md5};
pub fn hash_password(password: &str) -> Vec<u8> {
    Md5::digest(password).to_vec() // HIT
}
",
        &["weak-crypto"],
        &["weak-crypto"],
    );
    check(
        r"
use sha1::{Digest, Sha1};
pub fn store(user_secret: &[u8]) -> Vec<u8> {
    let mut hasher = Sha1::new(); // HIT
    hasher.update(user_secret);
    hasher.finalize().to_vec()
}
",
        &[],
        &["weak-crypto"],
    );
    // A checksum, a protocol constant and a HMAC are no security defect.
    check(
        r"
use sha1::{Digest, Sha1};
pub fn etag(body: &[u8]) -> Vec<u8> {
    Sha1::digest(body).to_vec() // HIT
}
",
        &[],
        &["weak-crypto"],
    );
    // A hash object gets the password in a later statement.
    check(
        r"
use sha1::{Digest, Sha1};
pub fn encode_password(password: &str) -> Vec<u8> {
    let mut hasher = Sha1::new(); // HIT
    hasher.update(password);
    hasher.finalize().to_vec()
}
",
        &["weak-crypto"],
        &["weak-crypto"],
    );
    // The format of the server fixes the algorithm.
    check(
        r"
use md5::{Digest, Md5};
pub fn mysql_password_hash(password: &str) -> Vec<u8> {
    Md5::digest(password).to_vec() // HIT
}
",
        &[],
        &["weak-crypto"],
    );
    // The file verifies an old hash next to a strong one.
    check(
        r"
pub fn hash_password(password: &str) -> String {
    bcrypt::hash(password, 12).unwrap_or_default()
}
pub fn check_old_password_hash(password: &str, stored: &[u8]) -> bool {
    md5::compute(password).0 == stored // HIT
}
",
        &[],
        &["weak-crypto"],
    );
}

#[test]
fn weak_crypto_needs_a_password_in_the_hash_of_the_dependency() {
    // The name of the function alone does not show that a password goes in.
    check(
        r#"
pub fn hash_password(password: &str) {
    let _ = md5::compute("public"); // HIT
    let _ = password;
}
"#,
        &[],
        &["weak-crypto"],
    );
    // The precision of MD2 and MD4 has no measurement.
    check(
        r"
pub fn hash_password(password: &str) {
    md4::Md4::digest(password); // HIT
}
",
        &[],
        &["weak-crypto"],
    );
    // An import of a test module names nothing in the code around it, and an
    // import of a nested module names its own code.
    check(
        r"
pub struct Md5;
impl Md5 {
    pub fn digest(_text: &str) {}
}
pub fn hash_password(password: &str) {
    Md5::digest(password)
}
pub mod old {
    use md5::Md5;
    pub fn hash_password(password: &str) {
        Md5::digest(password) // HIT
    }
}
#[cfg(test)]
mod tests {
    use md5::Md5;
}
",
        &["weak-crypto"],
        &["weak-crypto"],
    );
    // A local type with the same name is not the weak hash.
    check(
        r"
pub struct Md5;
impl Md5 {
    pub fn digest(_text: &str) -> Vec<u8> {
        Vec::new()
    }
}
pub fn hash_password(password: &str) -> Vec<u8> {
    Md5::digest(password)
}
",
        &[],
        &[],
    );
}

#[test]
fn a_client_with_no_accounts_has_no_default_weak_crypto_finding() {
    let dir = project(WEAK_PASSWORD, &[]);
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    let client = manifest.replace("axum = { path = \"stubs/axum\" }\n", "");
    assert_ne!(client, manifest);
    write(dir.path(), "Cargo.toml", &client);
    let (_, doc) = json(dir.path(), &["security"]);
    assert_eq!(doc["total_issues"], 0, "{doc:#}");
    let (_, doc) = json(dir.path(), &["security", "--candidates"]);
    assert_eq!(found(&doc), [("weak-crypto".to_owned(), 2)]);
}

#[test]
fn a_broken_cipher_is_a_candidate_only() {
    check(
        r"
use openssl::symm::{Cipher, encrypt};
pub fn seal(key: &[u8], data: &[u8]) -> Vec<u8> {
    let good = Cipher::aes_256_gcm();
    let weak = Cipher::des_ede3_cbc(); // HIT
    drop(good);
    encrypt(weak, key, None, data).unwrap_or_default()
}
",
        &[],
        &["weak-crypto"],
    );
}

#[test]
fn insecure_randomness_needs_a_secret_as_its_target() {
    check(
        r"
pub fn generate_password() -> String {
    (0..16).map(|_| fastrand::alphanumeric()).collect() // HIT
}
pub fn jitter() -> u64 {
    fastrand::u64(0..100)
}
pub fn strong_password() -> u64 {
    rand::random()
}
",
        &[],
        &["insecure-randomness"],
    );
    check(
        r"
use rand::{Rng, SeedableRng, rngs::SmallRng};
pub fn open() -> u64 {
    let mut rng = SmallRng::seed_from_u64(7);
    let delay = rng.random_range(0..10);
    let session_token = rng.random::<u64>(); // HIT
    session_token + delay
}
",
        &[],
        &["insecure-randomness"],
    );
}

#[test]
fn cleartext_transport_needs_a_request_to_a_public_host() {
    check(
        r#"
const API: &str = "http://api.service-host.io/v1";
pub fn load(client: &reqwest::blocking::Client) {
    let _a = client.get(API).send(); // HIT
    let _b = client.get("https://api.service-host.io/v1").send();
    let _c = client.get("http://localhost:8080/health").send();
    let _d = client.get("http://127.0.0.1/health").send();
    let _e = client.get("http://10.1.2.3/health").send();
    let _f = client.get("http://169.254.169.254/latest/meta-data").send();
    let _g = client.get("http://api.example.com/v1").send();
    let _h = client.get("http://backend:9000/v1").send();
    let _i = xml("http://www.w3.org/2000/svg");
}
fn xml(_namespace: &str) {}
"#,
        &[],
        &["cleartext-transport"],
    );
    check(
        r#"
pub fn endpoint() -> String {
    configure("http://api.service-host.io/v1") // HIT
}
fn configure(url: &str) -> String {
    url.to_owned()
}
"#,
        &[],
        &["cleartext-transport"],
    );
}

#[test]
fn command_injection_is_a_candidate_with_or_without_a_source_inside_the_shell_script() {
    check(
        r#"
use std::process::Command;
pub fn list() {
    let folder = std::env::var("FOLDER").unwrap_or_default();
    let script = format!("ls -la {folder}");
    let _ = Command::new("sh").arg("-c").arg(&script).status(); // HIT
    let _ = Command::new("ls").arg(&folder).status();
    let _ = Command::new("sh").args(["-c", "ls \"$1\"", "sh"]).arg(&folder).status();
    let _ = Command::new("sh").arg("-c").arg("ls -la").status();
    let count: u32 = folder.parse().unwrap_or(0);
    let _ = Command::new("sh").arg("-c").arg("head").arg(count.to_string()).status();
}
"#,
        &[],
        &["command-injection"],
    );
    // A value with no known source is a candidate only.
    check(
        r#"
use std::process::Command;
pub fn list(folder: &str) {
    let mut command = Command::new("bash");
    command.arg("-c").arg(format!("ls {folder}")); // HIT
    let _ = command.status();
}
"#,
        &[],
        &["command-injection"],
    );
}

#[test]
fn a_source_backed_finding_has_a_trace_from_the_source_to_the_sink() {
    let dir = project(
        r#"
use std::process::Command;
pub fn list() {
    let folder = std::env::var("FOLDER").unwrap_or_default();
    let _ = Command::new("sh").arg("-c").arg(format!("ls {}", folder)).status();
}
"#,
        &[],
    );
    let (_, doc) = json(dir.path(), &["security", "--candidates"]);
    let finding = &doc["findings"][0];
    assert_eq!(finding["source_backed"], true, "{doc:#}");
    assert_eq!(finding["cwe"], 78);
    let steps: Vec<(&str, u64)> = finding["trace"]
        .as_array()
        .expect("a trace")
        .iter()
        .map(|step| {
            (
                step["role"].as_str().unwrap_or_default(),
                step["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(steps, [("source", 4), ("sink", 5)]);
}

#[test]
fn unsafe_ffi_is_a_candidate_only() {
    check(
        r"
use std::ffi::c_char;
/// # Safety
/// The caller gives valid buffers.
pub unsafe fn copy(to: *mut c_char, from: *const c_char) {
    unsafe { libc::strcpy(to, from) }; // HIT
    unsafe { libc::strncpy(to, from, 8) };
}
",
        &[],
        &["unsafe-ffi"],
    );
}

const WEAK_PASSWORD: &str =
    "pub fn hash_password(password: &str) -> [u8; 16] {\n    md5::compute(password).0\n}\n";

#[test]
fn test_targets_and_build_scripts_have_no_findings() {
    let dir = project(
        "pub fn f() {}\n",
        &[
            ("tests/it.rs", WEAK_PASSWORD),
            (
                "examples/demo.rs",
                &format!("{WEAK_PASSWORD}fn main() {{}}\n"),
            ),
            ("benches/speed.rs", WEAK_PASSWORD),
            // These paths say nothing about the kind of the target.
            ("build.rs", &format!("{WEAK_PASSWORD}fn main() {{}}\n")),
            ("src/custom.rs", WEAK_PASSWORD),
        ],
    );
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    let target = "\n[[test]]\nname = \"other\"\npath = \"src/custom.rs\"\n";
    write(dir.path(), "Cargo.toml", &format!("{manifest}{target}"));
    let (_, doc) = json(dir.path(), &["security", "--candidates"]);
    assert_eq!(doc["total_issues"], 0, "{doc:#}");
    // The same code in the library is a finding.
    write(dir.path(), "src/lib.rs", WEAK_PASSWORD);
    let (_, doc) = json(dir.path(), &["security"]);
    assert_eq!(found(&doc), [("weak-crypto".to_owned(), 2)]);
}

#[test]
fn code_that_no_build_compiles_has_no_findings() {
    let mut source = String::from(
        "#[cfg(any())]\nmod unreachable;\n#[cfg(test,)]\nmod in_tests;\n#[cfg(feature = \"full\")]\nmod with_full;\n",
    );
    let without_std = format!("#[cfg(not(feature = \"std\"))]\n{WEAK_PASSWORD}");
    for condition in [
        "cfg(any())",
        "cfg(any(),)",
        "cfg(test /* reason */)",
        "cfg_attr(all(), cfg(any()))",
        "cfg(all(unix, not(unix)))",
        "cfg(all(feature = \"full\", not(feature = \"std\")))",
        "cfg_attr(all(), test)",
    ] {
        source.extend(["#[", condition, "]\n", WEAK_PASSWORD]);
    }
    let files = [
        ("src/unreachable.rs", WEAK_PASSWORD),
        ("src/in_tests.rs", WEAK_PASSWORD),
        ("src/with_full.rs", &without_std),
    ];
    let dir = project(&source, &files);
    let (_, doc) = json(dir.path(), &["security", "--candidates"]);
    assert_eq!(doc["total_issues"], 0, "{doc:#}");
}

#[test]
fn a_disabled_module_does_not_hide_a_live_one_with_its_name() {
    let source = "#[cfg(any())]\n#[path = \"old.rs\"]\nmod thing;\n#[path = \"live.rs\"]\nmod thing;\npub use thing::hash_password;\n";
    let dir = project(source, &[("src/live.rs", WEAK_PASSWORD)]);
    let (_, doc) = json(dir.path(), &["security"]);
    assert_eq!(found(&doc), [("weak-crypto".to_owned(), 2)], "{doc:#}");
    assert_eq!(doc["summary"]["skipped"], serde_json::json!([]));
}

/// The hash of a public text next to a password that it does not read.
#[test]
fn weak_crypto_needs_the_password_itself_in_the_hash() {
    for body in [
        "let value = \"public\"; { let value = password; f(value); } md5::compute(value);",
        "let h = md5::Md5::new(); let h = Dummy; h.update(password);",
        "let h = md5::compute(\"public\"); h.update(password);",
        "md5::compute(Some(password).map(|_| \"public\").unwrap_or_default());",
        "store_hash(password, md5::compute(\"public\"));",
        "if let Some(value) = Some(password) { f(value); } else { md5::compute(value()); }",
        "md5::compute(match Some(password) { Some(_) => \"public\", None => \"\" });",
        "let password = \"public\"; md5::compute(password);",
        "let (name, _) = (\"public\", password); md5::compute(name);",
        "#[cfg(test)] let value = password; md5::compute(value);",
        "let mut value = \"a\"; if f() { value = password; } else { md5::compute(value); }",
        "let mut value = \"a\"; if f() { value = password; return; } md5::compute(value);",
        "let mut value = \"a\"; let g = move || { value = password; }; g(); md5::compute(value);",
        "let password = String::default(); md5::compute(password);",
        "let mut password = String::new(); password.push_str(\"guest\"); md5::compute(password);",
        "let password = \"PUBLIC\".to_ascii_lowercase(); md5::compute(password);",
        "md5::compute(format!(\"kind={password}\", password = \"public\"));",
        "let mut value = password; std::mem::take(&mut value); md5::compute(value);",
        "std::mem::take(&mut password); md5::compute(password);",
        "let value = if f() { password } else { api_key() }; md5::compute(value);",
        "let api_key = password.len_text(); let value = if f() { api_key } else { password }; md5::compute(value);",
        "let api_key = password.len_text(); let value = if f() { password } else { api_key }; md5::compute(value);",
        "let value = password.get(1).unwrap_or(\"guest\"); md5::compute(value);",
        "let mut form = password; form.password = f(); form = Form { password: \"guest\" }; md5::compute(form.password);",
        "std::mem::take(&mut password.password); md5::compute(password.password);",
        "let mut value = String::new(); #[cfg(feature = \"full\")] value.push_str(password); #[cfg(not(feature = \"full\"))] md5::compute(value);",
        "let mut value = \"guest\"; let _ = f() && { value = password; true }; md5::compute(value);",
        "let mut value = \"guest\"; let g = async move { value = password; }; md5::compute(value);",
        "let mut value = password; drop(value = \"guest\"); md5::compute(value);",
        "let mut form = password; form.password = \"guest\"; md5::compute(form.password);",
        "let mut value = password; value.truncate(0); md5::compute(value);",
        "let value = if f() { \"guest\" } else { password }; md5::compute(value);",
        "let mut value = password; if f() { value = \"guest\"; } md5::compute(value);",
        "let user = password.len_text(); let password = \"guest\"; let value = if f() { password } else { user }; md5::compute(value);",
        "let user = password.len_text(); let password = \"guest\"; md5::compute(format!(\"{user}:{password}\"));",
        "let user = password.len_text(); let password = \"guest\"; f(format!(\"{password}\", password = user)); md5::compute(password);",
        "let value = \"guest\"; #[cfg(feature = \"full\")] let value = password; #[cfg(not(feature = \"full\"))] md5::compute(value);",
    ] {
        let source = format!("pub fn hash_password(password: &str) {{\n    {body}\n}}\n");
        let dir = project(&source, &[]);
        let (_, doc) = json(dir.path(), &["security"]);
        assert_eq!(doc["total_issues"], 0, "{body}: {doc:#}");
        assert_eq!(doc["summary"]["omitted_candidates"], 1, "{body}");
    }
    for body in [
        "let value = \"public\"; f(value); { let value = password; md5::compute(value); }",
        "let mut h = md5::Md5::new(); if true { h.update(password); }",
        "md5::compute(Some(password).map(|text| text.trim()).unwrap_or_default());",
        "Some(password).map(|text| md5::compute(text));",
        "if let Some(value) = Some(password) { md5::compute(value); }",
        "openssl::hash::hash(openssl::hash::MessageDigest::md5(), password.as_bytes());",
        "md5::compute({ let value = password; value });",
        "md5::compute(format!(\"{password}{}\", \"salt\"));",
        "let password = std::env::var(\"ADMIN\").unwrap(); md5::compute(password);",
        "let mut text = String::new(); text.push_str(password); md5::compute(text);",
        "let x = md5::compute(\"public\"); let password_hash = md5::compute(password);",
        "let value; if f() { value = password.trim(); } else { value = password; } md5::compute(value);",
        "let value; { value = password; } md5::compute(value);",
        "let api_key = password.len_text(); md5::compute(format!(\"{api_key}:{password}\"));",
        "let mut form = password; form.password = \"guest\"; form = password; md5::compute(form.password);",
        "{ let mut password = f(); password.password = \"guest\"; } md5::compute(password.password);",
        "let value = std::mem::take(&mut password.password); md5::compute(value);",
        "let mut h = md5::Md5::new(); f(&mut h); h.update(password);",
        "let value; match f() { 1 => value = password, 2 => return, _ => { value = password.trim(); } } md5::compute(value);",
        "let mut value = password; if f() { value = \"guest\"; return; } md5::compute(value);",
        "let value = if f() { password } else { return }; md5::compute(value);",
        "f(format!(\"{password}\", password = \"guest\")); md5::compute(password);",
        "password.truncate(72); md5::compute(password);",
        "let form = Form { password }; md5::compute(password);",
        "#[cfg(feature = \"full\")] let value = password; #[cfg(not(feature = \"full\"))] let value = password; md5::compute(value);",
    ] {
        let source = format!("pub fn hash_password(password: &str) {{\n    {body}\n}}\n");
        let dir = project(&source, &[]);
        let (_, doc) = json(dir.path(), &["security"]);
        assert_eq!(
            found(&doc),
            [("weak-crypto".to_owned(), 2)],
            "{body}: {doc:#}"
        );
    }
}

#[test]
fn a_variable_hides_an_import_with_its_name() {
    let source = "use md5::compute;\npub fn hash_password(password: &str) {\n    let compute = |_: &str| ();\n    compute(password);\n}\n";
    let dir = project(source, &[]);
    let (_, doc) = json(dir.path(), &["security", "--candidates"]);
    assert_eq!(doc["total_issues"], 0, "{doc:#}");
}

/// A type parameter, a module behind a glob import and a crate that the package
/// does not depend on are not the hash.
#[test]
fn only_the_library_itself_is_the_hash() {
    for source in [
        "use md5::Md5;\npub fn hash_password<Md5: Fake>(password: &str) { Md5::digest(password); }\n",
        "use helpers::*;\npub fn hash_password(password: &str) { crypto::md5::Md5::digest(password); }\n",
    ] {
        let dir = project(source, &[]);
        let (_, doc) = json(dir.path(), &["security", "--candidates"]);
        assert_eq!(doc["total_issues"], 0, "{source}: {doc:#}");
    }
    let source = "use md5::compute;\npub fn hash_password(password: &str, f: Option<fn()>) {\n    if let Some(compute) = f { compute() } else {\n        compute(password); }\n}\n";
    let dir = project(source, &[]);
    assert_eq!(
        found(&json(dir.path(), &["security"]).1),
        [("weak-crypto".to_owned(), 4)]
    );
}

/// A baseline entry of a public text does not hide a password.
#[test]
fn a_new_password_hash_has_its_own_id() {
    let body = |calls: &str| format!("pub fn hash_password(password: &str) {{\n{calls}}}\n");
    let dir = project(&body("    md5::compute(\"public\");\n"), &[]);
    let save = ["security", "--candidates", "--save-baseline", "b.json"];
    assert_eq!(json(dir.path(), &save).0, 0);
    let both = body("    md5::compute(password);\n    md5::compute(\"public\");\n");
    write(dir.path(), "src/lib.rs", &both);
    for args in [
        &["security", "--baseline", "b.json"][..],
        &["security", "--candidates", "--baseline", "b.json"],
    ] {
        let (_, doc) = json(dir.path(), args);
        assert_eq!(found(&doc), [("weak-crypto".to_owned(), 2)], "{doc:#}");
    }
}

/// A token in a host is in no output, and the id does not change with it.
#[test]
fn the_host_of_a_url_is_in_no_output() {
    let run_with = |end: &str| {
        let token = ["glpat", "-", "q8zr2lw7xk9vb4n", end].concat();
        let source = format!("pub const URL: &str = \"http://{token}.service.dev/\";\n");
        let dir = project(&source, &[]);
        for format in [
            "human",
            "json",
            "sarif",
            "codeclimate",
            "markdown",
            "compact",
        ] {
            let (_, text) = run(
                dir.path(),
                &["security", "--candidates", "--format", format],
            );
            assert!(text.contains("cleartext-transport"), "{format}: {text}");
            assert!(!text.contains(&token), "{format} shows the token: {text}");
        }
        let (_, text) = run(
            dir.path(),
            &["security", "--candidates", "--format", "codeclimate"],
        );
        text
    };
    assert_eq!(run_with("t6pd1"), run_with("2rz5m"));
}

#[test]
fn a_trace_does_not_show_the_text_of_a_constant() {
    let value = ["q8Zr2", "Lw7Xk", "9Vb4N", "t6Pd1"].concat();
    let source = format!(
        r#"
const API_SECRET: &str = "{value}";
pub fn plan() {{
    let data = std::env::var(API_SECRET).unwrap_or_default();
    let _ = std::process::Command::new("sh").arg("-c").arg(data);
}}
"#
    );
    let dir = project(&source, &[]);
    for format in ["human", "json", "sarif", "codeclimate", "markdown"] {
        let (_, text) = run(
            dir.path(),
            &["security", "--candidates", "--format", format],
        );
        assert!(text.contains("command-injection"), "{format}: {text}");
        assert!(!text.contains(&value), "{format} shows the secret: {text}");
    }
}

/// The flags of both commands that a shared part implements.
#[test]
fn both_commands_have_the_parse_gate() {
    let dir = project("pub fn broken(", &[]);
    for command in ["security", "flags"] {
        // A run that saves a baseline enforces no gate.
        let save = [
            command,
            "--fail-on-parse-error",
            "--save-baseline",
            "b.json",
        ];
        assert_eq!(json(dir.path(), &save).0, 0);
        let (code, doc) = json(dir.path(), &[command, "--fail-on-parse-error"]);
        let gate = &doc["gate_outcomes"]["parse-error"];
        assert_eq!((code, &gate["status"]), (1, &"fail".into()), "{doc:#}");
        let (code, _) = json(dir.path(), &[command]);
        assert_eq!(code, 0);
        let save = [
            command,
            "--fail-on-parse-error",
            "--json-file",
            "saved.json",
        ];
        assert_eq!(run(dir.path(), &save).0, 1);
        for format in ["sarif", "github-annotations"] {
            let direct = [command, "--fail-on-parse-error", "--format", format];
            let saved = ["report", "--from", "saved.json", "--format", format];
            let texts = [direct.as_slice(), &saved].map(|args| run(dir.path(), args).1);
            assert!(texts[0].contains("src/lib.rs"), "{format}: {}", texts[0]);
            assert_eq!(texts[0], texts[1], "{format}");
        }
    }
}

/// A run can call a comment or a baseline entry stale only when it looked for
/// the finding.
#[test]
fn a_run_that_cannot_judge_an_entry_does_not_call_it_stale() {
    let source = "// fallow-ignore-next-line undeclared-flag\n#[cfg(feature = \"hidden\")]\npub fn a() {}\n#[cfg(feature = \"toggle\")]\npub fn hash_password(password: &str) {\n    md5::compute(password);\n}\n";
    let gate = ["--baseline", "b.json", "--fail-on-stale-baseline"];
    for (command, rule) in [
        (&["security", "--candidates"][..], "weak-crypto"),
        (&["flags"][..], "undeclared-flag"),
    ] {
        let dir = project(source, &[]);
        let save = [command, &["--save-baseline", "b.json"]].concat();
        assert_eq!(json(dir.path(), &save).0, 0);
        let judge = [command, &gate].concat();
        write(dir.path(), "src/lib.rs", "");
        assert_eq!(json(dir.path(), &judge).0, 1, "{rule}: the entry is stale");
        write(
            dir.path(),
            "src/lib.rs",
            &format!("{source}pub fn broken(\n"),
        );
        let (code, doc) = json(dir.path(), &judge);
        assert_eq!(code, 0, "{rule}, no syntax tree: {doc:#}");
        write(dir.path(), "src/lib.rs", source);
        let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read");
        let off = format!("\n[workspace.metadata.fallow.rules]\n{rule} = \"off\"\n");
        write(dir.path(), "Cargo.toml", &format!("{manifest}{off}"));
        let (code, doc) = json(dir.path(), &judge);
        assert_eq!(code, 0, "{rule} is off: {doc:#}");
    }
}

/// The names of these checks and rules are also free names for a boundary rule.
#[test]
fn a_comment_for_a_boundary_rule_is_not_stale_in_these_checks() {
    let source = "// fallow-ignore-next-line security\npub fn f() { bad(); }\nfn bad() {}\n";
    let dir = project(source, &[]);
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read");
    let rule = "\n[[workspace.metadata.fallow.boundaries.sources]]\nrule = \"security\"\npaths = [\"src\"]\ndeny = [\"bad()\"]\n";
    write(dir.path(), "Cargo.toml", &format!("{manifest}{rule}"));
    for args in [
        &["architecture", "--fail-on-findings"][..],
        &["security", "--candidates", "--fail-on-findings"],
    ] {
        assert_eq!(json(dir.path(), args).0, 0, "{args:?}");
    }
    write(
        dir.path(),
        "src/lib.rs",
        "// fallow-ignore-next-line security\npub fn f() {}\n",
    );
    let (_, doc) = json(dir.path(), &["architecture"]);
    assert!(doc.to_string().contains("stale-suppression"), "{doc:#}");
}

/// `--only-rules suppressions` judges the comments and the baseline of the
/// rules that it does not report.
#[test]
fn a_run_for_stale_comments_keeps_the_used_ones() {
    let only = ["--only-rules", "suppressions"];
    let guard = "#[cfg(feature = \"missing\")]\npub fn x() {}\n";
    for (command, rule, source, at) in [
        ("security", "weak-crypto", WEAK_PASSWORD, "    md5"),
        ("flags", "undeclared-flag", guard, "#[cfg"),
    ] {
        let run = |dir: &TempDir, args: &[&str]| {
            let mut all = vec![command];
            all.extend(args);
            if command == "security" {
                all.push("--candidates");
            }
            json(dir.path(), &all)
        };
        let comment = format!("// fallow-ignore-next-line {rule}\n{at}");
        let dir = project(&source.replace(at, &comment), &[]);
        let (code, doc) = run(&dir, &[only[0], only[1], "--fail-on-findings"]);
        assert_eq!(code, 0, "{doc:#}");
        let dir = project(source, &[]);
        run(&dir, &["--save-baseline", "base.json"]);
        let gate = ["--baseline", "base.json", "--fail-on-stale-baseline"];
        let (code, doc) = run(&dir, &[&only[..], &gate[..]].concat());
        assert_eq!((code, &doc["total_issues"]), (0, &0.into()), "{doc:#}");
    }
}

#[test]
fn a_bare_run_never_includes_security_or_flags() {
    let dir = project(WEAK_PASSWORD, &[]);
    for args in [&[][..], &["--preview"][..]] {
        let (_, doc) = json(dir.path(), args);
        let text = doc.to_string();
        for name in ["security", "weak-crypto", "flags"] {
            assert!(doc["sections"].get(name).is_none(), "{name}: {text}");
            assert!(!text.contains(&format!("\"{name}\"")), "{name}: {text}");
        }
    }
    let (code, _) = run(dir.path(), &["--only-analyses", "security"]);
    assert_eq!(
        code, 2,
        "`security` is a command, not an analysis of a bare run"
    );
}

/// The change adds a finding of each command, and `audit` reports neither.
#[test]
fn audit_never_includes_security_or_flags() {
    let dir = project("", &[]);
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            "base",
        ],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .expect("run git");
        assert!(status.success(), "{args:?}");
    }
    let guard = "#[cfg(feature = \"unlisted\")]\npub fn a() {}\n";
    write(dir.path(), "src/lib.rs", &format!("{WEAK_PASSWORD}{guard}"));
    assert_eq!(json(dir.path(), &["security"]).1["total_issues"], 1);
    assert_eq!(json(dir.path(), &["flags"]).1["total_issues"], 1);
    let (_, doc) = json(dir.path(), &["audit", "--base", "HEAD"]);
    assert!(doc["verdict"].is_string(), "{doc:#}");
    let text = doc.to_string();
    for name in ["security", "weak-crypto", "flags", "undeclared-flag"] {
        assert!(!text.contains(&format!("\"{name}\"")), "{name}: {text}");
    }
}

#[test]
fn a_run_without_candidates_counts_the_matches_that_it_leaves_out() {
    let dir = project(
        "pub fn etag(body: &[u8]) -> [u8; 16] {\n    md5::compute(body).0\n}\n",
        &[],
    );
    let (_, doc) = json(dir.path(), &["security"]);
    assert_eq!(doc["total_issues"], 0);
    assert_eq!(doc["summary"]["omitted_candidates"], 1);
    let (_, text) = run(dir.path(), &["security"]);
    assert!(text.contains("--candidates"), "{text}");
}

#[test]
fn severity_gates_suppressions_and_rule_filters_apply() {
    let dir = project(WEAK_PASSWORD, &[]);
    let gate = |doc: &Value| doc["gate_outcomes"]["security-findings"]["status"].clone();
    let (code, doc) = json(dir.path(), &["security"]);
    assert_eq!((code, gate(&doc)), (0, "pass".into()));
    let (code, doc) = json(dir.path(), &["security", "--fail-on-findings"]);
    assert_eq!((code, gate(&doc)), (1, "fail".into()));
    let (_, doc) = json(dir.path(), &["security", "--skip-rules", "weak-crypto"]);
    assert_eq!(doc["total_issues"], 0);
    let (_, doc) = json(dir.path(), &["security", "--only-rules", "weak-crypto"]);
    assert_eq!(doc["total_issues"], 1);
    write(
        dir.path(),
        "src/lib.rs",
        &WEAK_PASSWORD.replace(
            "    md5",
            "    // fallow-ignore-next-line weak-crypto -- an old format\n    md5",
        ),
    );
    let (code, doc) = json(dir.path(), &["security", "--fail-on-findings"]);
    assert_eq!((code, &doc["suppressed"]), (0, &1.into()), "{doc:#}");
}

#[test]
fn a_suppressed_candidate_is_not_stale_without_the_candidates_flag() {
    let dir = project(
        "pub fn etag(body: &[u8]) -> [u8; 16] {\n    // fallow-ignore-next-line weak-crypto\n    md5::compute(body).0\n}\n",
        &[],
    );
    for args in [&["security"][..], &["security", "--candidates"][..]] {
        let (_, doc) = json(dir.path(), args);
        assert!(doc.get("stale_suppressions").is_none(), "{args:?}: {doc:#}");
    }
}

#[test]
fn a_saved_report_renders_the_same_findings() {
    let dir = project(WEAK_PASSWORD, &[]);
    let (code, _) = run(dir.path(), &["security", "--json-file", "saved.json"]);
    assert_eq!(code, 0);
    let (code, text) = run(
        dir.path(),
        &["report", "--from", "saved.json", "--format", "compact"],
    );
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("weak-crypto"), "{text}");
}

#[test]
fn the_sarif_report_has_the_rule_and_the_place() {
    let dir = project(WEAK_PASSWORD, &[]);
    let (code, text) = run(dir.path(), &["security", "--format", "sarif"]);
    let doc: Value = serde_json::from_str(&text).expect("SARIF is JSON");
    assert_eq!(code, 0);
    let row = &doc["runs"][0]["results"][0];
    assert_eq!(row["ruleId"], "weak-crypto", "{doc:#}");
    assert_eq!(row["level"], "warning");
    assert_eq!(
        row["locations"][0]["physicalLocation"]["region"]["startLine"],
        2
    );
}

/// The reports match the published JSON Schema.
#[test]
fn the_reports_match_the_schema() {
    let schema: Value = serde_json::from_str(include_str!("../docs/output-schema.json"))
        .expect("the schema is JSON");
    let validator = jsonschema::validator_for(&schema).expect("the schema compiles");
    let source = format!("{WEAK_PASSWORD}#[cfg(feature = \"missing\")]\npub fn x() {{}}\n");
    let dir = project(&source, &[]);
    for args in [
        &["security"][..],
        &["security", "--lean"][..],
        &["flags"][..],
        &["flags", "--lean"][..],
    ] {
        let command = args[0];
        let (_, doc) = json(dir.path(), args);
        assert_eq!(
            (&doc["kind"], &doc["total_issues"]),
            (&command.into(), &1.into())
        );
        let errors: Vec<String> = validator
            .iter_errors(&doc)
            .map(|err| err.to_string())
            .collect();
        assert!(errors.is_empty(), "{args:?}: {errors:#?}");
    }
}

/// The rows of `security` for a project with these files, on each default run.
fn default_rows(source: &str, extra: &[(&str, &str)]) -> Vec<(String, u64)> {
    let dir = project(source, extra);
    let (_, doc) = json(dir.path(), &["security"]);
    found(&doc)
}

#[test]
fn a_raw_name_and_a_renamed_crate_change_nothing() {
    let raw = "pub fn hash_password(r#password: &str) {\n    md5::compute(r#password);\n}\n";
    assert_eq!(default_rows(raw, &[]), [("weak-crypto".to_owned(), 2)]);
    let local = "mod helpers { pub mod md5 { pub fn compute(_: &str) {} } }\nuse helpers::*;\npub fn hash_password(password: &str) { md5::compute(password) }\n";
    assert_eq!(default_rows(local, &[]), []);
    let nested = "mod helpers { pub mod md5 { pub fn compute(_: &str) {} } }\nmod account {\n    use super::helpers::*;\n    pub fn hash_password(password: &str) { md5::compute(password) }\n}\n";
    assert_eq!(default_rows(nested, &[]), []);
    let dir = project(
        "extern crate old_md5 as md5;\npub fn hash_password(password: &str) { md5::compute(password) }\n",
        &[],
    );
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    let renamed = manifest.replace("md5 = { path", "old_md5 = { package = \"md5\", path");
    assert_ne!(renamed, manifest);
    write(dir.path(), "Cargo.toml", &renamed);
    let (_, doc) = json(dir.path(), &["security"]);
    assert_eq!(found(&doc), [("weak-crypto".to_owned(), 2)], "{doc:#}");
}

/// The order of two declarations of one file, or two files with one module
/// name, must not decide which builds have the code.
#[test]
fn a_file_has_the_conditions_of_its_own_declarations() {
    let hash = |condition: &str| {
        format!(
            "#[cfg({condition})]\npub fn hash_password(password: &str) {{ md5::compute(password) }}\n"
        )
    };
    let on = "#[cfg(feature = \"full\")] #[path = \"same.rs\"] mod active;\n";
    let off = "#[cfg(not(feature = \"full\"))] #[path = \"same.rs\"] mod other;\n";
    let same = hash("feature = \"full\"");
    for source in [format!("{on}{off}"), format!("{off}{on}")] {
        let rows = default_rows(&source, &[("src/same.rs", &same)]);
        assert_eq!(rows, [("weak-crypto".to_owned(), 2)], "{source}");
    }
    let chosen = "#[cfg_attr(feature = \"full\", path = \"a.rs\")] mod backend;\n";
    for (condition, count) in [("feature = \"full\"", 1), ("not(feature = \"full\")", 0)] {
        let rows = default_rows(
            chosen,
            &[("src/a.rs", &hash(condition)), ("src/backend.rs", "")],
        );
        assert_eq!(rows.len(), count, "{condition}");
    }
    let backends = "#[cfg(feature = \"full\")] #[path = \"a.rs\"] mod backend;\n#[cfg(not(feature = \"full\"))] #[path = \"b.rs\"] mod backend;\n";
    let never = hash("not(feature = \"full\")");
    let rows = default_rows(backends, &[("src/a.rs", &never), ("src/b.rs", "")]);
    assert_eq!(rows, []);
}

#[test]
fn a_build_script_can_set_a_feature_without_the_ones_that_it_implies() {
    let source = "#[cfg(all(feature = \"full\", not(feature = \"std\")))]\npub fn hash_password(password: &str) { md5::compute(password) }\n";
    assert_eq!(default_rows(source, &[]), []);
    let script = "fn main() {\n    println!(\"cargo::rustc-cfg=feature=\\\"full\\\"\");\n}\n";
    let rows = default_rows(source, &[("build.rs", script)]);
    assert_eq!(rows, [("weak-crypto".to_owned(), 2)]);
    let helper = script.replace("main", "emit").replace("fn", "pub fn");
    let main = "mod options;\nfn main() { options::emit(); }\n";
    let rows = default_rows(source, &[("build.rs", main), ("options.rs", &helper)]);
    assert_eq!(rows, [("weak-crypto".to_owned(), 2)]);
    let other = script.replace("feature=\\\"full\\\"", "has_clock");
    assert_ne!(other, script);
    assert_eq!(default_rows(source, &[("build.rs", &other)]), []);
}

/// A branch that returns, or the other branch, gives nothing to the sink.
#[test]
fn a_trace_joins_only_places_on_one_path() {
    let sink = "std::process::Command::new(\"sh\").arg(\"-c\").arg(&script);";
    let read = "script = std::env::var(\"DEMO_LABEL\").unwrap_or_default();";
    for (body, backed) in [
        (format!("if on {{ {read} return; }} {sink}"), false),
        (format!("if on {{ {read} }} else {{ {sink} }}"), false),
        (format!("if on {{ {read} }} {sink}"), true),
        (
            format!("if on {{ {read} if f() {{ return; }} else {{ return; }} }} {sink}"),
            false,
        ),
        (
            format!(
                "let run = || {{ let mut script = \"true\"; if on {{ {read} return; }} {sink} }}; run();"
            ),
            false,
        ),
        (
            format!("let run = || {{ if on {{ {read} return; }} }}; run(); {sink}"),
            true,
        ),
    ] {
        let source = format!(
            "pub fn plan(on: bool) {{\n    let mut script = \"true\".to_owned();\n    {body}\n}}\n"
        );
        let dir = project(&source, &[]);
        let (_, doc) = json(dir.path(), &["security", "--candidates"]);
        let rows = doc["findings"].as_array().expect("the findings");
        let found = rows.iter().any(|row| row["source_backed"] == true);
        assert_eq!(found, backed, "{body}: {doc:#}");
    }
}

#[test]
fn a_method_of_another_type_has_its_own_id() {
    let method = |on: bool| {
        let body = if on { "md5::compute(password)" } else { "" };
        format!("    pub fn hash_password(password: &str) {{ {body} }}\n")
    };
    let source = |first: bool| {
        format!(
            "pub struct A;\npub struct B;\nimpl A {{\n{}}}\nimpl B {{\n{}}}\n",
            method(first),
            method(!first)
        )
    };
    let dir = project(&source(true), &[]);
    let (code, _) = run(dir.path(), &["security", "--save-baseline", "b.json"]);
    assert_eq!(code, 0);
    write(dir.path(), "src/lib.rs", &source(false));
    let (_, doc) = json(dir.path(), &["security", "--baseline", "b.json"]);
    assert_eq!(found(&doc), [("weak-crypto".to_owned(), 7)], "{doc:#}");
}

#[test]
fn a_constant_has_its_own_id() {
    let source = |a: &str, b: &str| {
        format!(
            "pub const A: &str = \"{a}://api.service-host.io/v1\";\npub const B: &str = \"{b}://api.service-host.io/v2\";\n"
        )
    };
    let dir = project(&source("http", "https"), &[]);
    let save = ["security", "--candidates", "--save-baseline", "b.json"];
    assert_eq!(run(dir.path(), &save).0, 0);
    write(dir.path(), "src/lib.rs", &source("https", "http"));
    let (_, doc) = json(
        dir.path(),
        &["security", "--candidates", "--baseline", "b.json"],
    );
    assert_eq!(found(&doc), [("cleartext-transport".to_owned(), 2)]);
}

#[test]
fn a_file_with_an_http_client_has_no_default_weak_crypto_finding() {
    let source = "pub fn request() { isahc::get(\"https://api.service-host.io\"); }\npub fn hash_password(password: &str) { md5::compute(password) }\n";
    assert_eq!(default_rows(source, &[]), []);
}

#[test]
fn a_type_alias_of_a_broken_cipher_needs_no_string_in_the_file() {
    check(
        "pub type Cipher<T> = ecb::Encryptor<T>; // HIT\n",
        &[],
        &["weak-crypto"],
    );
}

/// Each body of `hash_password(password: Option<String>, form: Form, on: bool)`
/// with the number of its default findings.
const PASSWORD_BODIES: &[(&str, usize)] = &[
    (
        "let mut bytes = form.password; let p = &mut bytes; p.as_mut_slice().fill(b'x'); md5::compute(bytes);",
        0,
    ),
    (
        "let mut v = vec![\"guest\".to_owned()]; let p = &mut v; p.push(form.password); md5::compute(&v[0]);",
        0,
    ),
    (
        "let input = password.map(|mut s| { { let p = &mut s; let _ = p.match_indices(':').count(); p.truncate(128); p.make_ascii_lowercase(); p.insert_str(0, \"salt\"); } s }); md5::compute(input);",
        1,
    ),
    (
        "if form.password.is_empty() && { form.attempts += 1; true } { form.password.push_str(\"guest\"); md5::compute(form.password); }",
        0,
    ),
    (
        "let p = &mut form.password; let old = std::mem::replace(p, \"guest\".into()); md5::compute(old);",
        1,
    ),
    (
        "let p = &mut form.password; *(p as &mut String) = \"guest\".into(); md5::compute(p.as_bytes());",
        0,
    ),
    (
        "let p = &mut form.password; let _ = (std::mem::replace(p, \"guest\".into()), md5::compute(form.password));",
        0,
    ),
    (
        "let mut other = String::new(); let mut p = &mut form.password; if on { p = &mut other; p.clear(); return; } *p = \"guest\".into(); md5::compute(form.password);",
        0,
    ),
    (
        "let mut x = \"guest\".to_owned(); let mut p = &mut x; let q = &mut p; *q = &mut form.password; md5::compute(x);",
        0,
    ),
    (
        "let mut P = String::new(); let P = &mut P; P.clear(); md5::compute(form.password);",
        1,
    ),
    (
        "let input = password.map(|mut s| { { let p = &mut s; let _ = p.is_ascii(); } s }); md5::compute(input);",
        1,
    ),
    ("if form.is_empty() { md5::compute(form.password); }", 1),
    (
        "if form.password.is_empty() && form.attempts == 0 { form.password.push_str(\"guest\"); md5::compute(form.password); }",
        0,
    ),
    (
        "let mut x = \"guest\".to_owned(); if on && x.is_empty() { log(); } else { x = form.password; } md5::compute(x);",
        0,
    ),
    (
        "let mut a = [\"guest\".to_owned(), String::new()]; let p = &mut a; p[1] = form.password; md5::compute(&a[0]);",
        0,
    ),
    (
        "let p = &mut form.password; *(p as &mut String) = \"guest\".into(); md5::compute(form.password);",
        0,
    ),
    (
        "let p = &mut form.password; p.truncate(0usize); p.push_str(\"guest\"); md5::compute(form.password);",
        0,
    ),
    (
        "if password.is_empty() && let Some(password) = form.password { md5::compute(password); }",
        1,
    ),
    (
        "if password.is_empty() && { password = form.password; true } { md5::compute(password); }",
        1,
    ),
    (
        "let input = password.map(|mut s| { if on { let p = &mut s; p.push_str(\"salt\"); } s }); md5::compute(input);",
        1,
    ),
    (
        "let input = password.map(|mut s| { if on { let p = &mut s; p.clear(); p.push_str(\"guest\"); } s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|s| { if s.is_empty() { let mut s = String::new(); s.push_str(\"guest\"); } s }); md5::compute(input);",
        1,
    ),
    (
        "let mut p = &mut form; p.attempts += 1; md5::compute(form.password);",
        1,
    ),
    (
        "let mut other = String::new(); let mut p = &mut form.password; if on { (p) = &mut other; } p.clear(); p.push_str(\"guest\"); md5::compute(form.password);",
        0,
    ),
    (
        "if on && (form.password.is_empty()) { form.password.push_str(\"guest\"); md5::compute(form.password); }",
        0,
    ),
    (
        "if on || form.password.is_empty() { form.password.push_str(\"salt\"); md5::compute(form.password); }",
        1,
    ),
    (
        "if form.password.is_empty() { form.password.reserve(8); form.password.push_str(\"guest\"); md5::compute(form.password); }",
        0,
    ),
    (
        "if form.password.is_empty() { log(); } md5::compute(form.password);",
        1,
    ),
    (
        "let p = &mut form.password; let _old = std::mem::take(p); p.push_str(\"guest\"); md5::compute(p.as_bytes());",
        0,
    ),
    (
        "let p = &mut form.password; let _old = std::mem::replace(p, String::new()); p.push_str(\"guest\"); md5::compute(p.as_bytes());",
        0,
    ),
    (
        "let p = &mut form.password; p.push_str(\"salt\"); md5::compute(p.as_bytes());",
        1,
    ),
    (
        "let input = password.map(|mut s| { if !s.is_empty() { let _ = std::mem::replace(&mut s, \"guest\".to_owned()); } else { let s = String::new(); drop(s); } s }).unwrap_or_default(); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|s| { if on { let mut s = String::new(); reset(&mut s); } s }); md5::compute(input);",
        1,
    ),
    (
        "let me = &mut *form; if me.password.is_empty() { return; } md5::compute(form.password);",
        1,
    ),
    (
        "let mut bytes = String::new(); let p = &mut bytes; p.push_str(&form.password); md5::compute(bytes);",
        1,
    ),
    (
        "let p = &mut form.password; let q = p; q.clear(); q.push_str(\"guest\"); md5::compute(form.password);",
        0,
    ),
    (
        "let p = &mut form.password; own_macro!(p); md5::compute(form.password);",
        0,
    ),
    (
        "let mut x = String::new(); let p = &mut x; let x = \"guest\"; p.push_str(&form.password); md5::compute(x);",
        0,
    ),
    (
        "{ let form = &mut form; form.password.clear(); form.password.push_str(\"guest\"); } md5::compute(form.password);",
        0,
    ),
    (
        "let mut other = \"guest\".to_owned(); let mut slot = String::new(); { let slot = &mut other; slot.reserve(8); } slot.push_str(&form.password); md5::compute(other);",
        0,
    ),
    (
        "let mut other = \"guest\".to_owned(); let mut slot = &mut other; let mut removed = String::new(); slot = &mut removed; slot.push_str(&form.password); md5::compute(other);",
        0,
    ),
    (
        "let mut fields = [\"guest\".to_owned(), String::new()]; let value = &mut fields[1]; *value = form.password; md5::compute(fields[0].as_bytes());",
        0,
    ),
    (
        "let password = \"guest\"; let input = form.user.map(|user| { if let Some(password) = user.password { password } else { return password; } }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|mut s| { let _unused = { let mut s = String::new(); std::mem::take(&mut s) }; s }); md5::compute(input);",
        1,
    ),
    (
        "let bytes = &mut form.password; bytes.make_ascii_lowercase(); std::str::from_utf8(bytes).unwrap(); md5::compute(bytes);",
        1,
    ),
    (
        "let mut text = form.password; if !(text.is_empty()) { text.push_str(\"-salt\"); } md5::compute(text);",
        1,
    ),
    (
        "let mut s = String::new(); if s.is_empty() { s.push_str(&form.password); s.push_str(\"-salt\"); md5::compute(s); }",
        1,
    ),
    (
        "let input = password.map(|mut s| { reset(&mut s); s }); md5::compute(input);",
        0,
    ),
    (
        "let me = &mut *form; me.password = \"guest\".into(); md5::compute(form.password);",
        0,
    ),
    (
        "let me = &mut *form; if on { me.password.clear(); } md5::compute(form.password);",
        0,
    ),
    (
        "let me = &mut *form; reset(me); md5::compute(form.password);",
        0,
    ),
    (
        "let input = password.map(|mut s| { let input = &mut s; *input = \"guest\".into(); s }).unwrap_or_default(); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|s| { let s = s.len().to_string(); return s; }).unwrap_or_default(); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|mut s| { s = \"guest\".into(); if on { return s; } s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|s| { let short = s.trim(); if !short.is_empty() { return short.to_owned(); } s }); md5::compute(input);",
        1,
    ),
    (
        "let input = password.map(|mut s| { if on { s.truncate(0); s.push_str(\"guest\"); } s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|mut s| { if s.is_empty() { s.push_str(\"guest\"); } s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|mut s| { if !s.is_empty() { s.push_str(\"salt\"); } s }); md5::compute(input);",
        1,
    ),
    (
        "if form.password.is_empty() { form.password.push_str(\"guest\"); } md5::compute(form.password);",
        0,
    ),
    (
        "let input = password.map(|mut value| { value.insert_str(0, salt()); value }); md5::compute(input);",
        1,
    ),
    (
        "let input = password.map(|mut value| { value.push_str(salt()); value }); md5::compute(input);",
        1,
    ),
    (
        "let input = password.map(|mut value| { value.clear(); value.push_str(salt()); value }); md5::compute(input);",
        0,
    ),
    (
        "let password: &[u8] = password.as_ref().map_or(&[], |v| &v[..]); md5::compute(password);",
        1,
    ),
    (
        "let password = password.map_or(\"\".to_string(), |s| s.to_owned()); md5::compute(password);",
        1,
    ),
    (
        "let me = &mut *form; me.attempts += 1; md5::compute(form.password);",
        1,
    ),
    ("reset(&mut form); md5::compute(form.password);", 0),
    (
        "let input = password.map_or(\"\", |s| { if s.is_empty() { return \"guest\"; } s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map_or(\"\", |s| { if s.is_empty() { return \"\"; } s }); md5::compute(input);",
        1,
    ),
    (
        "let input = password.map_or_else(String::new, |mut s| { let other = \"guest\"; s.clear(); s.push_str(other); s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|mut s| { if on { s = \"guest\".into(); } s }); md5::compute(input);",
        0,
    ),
    (
        "let input = password.map(|mut s| { s = s.trim().to_owned(); s }); md5::compute(input);",
        1,
    ),
    (
        "match &mut password { None => {} Some(text) => { *text = text.len().to_string(); let password = text.clone(); md5::compute(password); } }",
        0,
    ),
    (
        "match &mut password { None => {} Some(text) => { *text = text.trim().to_owned(); let password = text.clone(); md5::compute(password); } }",
        1,
    ),
    (
        "let password = match &mut password { Some(text) => { text.clear(); text.push_str(\"guest\"); text } None => return }; md5::compute(password);",
        0,
    ),
    (
        "form.password = form.password.take().and(Some(\"guest\".into())); md5::compute(form.password);",
        0,
    ),
    (
        "let password = password.map_or_else(|| \"guest\".to_owned(), |text| text); md5::compute(password);",
        0,
    ),
    (
        "let password = password.map_or_else(String::new, |text| text); md5::compute(password);",
        1,
    ),
    ("md5::compute(password.unwrap_or_default());", 1),
    ("md5::compute(password.unwrap_or(\"\"));", 1),
    ("md5::compute(password.unwrap_or_else(String::new));", 1),
    (
        "md5::compute(password.or_else(|| Some(guest())).unwrap());",
        0,
    ),
    ("md5::compute(password.or(Some(guest())).unwrap());", 0),
    (
        "form.password = \"guest\".into(); let other = form; md5::compute(other.password);",
        0,
    ),
    (
        "form.password = \"guest\".into(); let Form { password } = form; md5::compute(password);",
        0,
    ),
    (
        "form.password = \"guest\".into(); let form = &form; md5::compute(&form.password);",
        0,
    ),
    ("let other = form; md5::compute(other.password);", 1),
    (
        "let Form { password: text } = form; let password = text; md5::compute(password);",
        1,
    ),
    (
        "let _ = form.password.take(); md5::compute(form.password);",
        0,
    ),
    (
        "if let Some(password) = password.take() { md5::compute(password); }",
        1,
    ),
    (
        "match password.take() { None => {} Some(password) => { md5::compute(password); } }",
        1,
    ),
    (
        "let Some(text) = form.password.take() else { return }; let password = text; md5::compute(password);",
        1,
    ),
    (
        "let password = match form.password.take() { Some(s) => s, None => return }; md5::compute(password);",
        1,
    ),
    ("md5::compute(std::format!(\"{password}\"));", 1),
    (
        "let input = password.or_else(|| { log(); None }); md5::compute(input);",
        1,
    ),
    (
        "md5::compute(password.unwrap_or_else(|| { return \"guest\"; }));",
        0,
    ),
    (
        "match &mut password { None => {} Some(text) => { let password = text; md5::compute(password); } }",
        1,
    ),
    (
        "match core::mem::take(&mut password) { None => {} Some(password) => { md5::compute(password); } }",
        1,
    ),
    (
        "form.password = form.password.take().map(|s| s.trim().to_owned()); md5::compute(form.password);",
        1,
    ),
    (
        "form.password = \"guest\".into(); if let Form { password: password @ Some(_) } = form { md5::compute(password); }",
        0,
    ),
    (
        "md5::compute(password.or_else(|| { log(); return None; }).unwrap());",
        1,
    ),
    (
        "let password = std::mem::take(&mut password); md5::compute(password);",
        1,
    ),
    (
        "let mut x = password; drop (x = guest()); md5::compute(x);",
        0,
    ),
    ("let mut x = password; (x) = guest(); md5::compute(x);", 0),
    (
        "let mut x = guest(); let _ = on && ({ x = password; true }); md5::compute(x);",
        0,
    ),
    (
        "let mut h = md5::Md5::new(); #[cfg(all(feature = \"full\", not(feature = \"std\")))] h.update(password); h.finalize();",
        0,
    ),
    (
        "let mut h = md5::Md5::new(); #[cfg(feature = \"std\")] h.update(password); h.finalize();",
        1,
    ),
];

#[test]
fn the_password_is_the_value_at_the_hash() {
    for (body, expected) in PASSWORD_BODIES {
        let source = format!(
            "pub fn hash_password(mut password: Option<String>, mut form: Form, on: bool) {{ {body} }}\n"
        );
        assert_eq!(default_rows(&source, &[]).len(), *expected, "{body}");
    }
}

#[test]
fn a_long_chain_of_closures_keeps_the_password() {
    let chain = ".map(|s| s.trim().to_owned())".repeat(400);
    let source = format!(
        "pub fn hash_password(password: Option<String>) {{ let text = password{chain}; md5::compute(text); }}\n"
    );
    assert_eq!(default_rows(&source, &[]).len(), 1);
}

#[test]
fn nested_closures_do_not_multiply_the_time() {
    let mut body = "if x == 0 { return x; } x".to_owned();
    for _ in 0..40 {
        body = format!(
            "if x == 1 {{ return 1; }} let y = Some(x).map(|x| {{ {body} }}); if on {{ x = Some(x).map(|x| {{ return y; }}); }} y.expect(\"number\")"
        );
    }
    let source = format!("pub fn nested(mut x: u32, on: bool) -> u32 {{ {body} }}\n");
    assert_eq!(default_rows(&source, &[]), []);
}

/// The findings of a function in `src/tool.rs` that a build has only without
/// the feature `a`, with `extra` at the end of the manifest.
fn rows_without_a(extra: &str, library: &str, condition: &str) -> usize {
    let tool = format!(
        "#[cfg({condition})]\npub fn hash_password(password: &str) {{ md5::compute(password) }}\nfn main() {{}}\n"
    );
    let dir = project(library, &[("src/tool.rs", &tool)]);
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    let manifest = manifest.replace("std = []", &format!("std = []\na = []\n{extra}"));
    write(dir.path(), "Cargo.toml", &manifest);
    found(&json(dir.path(), &["security"]).1).len()
}

#[test]
fn a_target_is_built_only_with_its_required_features() {
    let target = |needs: &str| {
        format!("[[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\nrequired-features = [{needs}]\n")
    };
    let without = "not(feature = \"a\")";
    assert_eq!(rows_without_a(&target("\"a\""), "", without), 0);
    assert_eq!(rows_without_a(&target(""), "", without), 1);
    // The library also has the file.
    assert_eq!(rows_without_a(&target("\"a\""), "mod tool;", without), 1);
}

#[test]
fn a_feature_of_an_optional_dependency_turns_the_dependency_on() {
    let extra = |mark: &str| {
        format!(
            "all = [\"extra{mark}/plus\"]\n[dependencies.extra]\npackage = \"rc4\"\npath = \"stubs/rc4\"\noptional = true\n"
        )
    };
    let condition = "all(feature = \"all\", not(feature = \"extra\"))";
    assert_eq!(rows_without_a(&extra(""), "mod tool;", condition), 0);
    assert_eq!(rows_without_a(&extra("?"), "mod tool;", condition), 1);
}

#[test]
fn a_module_path_of_any_form_has_its_condition() {
    let hash = "#[cfg(not(feature = \"std\"))]\npub fn hash_password(password: &str) { md5::compute(password) }\n";
    for (declaration, file) in [
        (
            "#[cfg_attr(all(\n// The fast one.\nfeature = \"std\"), path = \"fast.rs\")] mod backend;",
            "src/fast.rs",
        ),
        (
            "#[cfg_attr(feature = \"std\", path = r\"alt/fast.rs\")] mod backend;",
            "src/alt/fast.rs",
        ),
        (
            "#[cfg_attr(feature = \"std\", cfg_attr(unix, path = \"fast.rs\"))] mod backend;",
            "src/fast.rs",
        ),
        (
            "#[cfg_attr(feature = \"std\", path = \"fast\")] mod backend { mod inner; }",
            "src/fast/inner.rs",
        ),
    ] {
        let usual = [("src/backend.rs", ""), ("src/backend/inner.rs", "")];
        let extra = [&usual[..], &[(file, hash)]].concat();
        assert_eq!(default_rows(declaration, &extra), [], "{declaration}");
        let unconditional = declaration.replace("feature = \"std\"", "unix");
        assert_eq!(
            default_rows(&unconditional, &extra).len(),
            1,
            "{declaration}"
        );
    }
}
