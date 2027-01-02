//! Contract tests of `cargo fallow flags`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a folder");
    for (path, text) in files {
        let full = dir.path().join(path);
        fs::create_dir_all(full.parent().expect("a parent folder")).expect("create the folder");
        fs::write(full, text).expect("write the file");
    }
    dir
}

/// The manifest of a crate with the given `[features]` lines.
fn manifest(features: &str) -> String {
    format!(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n[features]\n{features}\n"
    )
}

fn run(root: &Path, args: &[&str]) -> (i32, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .args(["fallow", "flags", "--quiet", "--offline"])
        .args(args)
        .output()
        .expect("run the binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).expect("the output is UTF-8"),
    )
}

fn json(root: &Path) -> Value {
    let (code, text) = run(root, &["--format", "json"]);
    assert_eq!(code, 0, "{text}");
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("{err}: {text}"))
}

/// The `(rule, flag, path, line)` of each finding.
fn found(doc: &Value) -> Vec<(&str, &str, &str, u64)> {
    doc["findings"]
        .as_array()
        .expect("the findings")
        .iter()
        .map(|row| {
            (
                row["rule"].as_str().unwrap_or_default(),
                row["flag_name"].as_str().unwrap_or_default(),
                row["path"].as_str().unwrap_or_default(),
                row["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn an_undeclared_feature_is_a_finding() {
    let dir = project(&[
        ("Cargo.toml", &manifest("known = []")),
        (
            "src/lib.rs",
            r#"#[cfg(feature = "known")]
pub fn a() {}
#[cfg(feature = "unlisted")]
pub fn b() {}
pub fn c() -> bool {
    cfg!(feature = "missing")
}
// A macro body is compiled with the features of its caller.
#[macro_export]
macro_rules! gate {
    () => {
        #[cfg(feature = "of-the-caller")]
        fn gated() {}
    };
}
"#,
        ),
    ]);
    let doc = json(dir.path());
    assert_eq!(
        found(&doc),
        [
            ("undeclared-flag", "unlisted", "src/lib.rs", 3),
            ("undeclared-flag", "missing", "src/lib.rs", 6),
        ]
    );
    assert_eq!(doc["findings"][0]["kind"], "cargo_feature");
}

#[test]
fn a_feature_that_check_cfg_or_the_build_script_names_is_declared() {
    let lints = "\n[lints.rust]\nunexpected_cfgs = { level = \"warn\", check-cfg = ['cfg(feature, values(\"listed\"))'] }\n";
    let source = "#[cfg(feature = \"listed\")]\npub fn a() {}\n#[cfg(feature = \"emitted\")]\npub fn b() {}\n";
    let build = "fn main() {\n    println!(\"cargo::rustc-cfg=feature=\\\"emitted\\\"\");\n}\n";
    let dir = project(&[
        ("Cargo.toml", &format!("{}{lints}", manifest(""))),
        ("src/lib.rs", source),
        ("build.rs", build),
    ]);
    assert_eq!(found(&json(dir.path())), []);
    fs::write(dir.path().join("Cargo.toml"), manifest("")).expect("write the manifest");
    fs::remove_file(dir.path().join("build.rs")).expect("remove the build script");
    assert_eq!(found(&json(dir.path())).len(), 2);
}

#[test]
fn an_unused_feature_enables_nothing_and_no_code_checks_it() {
    let dir = project(&[
        (
            "Cargo.toml",
            &manifest(
                "default = []\ndead = []\nchecked = []\nparent = [\"child\"]\nchild = []\nscripted = []",
            ),
        ),
        (
            "src/lib.rs",
            "#[cfg(feature = \"checked\")]\npub fn a() {}\n",
        ),
        (
            "build.rs",
            "fn main() {\n    let _on = std::env::var_os(\"CARGO_FEATURE_SCRIPTED\").is_some();\n}\n",
        ),
    ]);
    assert_eq!(
        found(&json(dir.path())),
        [("unused-flag", "dead", "Cargo.toml", 10)]
    );
}

#[test]
fn a_feature_that_each_dependent_turns_on_is_always_on() {
    let lib = "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[features]\ndefault = [\"fast\"]\nfast = []\n";
    let app = |entry: &str| {
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ncore = {{ path = \"../core\"{entry} }}\n"
        )
    };
    let dir = project(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"core\"]\nresolver = \"3\"\n",
        ),
        ("core/Cargo.toml", lib),
        (
            "core/src/lib.rs",
            "#[cfg(feature = \"fast\")]\npub fn a() {}\n",
        ),
        ("app/Cargo.toml", &app("")),
        ("app/src/lib.rs", ""),
    ]);
    assert_eq!(
        found(&json(dir.path())),
        [("always-on-flag", "fast", "core/Cargo.toml", 9)]
    );
    fs::write(
        dir.path().join("app/Cargo.toml"),
        app(", default-features = false"),
    )
    .expect("write the manifest");
    assert_eq!(found(&json(dir.path())), []);
}

#[test]
fn a_guard_that_no_build_can_meet_is_dead() {
    let dir = project(&[
        (
            "Cargo.toml",
            &manifest("full = [\"std\"]\nstd = []\nother = []"),
        ),
        (
            "src/lib.rs",
            r#"#[cfg(all(feature = "full", not(feature = "std")))]
pub fn never() {}
#[cfg(all(feature = "full", not(feature = "other")))]
pub fn sometimes() {}
#[cfg(feature = "std")]
pub mod inner {
    #[cfg(not(feature = "std"))]
    pub fn never() {}
}
#[cfg(any(feature = "other", not(feature = "other")))]
pub fn always() {}
"#,
        ),
    ]);
    assert_eq!(
        found(&json(dir.path())),
        [
            ("dead-flag-guard", "full", "src/lib.rs", 1),
            ("dead-flag-guard", "std", "src/lib.rs", 7),
            ("always-on-flag", "other", "src/lib.rs", 10),
        ]
    );
}

const TOGGLES: &str = r#"pub fn run() -> bool {
    let documented = std::env::var("DEMO_ENABLE_FAST").is_ok();
    let hidden = std::env::var_os("DEMO_ENABLE_HIDDEN").is_some();
    let _ = std::env::var("DEMO_ENABLE_IGNORED");
    let term = std::env::var("TERM").is_ok();
    documented && hidden && term
}
#[cfg(all(feature = "a", not(feature = "a")))]
pub fn never() -> bool {
    option_env!("DEMO_ENABLE_NEVER").is_some()
}
"#;

#[test]
fn environment_toggles_are_cross_referenced() {
    let dir = project(&[
        ("Cargo.toml", &manifest("a = []")),
        ("src/lib.rs", TOGGLES),
        (
            "README.md",
            "Set `DEMO_ENABLE_FAST`, `DEMO_ENABLE_IGNORED` or `DEMO_ENABLE_NEVER`.\n",
        ),
    ]);
    let doc = json(dir.path());
    assert_eq!(
        found(&doc),
        [
            ("undeclared-flag", "DEMO_ENABLE_HIDDEN", "src/lib.rs", 3),
            ("unused-flag", "DEMO_ENABLE_IGNORED", "src/lib.rs", 4),
            ("dead-flag-guard", "a", "src/lib.rs", 8),
            ("dead-flag-guard", "DEMO_ENABLE_NEVER", "src/lib.rs", 10),
        ],
        "{doc:#}"
    );
    assert_eq!(doc["findings"][0]["kind"], "environment_variable");
    let names: Vec<&str> = doc["summary"]["flags"]
        .as_array()
        .expect("the inventory")
        .iter()
        .filter_map(|row| row["flag_name"].as_str())
        .collect();
    assert!(names.contains(&"DEMO_ENABLE_FAST"), "{names:?}");
    assert!(names.contains(&"a"), "{names:?}");
}

/// A build script can set a feature, and Cargo then does not turn on the
/// features that it implies.
#[test]
fn a_feature_that_the_build_script_sets_does_not_imply_another() {
    let source = "#[cfg(all(feature = \"full\", not(feature = \"std\")))]\npub fn reach() {}\n";
    let build =
        |value: &str| format!("fn main() {{\n    println!(\"cargo::rustc-cfg={value}\");\n}}\n");
    let dir = project(&[
        ("Cargo.toml", &manifest("full = [\"std\"]\nstd = []")),
        ("src/lib.rs", source),
        ("build.rs", &build("feature=\\\"full\\\"")),
    ]);
    assert_eq!(found(&json(dir.path())), []);
    fs::write(dir.path().join("build.rs"), build("has_clock")).expect("write the script");
    assert_eq!(
        found(&json(dir.path())),
        [("dead-flag-guard", "full", "src/lib.rs", 1)]
    );
}

#[test]
fn a_saved_report_does_not_document_a_toggle() {
    let source = "pub fn x() -> bool {\n    std::env::var(\"DEMO_ENABLE_X\").is_ok()\n}\n";
    for format in [
        "json",
        "human",
        "sarif",
        "codeclimate",
        "compact",
        "markdown",
    ] {
        let dir = project(&[("Cargo.toml", &manifest("")), ("src/lib.rs", source)]);
        let args = [
            "--fail-on-findings",
            "--format",
            format,
            "--output-file",
            "saved",
        ];
        for _ in 0..2 {
            assert_eq!(run(dir.path(), &args).0, 1, "{format}");
        }
    }
}

#[test]
fn a_baseline_does_not_hide_a_new_read_on_the_same_line() {
    let read = "std::env::var(\"DEMO_ENABLE_X\").is_ok()";
    let source = |body: &str| format!("pub fn x() -> bool {{ {body} }}\n");
    let dir = project(&[("Cargo.toml", &manifest("")), ("src/lib.rs", &source(read))]);
    run(dir.path(), &["--save-baseline", "base.json"]);
    let gate = ["--baseline", "base.json", "--fail-on-findings"];
    assert_eq!(run(dir.path(), &gate).0, 0);
    let more = format!("{read} || option_env!(\"DEMO_ENABLE_X\").is_some()");
    fs::write(dir.path().join("src/lib.rs"), source(&more)).expect("write the source");
    assert_eq!(run(dir.path(), &gate).0, 1);
}

#[test]
fn the_spelling_and_the_place_of_a_condition_do_not_matter() {
    let long = "x".repeat(65);
    let source = format!(
        r#"#[cfg(feature = "{long}")]
pub fn a() {{}}
#[cfg(feature = "f\x61st")]
pub fn b() {{}}
#[cfg_attr(unix, cfg(feature = "miss"))]
pub fn c() {{}}
cfg_if::cfg_if! {{
    if #[cfg(feature = "branch")] {{
        #[macro_export]
        macro_rules! gate {{
            () => {{ #[cfg(feature = "of-the-caller")] fn f() {{}} }};
        }}
    }}
}}
"#
    );
    let dir = project(&[
        ("Cargo.toml", &manifest(&format!("{long} = []\nfast = []"))),
        ("src/lib.rs", &source),
    ]);
    assert_eq!(
        found(&json(dir.path())),
        [
            ("undeclared-flag", "miss", "src/lib.rs", 5),
            ("undeclared-flag", "branch", "src/lib.rs", 8),
        ]
    );
}

#[test]
fn only_a_switch_with_a_whole_literal_name_is_a_toggle() {
    let source = r#"pub fn a() -> bool {
    option_env!(concat!("DEMO_ENABLE_", "X")).is_some()
}
pub fn b() -> bool {
    std::env::var("DEMO_MODE").is_ok_and(|v| v == "true") && true
}
#[cfg(any())]
pub fn path() -> String {
    std::env::var("HOME").unwrap()
}
#[cfg(all(feature = "full", not(feature = "std")))]
pub fn c() -> bool {
    std::env::var("DEMO_ENABLE_C").is_ok()
}
"#;
    let dir = project(&[
        ("Cargo.toml", &manifest("full = [\"std\"]\nstd = []")),
        ("src/lib.rs", source),
    ]);
    assert_eq!(
        found(&json(dir.path())),
        [
            ("undeclared-flag", "DEMO_MODE", "src/lib.rs", 5),
            ("dead-flag-guard", "full", "src/lib.rs", 11),
            ("dead-flag-guard", "DEMO_ENABLE_C", "src/lib.rs", 13),
        ]
    );
}

#[test]
fn each_format_and_the_gate_work() {
    let dir = project(&[("Cargo.toml", &manifest("dead = []")), ("src/lib.rs", "")]);
    let (code, text) = run(dir.path(), &[]);
    assert_eq!(code, 0);
    assert!(
        text.contains("unused-flag") && text.contains("dead"),
        "{text}"
    );
    let (_, text) = run(dir.path(), &["--format", "sarif"]);
    let doc: Value = serde_json::from_str(&text).expect("SARIF is JSON");
    assert_eq!(doc["runs"][0]["results"][0]["ruleId"], "unused-flag");
    let (code, _) = run(dir.path(), &["--fail-on-findings"]);
    assert_eq!(code, 1);
}

/// The findings of a crate with the feature `full`, which turns on `std`.
fn findings_of(source: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let manifest = manifest("full = [\"std\"]\nstd = []");
    let mut files = vec![("Cargo.toml", manifest.as_str()), ("src/lib.rs", source)];
    files.extend(extra);
    let dir = project(&files);
    found(&json(dir.path()))
        .iter()
        .map(|row| (row.0.to_owned(), row.1.to_owned()))
        .collect()
}

#[test]
fn only_a_comparison_of_the_value_itself_makes_a_toggle() {
    let toggle = [("undeclared-flag".to_owned(), "DEMO_PATH".to_owned())];
    for (body, is_toggle) in [
        (
            r#"std::env::var("DEMO_PATH").is_ok_and(|p| debug == "1" && p.starts_with("/"))"#,
            false,
        ),
        (
            r#"std::env::var("DEMO_PATH").unwrap_or("".into()) == "/var""#,
            false,
        ),
        (
            r#"std::env::var("DEMO_PATH").unwrap().parse::<u16>().is_ok()"#,
            false,
        ),
        (
            r#"std::env::var("DEMO_PATH").ok().filter(|p| p.starts_with("/")).is_some()"#,
            false,
        ),
        (
            r#"std::env::var("DEMO_PATH").is_ok_and(|s| s.split("/").any(|s| s == "1"))"#,
            false,
        ),
        (
            r#"std::env::var("DEMO_PATH").unwrap_or_default() == dir("1")"#,
            false,
        ),
        (
            r#"std::env::var("DEMO_PATH").ok().filter(|p| !p.is_empty()).is_some()"#,
            true,
        ),
        (r#"std::env::var("DEMO_PATH").as_deref() == Ok("1")"#, true),
        (
            r#"std::env::var("DEMO_PATH").unwrap_or_default() == "true""#,
            true,
        ),
        (
            r#"std::env::var("DEMO_PATH").is_ok_and(|p| p.trim() != "0")"#,
            true,
        ),
        (
            r#"std::env::var("DEMO_PATH").ok().filter(|p| p != "").is_some()"#,
            true,
        ),
    ] {
        let source = format!("pub fn x(debug: &str) -> bool {{\n    {body}\n}}\n");
        let expected = if is_toggle { &toggle[..] } else { &[] };
        assert_eq!(findings_of(&source, &[]), expected, "{body}");
    }
}

#[test]
fn a_dropped_presence_check_is_an_unused_toggle() {
    let readme = ("README.md", "Set DEMO_ENABLE_X.\n");
    for (body, is_unused) in [
        (r#"let _ = std::env::var("DEMO_ENABLE_X").is_ok();"#, true),
        (r#"let _ = option_env!("DEMO_ENABLE_X").is_some();"#, true),
        (
            r#"let _ = std::env::var("DEMO_ENABLE_X").expect("set it");"#,
            false,
        ),
        (
            r#"let _on = std::env::var("DEMO_ENABLE_X").is_ok();"#,
            false,
        ),
    ] {
        let found = findings_of(&format!("pub fn x() {{\n    {body}\n}}\n"), &[readme]);
        assert_eq!(!found.is_empty(), is_unused, "{body}: {found:?}");
    }
}

#[test]
fn a_text_that_names_a_toggle_documents_it() {
    let read = |name: &str| format!("pub fn x() -> bool {{ std::env::var(\"{name}\").is_ok() }}\n");
    for (name, path, text) in [
        ("DEMO_ENABLE_\\x58", "README.md", "Set DEMO_ENABLE_X."),
        ("DEMO_ENABLE_LOG-X", "README.md", "Set DEMO_ENABLE_LOG-X."),
        (
            "DEMO_ENABLE_X",
            "README.md",
            "Set DEMO_ENABLE_X to avoid undeclared-flag.",
        ),
        (
            "DEMO_ENABLE_X",
            "data.json",
            r#"{"DEMO_ENABLE_X": "1", "rules": ["undeclared-flag"]}"#,
        ),
        (
            "DEMO_ENABLE_X",
            "options.json",
            r#"{"flag_name": "DEMO_ENABLE_X", "default": true}"#,
        ),
    ] {
        let found = findings_of(&read(name), &[(path, text)]);
        assert_eq!(found, [], "{name} in {path}");
        assert_eq!(
            findings_of(&read(name), &[]).len(),
            1,
            "{name} with no text"
        );
    }
}

#[test]
fn an_imported_macro_of_the_library_reads_a_toggle() {
    for (import, name) in [
        ("std::option_env", "option_env"),
        ("std::option_env as get", "get"),
    ] {
        let source = format!(
            "use {import};\npub fn x() -> bool {{ {name}!(\"DEMO_ENABLE_X\").is_some() }}\n"
        );
        assert_eq!(findings_of(&source, &[]).len(), 1, "{source}");
    }
}

/// The names of the macros and of the function belong to the crate here.
#[test]
fn a_local_macro_or_variable_reads_no_flag() {
    for source in [
        "macro_rules! option_env { ($s:literal) => { Some($s) } }\npub fn x() -> bool { option_env!(\"DEMO_ENABLE_X\").is_some() }\n",
        "macro_rules! cfg { ($($t:tt)*) => { true } }\npub fn x() -> bool { cfg!(feature = \"local\") }\n",
        "use std::env::var;\npub fn x(var: fn(&str) -> Option<()>) -> bool { var(\"DEMO_ENABLE_X\").is_some() }\n",
    ] {
        assert_eq!(findings_of(source, &[]), [], "{source}");
    }
}

#[test]
fn a_guard_is_judged_with_everything_that_can_set_a_feature() {
    let dead = [("dead-flag-guard".to_owned(), "full".to_owned())];
    let condition = r#"all(feature = "full", not(feature = "std"))"#;
    let guard = format!("#[cfg({condition})]\npub fn reach() {{}}\n");
    assert_eq!(findings_of(&guard, &[]), dead);
    let applied = format!("#[cfg_attr(all(), cfg({condition}))]\npub fn reach() {{}}\n");
    assert_eq!(findings_of(&applied, &[]), dead);
    let error = format!("#[cfg({condition})]\ncompile_error ! (\"cannot happen\");\n");
    assert_eq!(findings_of(&error, &[]), []);
    let config = "[build]\nrustflags = ['--cfg', 'feature=\"full\"']\n";
    for (path, text) in [
        (".cargo/config", config),
        (".cargo/config.toml", config),
        ("run.sh", "RUSTFLAGS='--cfg feature=\"full\"' cargo build\n"),
    ] {
        assert_eq!(findings_of(&guard, &[(path, text)]), [], "{path}");
    }
    let helper = "pub fn set() {\n    println!(\"cargo::rustc-cfg=feature=\\\"extra\\\"\");\n}\n";
    let found = findings_of(
        "#[cfg(feature = \"extra\")]\npub fn reach() {}\n",
        &[
            ("build.rs", "mod options;\nfn main() { options::set() }\n"),
            ("options.rs", helper),
        ],
    );
    assert_eq!(found, []);
}

/// A feature and a variable with one name are two flags.
#[test]
fn a_baseline_entry_of_a_feature_does_not_hide_a_variable() {
    let source = "#[cfg(feature = \"DEMO_ENABLE_X\")]\npub fn f() {}\n";
    let dir = project(&[("Cargo.toml", &manifest("")), ("src/lib.rs", source)]);
    assert_eq!(run(dir.path(), &["--save-baseline", "b.json"]).0, 0);
    let read = "pub fn x() -> bool { std::env::var(\"DEMO_ENABLE_X\").is_ok() }\n";
    fs::write(dir.path().join("src/lib.rs"), read).expect("write the source");
    let (code, text) = run(dir.path(), &["--baseline", "b.json", "--fail-on-findings"]);
    assert_eq!(code, 1, "{text}");
}

/// A comment that hides one finding does not give its id to the next one.
#[test]
fn a_baseline_does_not_hide_a_finding_after_a_hidden_one() {
    let first = "#[cfg(feature = \"toggle\")]\npub fn f() {}\n";
    let dir = project(&[("Cargo.toml", &manifest("")), ("src/lib.rs", first)]);
    assert_eq!(run(dir.path(), &["--save-baseline", "b.json"]).0, 0);
    let both = format!(
        "// fallow-ignore-next-line undeclared-flag\n{first}#[cfg(feature = \"toggle\")]\npub fn g() {{}}\n"
    );
    fs::write(dir.path().join("src/lib.rs"), both).expect("write the source");
    let (code, text) = run(dir.path(), &["--baseline", "b.json", "--fail-on-findings"]);
    assert_eq!(code, 1, "{text}");
}

#[test]
fn a_module_file_has_the_condition_of_its_declaration() {
    let module = "#[cfg(not(feature = \"a\"))]\npub fn dead() -> bool { std::env::var(\"DEMO_ENABLE_X\").is_ok() }\n#[cfg(feature = \"a\")]\npub fn live() {}\n";
    let dir = project(&[
        ("Cargo.toml", &manifest("a = []")),
        ("src/lib.rs", "#[cfg(feature = \"a\")]\npub mod x;\n"),
        ("src/x.rs", module),
    ]);
    assert_eq!(
        found(&json(dir.path())),
        [
            ("dead-flag-guard", "a", "src/x.rs", 1),
            ("dead-flag-guard", "DEMO_ENABLE_X", "src/x.rs", 2),
            ("always-on-flag", "a", "src/x.rs", 3),
        ]
    );
}

#[test]
fn a_toggle_is_found_behind_a_path_and_a_variable() {
    for (body, is_toggle) in [
        (
            "std::env::var_os(\"DEMO_MODE\").as_deref() == Some(std::ffi::OsStr::new(\"1\"))",
            true,
        ),
        (
            "std::env::var(\"DEMO_MODE\").as_deref() == Result::Ok(\"1\")",
            true,
        ),
        ("let v = std::env::var(\"DEMO_MODE\"); v.is_ok()", true),
        (
            "let v = std::env::var(\"DEMO_MODE\"); if v.is_ok() { open(v); } true",
            false,
        ),
        (
            "let v = std::env::var(\"DEMO_MODE\"); dbg!(v); v.is_ok()",
            false,
        ),
        (
            "std::env::var(\"DEMO_MODE\").is_ok_and(|s| { let s = s.split('/').next(); s == \"1\" })",
            false,
        ),
        (
            "std::env::var(\"DEMO_MODE\").is_ok_and(|s| { let s = s.trim(); s == \"1\" })",
            true,
        ),
        (
            "let mode = std::env::var(\"DEMO_MODE\"); mode.is_ok() || item().mode",
            true,
        ),
        (
            "let s = std::env::var(\"DEMO_MODE\"); let s = s.is_ok(); s",
            true,
        ),
        (
            "let r#type = std::env::var(\"DEMO_MODE\"); r#type.is_ok()",
            true,
        ),
        (
            "if let Some(_) = std::env::var_os(\"DEMO_MODE\") { return true; } false",
            true,
        ),
        (
            "match std::env::var(\"DEMO_MODE\") { Ok(_) => true, Err(_) => false }",
            true,
        ),
        (
            "match std::env::var(\"DEMO_MODE\").as_deref() { Ok(\"debug\") => true, _ => false }",
            false,
        ),
        (
            "if let Ok(path) = std::env::var(\"DEMO_MODE\") { open(path); } false",
            false,
        ),
    ] {
        let rows = findings_of(&format!("pub fn on() -> bool {{ {body} }}\n"), &[]);
        assert_eq!(!rows.is_empty(), is_toggle, "{body}: {rows:?}");
    }
}

#[test]
fn an_application_file_with_the_kind_of_a_report_declares_a_toggle() {
    let options = r#"{"kind": "flags", "flag_name": "DEMO_ENABLE_X", "default": true}"#;
    let source = "pub fn on() -> bool { std::env::var(\"DEMO_ENABLE_X\").is_ok() }\n";
    assert_eq!(findings_of(source, &[]).len(), 1);
    assert_eq!(findings_of(source, &[("options.json", options)]), []);
}

#[test]
fn a_guard_on_another_type_has_its_own_id() {
    let source = |first: &str, second: &str| {
        format!(
            "pub struct A;\npub struct B;\nimpl A {{\n    {first}\n    pub fn check() {{}}\n}}\nimpl B {{\n    {second}\n    pub fn check() {{}}\n}}\n"
        )
    };
    let guard = "#[cfg(feature = \"toggle\")]";
    let dir = project(&[
        ("Cargo.toml", &manifest("")),
        ("src/lib.rs", &source(guard, "")),
    ]);
    let (code, _) = run(dir.path(), &["--save-baseline", "b.json"]);
    assert_eq!(code, 0);
    fs::write(dir.path().join("src/lib.rs"), source("", guard)).expect("write the file");
    let (code, text) = run(dir.path(), &["--baseline", "b.json", "--fail-on-findings"]);
    assert_eq!(code, 1, "{text}");
}

#[test]
fn a_variable_with_a_dropped_presence_check_is_an_unused_toggle() {
    let source = "pub fn a() {\n    let flag = std::env::var(\"DEMO_MODE\");\n    let _ = flag.is_ok();\n}\n";
    let rows = findings_of(source, &[("README.md", "Set DEMO_MODE.\n")]);
    assert_eq!(rows, [("unused-flag".to_owned(), "DEMO_MODE".to_owned())]);
}

#[test]
fn a_guard_on_another_field_has_its_own_id() {
    let source = |first: &str, second: &str| {
        format!("pub struct S {{\n    {first}\n    pub a: u8,\n    {second}\n    pub b: u8,\n}}\n")
    };
    let guard = "#[cfg(feature = \"toggle\")]";
    let dir = project(&[
        ("Cargo.toml", &manifest("")),
        ("src/lib.rs", &source(guard, "")),
    ]);
    assert_eq!(run(dir.path(), &["--save-baseline", "b.json"]).0, 0);
    fs::write(dir.path().join("src/lib.rs"), source("", guard)).expect("write the file");
    let (code, text) = run(dir.path(), &["--baseline", "b.json", "--fail-on-findings"]);
    assert_eq!(code, 1, "{text}");
}

#[test]
fn a_guard_on_another_import_or_position_has_its_own_id() {
    let guard = "#[cfg(feature = \"toggle\")]";
    for (first, second) in [
        ("pub use std::fs::File;", "pub use std::path::Path;"),
        ("extern crate core;", "extern crate alloc;"),
        ("pub struct Pair(", "pub u8, pub u16);"),
    ] {
        let source = |on_first: bool| {
            if first.ends_with('(') {
                let (a, b) = if on_first { (guard, "") } else { ("", guard) };
                return format!("{first}{a} pub u8, {b} pub u16);\n");
            }
            let (a, b) = if on_first { (guard, "") } else { ("", guard) };
            format!("{a}\n{first}\n{b}\n{second}\n")
        };
        let dir = project(&[("Cargo.toml", &manifest("")), ("src/lib.rs", &source(true))]);
        assert_eq!(run(dir.path(), &["--save-baseline", "b.json"]).0, 0);
        fs::write(dir.path().join("src/lib.rs"), source(false)).expect("write the file");
        let (code, text) = run(dir.path(), &["--baseline", "b.json", "--fail-on-findings"]);
        assert_eq!(code, 1, "{first}: {text}");
    }
}

#[test]
fn each_form_of_a_question_makes_a_toggle() {
    let read = "std::env::var(\"DEMO_MODE\")";
    for (body, expected) in [
        (
            "if let Ok(mode) = READ { mode == \"1\" } else { false }",
            true,
        ),
        (
            "if let Ok(mode) = READ { open(&mode) } else { false }",
            false,
        ),
        ("match READ { Ok(s) => s == \"1\", Err(_) => false }", true),
        (
            "match READ { Ok(s) if s == \"1\" => true, _ => false }",
            true,
        ),
        (
            "match READ { Ok(s) => s == \"1\" || open(&s), Err(_) => false }",
            false,
        ),
        (
            "match READ { Ok(_) => true, Err(error) => fail(error) }",
            true,
        ),
        ("let Ok(s) = READ else { return false; }; s == \"1\"", true),
        ("let Ok(s) = READ else { return false; }; open(&s)", false),
        (
            "let Ok(\"1\") = READ.as_deref() else { return false; }; true",
            true,
        ),
        (
            "let Some(_) = std::env::var_os(\"DEMO_MODE\") else { return false; }; true",
            true,
        ),
        ("std::env::var_os(\"DEMO_MODE\") != None", true),
        ("option_env!(\"DEMO_MODE\") == None", true),
        ("let s = READ.unwrap_or_default(); !s.is_empty()", true),
        (
            "let s = READ.unwrap_or_default(); !s.is_empty() && open(&s)",
            false,
        ),
        (
            "const DEV: &str = \"development\"; if let Ok(DEV) = READ.as_deref() { true } else { false }",
            false,
        ),
        (
            "READ.map_or_else(|e| e.to_string() == \"1\", |s| s.ends_with(\"/bin\"))",
            false,
        ),
        ("READ.map_or_else(|_| false, |s| s == \"1\")", true),
        ("READ.map_or_else(|e| e.to_string() == \"1\", parse)", false),
        // The other builds see the first variable.
        (
            "let mode = READ; #[cfg(feature = \"a\")] let mode = fixed(); mode.is_ok()",
            true,
        ),
        ("let mode = READ; let mode = fixed(); mode.is_ok()", false),
    ] {
        let source = format!(
            "pub fn active() -> bool {{ {} }}\n",
            body.replace("READ", read)
        );
        let mut rows = findings_of(&source, &[("Cargo.toml", &manifest("a = []"))]);
        rows.retain(|(_, flag)| flag.starts_with("DEMO_"));
        assert_eq!(rows.len(), usize::from(expected), "{body}: {rows:?}");
    }
}

#[test]
fn a_dropped_comparison_is_an_unused_toggle() {
    for read in [
        "std::env::var_os(\"DEMO_MODE\") != None",
        "std::env::var(\"DEMO_MODE\").unwrap_or_default().is_empty()",
    ] {
        let source = format!("pub fn a() {{ let _ = {read}; }}\n");
        let rows = findings_of(&source, &[("README.md", "Set DEMO_MODE.\n")]);
        assert_eq!(rows, [("unused-flag".to_owned(), "DEMO_MODE".to_owned())]);
    }
}

fn retirement_workspace() -> TempDir {
    project(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"3\"\n",
        ),
        (
            "core/Cargo.toml",
            "\
[package]
name = \"core\"
version = \"0.1.0\"
edition = \"2024\"
publish = false

[features]
default = [\"fast\"]
fast = []
orphan = []
full = [\"fast\"]
",
        ),
        (
            "core/src/lib.rs",
            r#"#[cfg(feature = "fast")]
pub fn run_fast() {}

#[cfg(all(feature = "full", not(feature = "fast")))]
pub fn impossible() {}

#[cfg(feature = "ghost")]
pub fn unlisted() {}

pub fn env_check() -> bool {
    std::env::var_os("CORE_ENABLE_BETA").is_some()
}
"#,
        ),
        (
            "app/Cargo.toml",
            "\
[package]
name = \"app\"
version = \"0.1.0\"
edition = \"2024\"
publish = false

[dependencies]
core = { path = \"../core\" }
",
        ),
        ("app/src/main.rs", "fn main() { core::run_fast(); }\n"),
    ])
}

#[test]
fn flags_retirement_plan_covers_all_rules_and_backwards_compatibility() {
    let dir = retirement_workspace();

    let baseline_doc = json(dir.path());
    assert!(
        baseline_doc["summary"].get("retirement").is_none(),
        "{baseline_doc:#}"
    );

    let (code, stdout) = run(dir.path(), &["--retirement", "--format", "json"]);
    assert_eq!(code, 0, "{stdout}");
    let doc: Value = serde_json::from_str(&stdout).expect("valid JSON");
    let plan = &doc["summary"]["retirement"];
    assert_eq!(plan["total_candidates"], 5, "{plan:#}");
    assert_eq!(plan["high_confidence"], 4, "{plan:#}");
    assert_eq!(plan["medium_confidence"], 1, "{plan:#}");

    let candidates = plan["candidates"].as_array().expect("candidates");
    let by_name = |name: &str| {
        candidates
            .iter()
            .find(|c| c["flag_name"] == name)
            .unwrap_or_else(|| panic!("missing candidate {name}: {plan:#}"))
    };

    let fast = by_name("fast");
    assert_eq!(fast["flag_kind"], "cargo-feature");
    assert_eq!(fast["package"], "core");
    assert_eq!(fast["reasons"], serde_json::json!(["always-on-flag"]));
    assert_eq!(fast["confidence"], "high");
    assert!(
        fast["sites"]
            .as_array()
            .expect("sites")
            .iter()
            .any(|s| s["role"] == "declaration")
    );
    assert!(
        fast["sites"]
            .as_array()
            .expect("sites")
            .iter()
            .any(|s| s["role"] == "guard")
    );

    assert_eq!(
        by_name("orphan")["reasons"],
        serde_json::json!(["unused-flag"])
    );
    assert_eq!(
        by_name("full")["reasons"],
        serde_json::json!(["dead-flag-guard"])
    );
    assert_eq!(
        by_name("ghost")["reasons"],
        serde_json::json!(["undeclared-flag"])
    );

    let env_flag = by_name("CORE_ENABLE_BETA");
    assert_eq!(env_flag["flag_kind"], "env-var");
    assert!(env_flag.get("package").is_none());
    assert_eq!(env_flag["reasons"], serde_json::json!(["undeclared-flag"]));
    assert_eq!(env_flag["confidence"], "medium");
    assert_eq!(env_flag["sites"][0]["role"], "read");
}

#[test]
fn flags_retirement_renders_human_compact_markdown_and_summary() {
    let dir = retirement_workspace();

    let (code, human) = run(dir.path(), &["--retirement", "--format", "human"]);
    assert_eq!(code, 0, "{human}");
    assert!(human.contains("Retirement plan: 5 candidates"), "{human}");
    assert!(human.contains("CORE_ENABLE_BETA"), "{human}");

    let (code, compact) = run(dir.path(), &["--retirement", "--format", "compact"]);
    assert_eq!(code, 0, "{compact}");
    assert!(
        compact.contains("flag-retire:high:cargo-feature:"),
        "{compact}"
    );
    assert!(compact.contains("flag-retire:medium:env-var:"), "{compact}");

    let (code, md) = run(dir.path(), &["--retirement", "--format", "markdown"]);
    assert_eq!(code, 0, "{md}");
    assert!(md.contains("### Retirement plan (5 candidates)"), "{md}");

    let (code, summary_json) = run(
        dir.path(),
        &["--retirement", "--summary", "--format", "json"],
    );
    assert_eq!(code, 0, "{summary_json}");
    let sum: Value = serde_json::from_str(&summary_json).expect("summary JSON");
    assert_eq!(sum["profile"], "summary");
    assert_eq!(sum["summary"]["retirement"]["total_candidates"], 5);
    assert!(sum["summary"]["retirement"].get("candidates").is_none());

    let (code, summary_human) = run(
        dir.path(),
        &["--retirement", "--summary", "--format", "human"],
    );
    assert_eq!(code, 0, "{summary_human}");
    assert!(
        summary_human.contains("Retirement candidates: 5"),
        "{summary_human}"
    );
}

#[test]
fn redundant_nested_guard_on_live_optional_feature_does_not_recommend_deleting_feature() {
    let dir = project(&[
        ("Cargo.toml", &manifest("opt = []")),
        (
            "src/lib.rs",
            r#"#[cfg(not(feature = "opt"))]
pub mod fallback {
    #[cfg(not(feature = "opt"))]
    pub fn redundant() {}
}
"#,
        ),
    ]);

    let (code, stdout) = run(dir.path(), &["--retirement", "--format", "json"]);
    assert_eq!(code, 0, "{stdout}");
    let doc: Value = serde_json::from_str(&stdout).expect("valid JSON");
    let candidates = doc["summary"]["retirement"]["candidates"]
        .as_array()
        .expect("candidates");
    let opt = candidates
        .iter()
        .find(|c| c["flag_name"] == "opt")
        .unwrap_or_else(|| panic!("missing opt candidate: {doc:#}"));

    assert_eq!(opt["reasons"], serde_json::json!(["always-on-flag"]));
    let action = opt["recommended_action"]
        .as_str()
        .expect("recommended_action");
    assert!(
        !action.contains("Cargo.toml") && !action.contains("delete the feature"),
        "must not recommend deleting a live optional feature: {action}"
    );
    assert!(
        action.contains("redundant"),
        "should recommend removing redundant guard: {action}"
    );

    let sites = opt["sites"].as_array().expect("sites");
    let redundant_site = sites
        .iter()
        .find(|s| s["line"] == 3 && s["role"] == "guard")
        .expect("redundant inner guard site");
    assert_eq!(
        redundant_site["rules"],
        serde_json::json!(["always-on-flag"])
    );
    let outer_site = sites
        .iter()
        .find(|s| s["line"] == 1 && s["role"] == "guard")
        .expect("outer live guard site");
    assert!(
        outer_site.get("rules").is_none(),
        "live outer guard should not carry finding rules: {outer_site:#}"
    );
}
