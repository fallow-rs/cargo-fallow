//! Black-box tests of the `deps` command.
//!
//! Each test writes a small workspace to a temporary directory. Each
//! dependency is a path dependency, so `cargo metadata` needs no network. A
//! finding is `rule package section key`, for example
//! `unused-dependency app dependencies serde`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// The dependency crates that the tests can use. Each one is a workspace
/// member with an empty library, except where the test adds files.
const LIBS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
];

/// Writes a workspace with the member `app` and the libraries in [`LIBS`].
/// `app_deps` is the text after the `[package]` table of `app/Cargo.toml`.
fn workspace(app_deps: &str, files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let mut members = vec!["\"app\"".to_owned()];
    members.extend(LIBS.iter().map(|lib| format!("\"libs/{lib}\"")));
    write(
        dir.path(),
        "Cargo.toml",
        &format!(
            "[workspace]\nmembers = [{}]\nresolver = \"3\"\n",
            members.join(", ")
        ),
    );
    write(
        dir.path(),
        "app/Cargo.toml",
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n{app_deps}"
        ),
    );
    for lib in LIBS {
        write(
            dir.path(),
            &format!("libs/{lib}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{lib}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n"
            ),
        );
        write(
            dir.path(),
            &format!("libs/{lib}/src/lib.rs"),
            "pub fn f() {}\n#[macro_export]\nmacro_rules! m { () => {} }\n",
        );
    }
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    if !dir.path().join("app/src/lib.rs").exists() && !dir.path().join("app/src/main.rs").exists() {
        write(dir.path(), "app/src/lib.rs", "");
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn path_dep(name: &str) -> String {
    format!("{name} = {{ path = \"../libs/{name}\" }}\n")
}

/// Writes the path crate `name`. `tables` is the text after its `[package]`
/// table.
fn add_lib(dir: &TempDir, name: &str, tables: &str, code: &str) {
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n{tables}"
    );
    write(dir.path(), &format!("libs/{name}/Cargo.toml"), &manifest);
    write(dir.path(), &format!("libs/{name}/src/lib.rs"), code);
}

/// Runs `dead-code --only-rules deps --format json` and returns the exit code
/// and the `deps` section (or the top-level document for trace/error output).
fn run(dir: &TempDir, extra: &[&str]) -> (i32, Value) {
    let mut cmd = Command::cargo_bin("cargo-fallow").expect("the binary exists");
    cmd.current_dir(dir.path()).arg("dead-code");
    if !extra.contains(&"--trace-dependency") {
        cmd.args(["--only-rules", "deps"]);
    }
    let output = cmd
        .args(["--format", "json", "--quiet", "--offline"])
        .args(extra)
        .output()
        .expect("run the binary");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout is JSON ({err}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let value = if report.get("sections").and_then(|s| s.get("deps")).is_some() {
        report["sections"]["deps"].clone()
    } else {
        report
    };
    (output.status.code().unwrap_or(-1), value)
}

/// The findings as `rule package section key`.
fn findings(report: &Value) -> BTreeSet<String> {
    report["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .map(|finding| {
            format!(
                "{} {} {} {}",
                finding["rule"].as_str().unwrap_or("?"),
                finding["package"].as_str().unwrap_or("?"),
                finding["section"].as_str().unwrap_or("?"),
                finding["dependency"].as_str().unwrap_or("?"),
            )
        })
        .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn unused_normal_dependency_is_reported_and_used_ones_are_not() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta")
    );
    let dir = workspace(
        &deps,
        &[(
            "app/src/lib.rs",
            "use alpha::f;\npub fn g() { f(); beta::m!(); }\npub fn h() -> ::gamma::Unknown { todo!() }\n",
        )],
    );
    let (code, report) = run(&dir, &["--report-only"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies delta"])
    );
    let finding = &report["findings"][0];
    assert_eq!(finding["manifest_path"], "app/Cargo.toml");
    assert_eq!(finding["line"], 11);
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["actions"][0]["type"], "remove-dependency");
    assert_eq!(finding["actions"][0]["auto_fixable"], true);
    assert_eq!(report["total_issues"], 1);
}

#[test]
fn fail_on_issues_enforces_the_gate() {
    let dir = workspace(&format!("[dependencies]\n{}", path_dep("alpha")), &[]);
    let (code, report) = run(&dir, &[]);
    assert_eq!(code, 1, "{report}");
    let gate = &report["gate_outcomes"]["error-severity-findings"];
    assert_eq!(gate["status"], "fail");
    assert_eq!(gate["enforced"], true);
    assert_eq!(gate["observed"], 1.0);
}

#[test]
fn renamed_dependency_is_found_by_its_new_name() {
    let deps = "[dependencies]\n\
                renamed = { package = \"alpha\", path = \"../libs/alpha\" }\n\
                other = { package = \"beta\", path = \"../libs/beta\" }\n";
    let dir = workspace(deps, &[("app/src/lib.rs", "pub use renamed::f;\n")]);
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies other"])
    );
    assert_eq!(report["findings"][0]["package_name"], "beta");
}

#[test]
fn library_name_that_differs_from_the_package_name_is_used() {
    let dir = workspace(
        &format!("[dependencies]\n{}", path_dep("alpha")),
        &[
            (
                "libs/alpha/Cargo.toml",
                "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n\n[lib]\nname = \"alpha_core\"\n",
            ),
            ("app/src/lib.rs", "pub use alpha_core::f;\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

#[test]
fn dependency_that_only_tests_use_moves_to_dev_dependencies() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "pub fn g() { delta::f(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { alpha::f(); }\n}\n",
            ),
            ("app/tests/it.rs", "#[test]\nfn t() { beta::f(); }\n"),
            ("app/examples/demo.rs", "fn main() { gamma::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "misplaced-dependency app dependencies alpha",
            "misplaced-dependency app dependencies beta",
            "misplaced-dependency app dependencies gamma",
        ])
    );
    let beta = report["findings"]
        .as_array()
        .and_then(|all| all.iter().find(|f| f["dependency"] == "beta"))
        .expect("the beta finding");
    assert_eq!(beta["used_by"], serde_json::json!(["test"]));
    assert_eq!(beta["actions"][0]["type"], "move-to-dev-dependencies");
}

/// Only `#[bench]` and `#[test::bench]` are the built-in bench attribute. An
/// attribute macro of a crate with the name `bench` can stay in production
/// code, so the dependency of that crate stays in `[dependencies]`.
#[test]
fn bench_attribute_macro_of_a_crate_is_production_code() {
    let deps = format!(
        "[dependencies]\n{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma")
    );
    let dir = workspace(
        &deps,
        &[(
            "app/src/main.rs",
            "#[alpha::bench]\nfn work() {}\n#[bench]\nfn b() { beta::f(); }\n\
             #[test::bench]\nfn c() { gamma::f(); }\nfn main() { work(); }\n",
        )],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "misplaced-dependency app dependencies beta",
            "misplaced-dependency app dependencies gamma",
        ])
    );
}

#[test]
fn misplaced_dependency_that_dev_already_has_is_removed_not_moved() {
    let deps = format!(
        "[dependencies]\n{}\n[dev-dependencies]\n{}",
        path_dep("alpha"),
        path_dep("alpha")
    );
    let dir = workspace(
        &deps,
        &[("app/tests/it.rs", "#[test]\nfn t() { alpha::f(); }\n")],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["misplaced-dependency app dependencies alpha"])
    );
    let action = &report["findings"][0]["actions"][0];
    assert_eq!(action["type"], "remove-dependency");
    assert_eq!(
        action["description"],
        "Remove `alpha` from [dependencies]. [dev-dependencies] has it already."
    );
}

#[test]
fn test_module_in_its_own_file_counts_as_test_code() {
    let deps = format!("[dependencies]\n{}", path_dep("alpha"));
    let dir = workspace(
        &deps,
        &[
            ("app/src/lib.rs", "#[cfg(test)]\nmod tests;\n"),
            ("app/src/tests.rs", "#[test]\nfn t() { alpha::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["misplaced-dependency app dependencies alpha"])
    );
}

#[test]
fn dev_and_build_dependencies_have_their_own_results() {
    let deps = format!(
        "[dev-dependencies]\n{}{}\n[build-dependencies]\n{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta")
    );
    let dir = workspace(
        &deps,
        &[
            ("app/tests/it.rs", "#[test]\nfn t() { alpha::f(); }\n"),
            ("app/build.rs", "fn main() { gamma::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "unused-build-dependency app build-dependencies delta",
            "unused-dev-dependency app dev-dependencies beta",
        ])
    );
}

#[test]
fn build_script_use_does_not_count_for_a_normal_dependency() {
    let deps = format!(
        "[dependencies]\n{}\n[build-dependencies]\n{}",
        path_dep("alpha"),
        path_dep("alpha")
    );
    let dir = workspace(&deps, &[("app/build.rs", "fn main() { alpha::f(); }\n")]);
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies alpha"])
    );
}

#[test]
fn names_in_macro_tokens_attributes_and_doctests_count() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta"),
        path_dep("epsilon"),
    );
    let dir = workspace(
        &deps,
        &[(
            "app/src/lib.rs",
            "macro_rules! call { () => { ::alpha::f() }; }\n\
             pub fn g() { call!(); println!(\"{:?}\", beta::f()); }\n\
             #[gamma::attr]\npub fn h() {}\n\
             #[derive(Debug)]\n#[serde(with = \"delta\")]\npub struct S;\n\
             /// ```\n/// epsilon::f();\n/// ```\npub fn k() {}\n",
        )],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["misplaced-dependency app dependencies epsilon"])
    );
}

#[test]
fn derive_crate_gives_credit_to_its_runtime_crate() {
    let deps = format!(
        "[dev-dependencies]\nalpha_derive = {{ path = \"../libs/alpha_derive\" }}\n{}{}",
        path_dep("alpha"),
        path_dep("beta")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/tests/it.rs",
                "use alpha_derive::Thing;\n#[derive(Thing)]\nstruct S;\n",
            ),
            (
                "libs/alpha_derive/Cargo.toml",
                "[package]\nname = \"alpha_derive\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n",
            ),
            ("libs/alpha_derive/src/lib.rs", "pub fn f() {}\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dev-dependency app dev-dependencies beta"])
    );
}

/// `helper` has a macro whose output names `alpha` and `delta_derive`, and `gamma`
/// re-exports it. The tokens in a test of `helper` name `beta`, and they are no
/// output of the macro.
#[test]
fn the_output_of_a_workspace_proc_macro_is_code_of_the_caller() {
    let macros = "use proc_macro::TokenStream;\n#[proc_macro]\npub fn show(_: TokenStream) -> TokenStream {\n    \
                  quote::quote! { #[derive(delta_derive::Thing)] pub struct S; pub fn shown() { alpha::f(); } }.into()\n}\n\
                  #[test]\nfn t() { quote::quote! { beta::f(); }; }\n";
    let test_only = "#[cfg(test)]\nmod tests { helper::show!(); }\n";
    let cases: [(&str, &[&str]); 4] = [
        ("helper::show!();\n", &["unused beta", "unused gamma"]),
        ("gamma::show!();\n", &["unused beta", "unused helper"]),
        (
            test_only,
            &[
                "misplaced alpha",
                "misplaced delta",
                "misplaced delta_derive",
                "misplaced helper",
                "unused beta",
                "unused gamma",
            ],
        ),
        (
            "",
            &[
                "unused alpha",
                "unused beta",
                "unused delta",
                "unused delta_derive",
                "unused gamma",
                "unused helper",
            ],
        ),
    ];
    let names = ["alpha", "beta", "delta", "delta_derive", "gamma", "helper"];
    let deps = format!("[dependencies]\n{}", names.map(path_dep).concat());
    for (code, rows) in cases {
        let dir = workspace(&deps, &[("app/src/lib.rs", code)]);
        add_lib(&dir, "delta_derive", "", "pub fn f() {}\n");
        add_lib(&dir, "helper", "[lib]\nproc-macro = true\n", macros);
        let helper = "[dependencies]\nhelper = { path = \"../helper\" }\n";
        add_lib(&dir, "gamma", helper, "pub use helper::show;\n");
        let (_, report) = run(&dir, &[]);
        let row = |row: &&str| row.replace(' ', "-dependency app dependencies ");
        let expected: BTreeSet<String> = rows.iter().map(row).collect();
        assert_eq!(findings(&report), expected, "{code}");
        for dep in ["alpha", "delta"] {
            let (_, trace) = run(&dir, &["--trace-dependency", dep]);
            assert_eq!(
                trace["is_used"],
                !rows.contains(&format!("unused {dep}").as_str()),
                "{dep}: {trace}"
            );
        }
    }
}

/// `beta` exports a macro that names `alpha` with no `$crate`. The last case uses
/// `beta` and calls no macro. `delta` calls its own macro with the same name, and it
/// does not depend on `beta`.
#[test]
fn a_crate_that_an_exported_macro_names_is_used_by_the_caller() {
    let library = "pub fn f() {}\n#[macro_export]\nmacro_rules! call { () => { alpha::f() }; }\n\
                   #[macro_export]\nmacro_rules! outer { () => { $crate::call!() }; }\n\
                   pub use outer as renamed;\n";
    let test_only = "#[test]\nfn t() { beta::call!(); }\n";
    let cases: [(&str, &[&str]); 6] = [
        ("pub fn g() { beta::call!(); }\n", &["unused gamma"]),
        ("pub fn g() { beta::renamed!(); }\n", &["unused gamma"]),
        (
            "use beta::renamed as again;\npub fn g() { again!(); }\n",
            &["unused gamma"],
        ),
        (
            "pub fn g() { assert_eq!(beta::outer!(), ()); }\n",
            &["unused gamma"],
        ),
        (
            test_only,
            &["misplaced alpha", "misplaced beta", "unused gamma"],
        ),
        (
            "pub fn g() { beta::f(); }\n",
            &["unused alpha", "unused gamma"],
        ),
    ];
    let deps = format!(
        "[dependencies]\n{}",
        ["alpha", "beta", "gamma"].map(path_dep).concat()
    );
    for (code, rows) in cases {
        let dir = workspace(
            &deps,
            &[("app/src/lib.rs", code), ("libs/beta/src/lib.rs", library)],
        );
        let alpha = "[dependencies]\nalpha = { path = \"../alpha\" }\n";
        add_lib(
            &dir,
            "delta",
            alpha,
            "macro_rules! call { () => {}; }\ncall!();\n",
        );
        let (_, report) = run(&dir, &[]);
        let row = |row: &&str| row.replace(' ', "-dependency app dependencies ");
        let mut expected: BTreeSet<String> = rows.iter().map(row).collect();
        expected.insert("unused-dependency delta dependencies alpha".to_owned());
        assert_eq!(findings(&report), expected, "{code}");
        let (_, trace) = run(&dir, &["--trace-dependency", "alpha"]);
        assert_eq!(trace["is_used"], !rows.contains(&"unused alpha"), "{trace}");
    }
}

/// `beta` is the workspace-hack package. Its own entries and the entries that name
/// it have no use in code. Without the configuration, each one is a finding.
#[test]
fn the_workspace_hack_of_hakari_is_in_use() {
    let app = format!("[dependencies]\n{}{}", path_dep("beta"), path_dep("gamma"));
    let hack = "[lib]\nname = \"hack\"\n[dependencies]\nalpha = { path = \"../alpha\" }\n\
                [build-dependencies]\ndelta = { path = \"../delta\" }\n";
    let row = |row: &str| format!("unused-{row}");
    let gamma = row("dependency app dependencies gamma");
    let without = [
        gamma.clone(),
        row("dependency app dependencies beta"),
        row("dependency beta dependencies alpha"),
        row("build-dependency beta build-dependencies delta"),
    ];
    let config = "hakari-package = \"beta\"\nresolver = \"2\"\n";
    let cases = [(None, without.to_vec()), (Some(config), vec![gamma])];
    for (config, rows) in cases {
        let dir = workspace(&app, &[]);
        add_lib(&dir, "beta", hack, "// This is a stub.\n");
        if let Some(config) = config {
            write(dir.path(), ".config/hakari.toml", config);
        }
        let (_, report) = run(&dir, &[]);
        assert_eq!(findings(&report), rows.into_iter().collect(), "{config:?}");
    }
}

#[test]
fn extern_crate_and_global_allocator_count() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let dir = workspace(
        &deps,
        &[(
            "app/src/lib.rs",
            "extern crate alpha as _;\n#[global_allocator]\nstatic A: beta::Alloc = beta::Alloc;\n",
        )],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

#[test]
fn compile_test_harness_gives_credit_to_each_dev_dependency() {
    let deps = format!(
        "[dev-dependencies]\ntrybuild = {{ path = \"../libs/trybuild\" }}\n{}",
        path_dep("alpha")
    );
    let dir = workspace(
        &deps,
        &[
            ("app/tests/ui.rs", "#[test]\nfn ui() { trybuild::f(); }\n"),
            ("app/tests/ui/pass.rs", "fn main() { alpha::f(); }\n"),
            (
                "libs/trybuild/Cargo.toml",
                "[package]\nname = \"trybuild\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n",
            ),
            ("libs/trybuild/src/lib.rs", "pub fn f() {}\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

/// A harness builds a file that no target declares. `ui_test` builds it with
/// `[dependencies]` only, so there an entry that a unit test uses must stay too.
#[test]
fn a_compile_test_gives_credit_to_a_normal_dependency() {
    let unit = "#[test]\nfn t() { alpha::f(); }\n";
    let cases: [(&str, &str, &[&str]); 3] = [
        ("trybuild", "", &["unused beta"]),
        ("trybuild", unit, &["misplaced alpha", "unused beta"]),
        ("ui_test", unit, &["unused beta"]),
    ];
    for (harness, code, rows) in cases {
        let deps = format!(
            "[dependencies]\n{}{}\n[dev-dependencies]\n{}",
            path_dep("alpha"),
            path_dep("beta"),
            path_dep(harness)
        );
        let ui = format!("#[test]\nfn ui() {{ {harness}::f(); }}\n");
        let files = [
            ("app/src/lib.rs", code),
            ("app/tests/ui.rs", ui.as_str()),
            ("app/tests/ui/pass.rs", "fn main() { alpha::f(); }\n"),
        ];
        let dir = workspace(&deps, &files);
        add_lib(&dir, harness, "", "pub fn f() {}\n");
        let (_, report) = run(&dir, &[]);
        let row = |row: &&str| row.replace(' ', "-dependency app dependencies ");
        let expected: BTreeSet<String> = rows.iter().map(row).collect();
        assert_eq!(findings(&report), expected, "{harness}: {code}");
    }
}

#[test]
fn platform_dependency_used_in_cfg_code_counts() {
    let deps = format!(
        "[target.'cfg(windows)'.dependencies]\n{}{}",
        path_dep("alpha"),
        path_dep("beta")
    );
    let dir = workspace(
        &deps,
        &[(
            "app/src/lib.rs",
            "#[cfg(windows)]\npub fn g() { alpha::f(); }\n",
        )],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies beta"])
    );
    assert_eq!(report["findings"][0]["platform"], "cfg(windows)");
    assert_eq!(report["findings"][0]["line"], 9);
}

#[test]
fn optional_and_feature_only_dependencies_are_warnings() {
    let deps = format!(
        "[features]\nextra = [\"dep:alpha\"]\nunify = [\"beta/std\"]\n\n[dependencies]\n\
         alpha = {{ path = \"../libs/alpha\", optional = true }}\n{}",
        path_dep("beta")
    );
    let dir = workspace(
        &deps,
        &[(
            "libs/beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             publish = false\n\n[features]\nstd = []\n",
        )],
    );
    let (code, report) = run(&dir, &[]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        findings(&report),
        set(&[
            "feature-only-dependency app dependencies beta",
            "unused-optional-dependency app dependencies alpha",
        ])
    );
    assert!(
        report["findings"]
            .as_array()
            .expect("an array")
            .iter()
            .all(|finding| {
                finding["severity"] == "warn" && finding["actions"][0]["auto_fixable"] == false
            })
    );
    let sarif = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args([
            "dead-code",
            "--only-rules",
            "deps",
            "--quiet",
            "--offline",
            "--format",
            "sarif",
        ])
        .output()
        .expect("run the binary");
    let log: Value = serde_json::from_slice(&sarif.stdout).expect("SARIF is JSON");
    let results = log["runs"][0]["results"].as_array().expect("the results");
    assert_eq!(results.len(), 2, "{log:#}");
    assert!(
        results.iter().all(|result| result["level"] == "warning"),
        "{log:#}"
    );
}

/// Without the entry, the feature value `alpha/std` is an error.
#[test]
fn a_dev_dependency_that_a_feature_configures_is_a_warning() {
    let deps = format!(
        "[features]\nfast-tests = [\"alpha/std\"]\n\n[dev-dependencies]\n{}{}",
        path_dep("alpha"),
        path_dep("beta")
    );
    let dir = workspace(&deps, &[]);
    add_lib(&dir, "alpha", "[features]\nstd = []\n", "");
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "feature-only-dependency app dev-dependencies alpha",
            "unused-dev-dependency app dev-dependencies beta",
        ])
    );
}

#[test]
fn dependency_with_a_links_key_is_not_reported() {
    let deps = format!("[dependencies]\n{}", path_dep("alpha"));
    let dir = workspace(
        &deps,
        &[
            (
                "libs/alpha/Cargo.toml",
                "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\nlinks = \"alpha\"\n",
            ),
            ("libs/alpha/build.rs", "fn main() {}\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

#[test]
fn include_macro_gives_credit_to_each_dependency() {
    let deps = format!("[dependencies]\n{}", path_dep("alpha"));
    let dir = workspace(
        &deps,
        &[(
            "app/src/lib.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n",
        )],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

#[test]
fn generated_include_gives_credit_to_the_names_of_the_build_script() {
    let deps = format!(
        "[dependencies]\n{}{}{}\n[build-dependencies]\n\
         gamma-build = {{ path = \"../libs/gamma-build\" }}\n",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n",
            ),
            (
                "app/build.rs",
                "fn main() {\n    gamma_build::f();\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                 std::fs::write(format!(\"{out}/gen.rs\"), \"pub fn g() { alpha::f(); }\").unwrap();\n}\n",
            ),
            (
                "libs/gamma-build/Cargo.toml",
                "[package]\nname = \"gamma-build\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n",
            ),
            ("libs/gamma-build/src/lib.rs", "pub fn f() {}\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies beta"])
    );
}

/// The build script does not name the crates that the generated code uses.
#[test]
fn generated_code_uses_the_runtime_crates_of_its_generator() {
    let runtimes = ["tonic-prost", "tonic", "prost", "prost-types"];
    let deps = format!(
        "[build-dependencies]\n{}\n[dependencies]\n{}{}",
        path_dep("tonic-prost-build"),
        runtimes.map(path_dep).concat(),
        path_dep("alpha")
    );
    let code = "include!(concat!(env!(\"OUT_DIR\"), \"/part.rs\"));\n";
    let build = "fn main() { tonic_prost_build::f(); }\n";
    let dir = workspace(&deps, &[("app/src/lib.rs", code), ("app/build.rs", build)]);
    for name in runtimes.iter().chain(&["tonic-prost-build"]) {
        add_lib(&dir, name, "", "pub fn f() {}\n");
    }
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies alpha"])
    );
}

/// The code of the file is in the package with the call, also when a macro has
/// the `include!`. A definition without a call includes no file.
#[test]
fn an_include_in_a_macro_counts_at_the_call() {
    let library = "#[macro_export]\nmacro_rules! generated {\n    ($name:literal) => { \
                   include!(concat!(env!(\"OUT_DIR\"), \"/\", $name)); };\n}\n";
    let build = "fn main() { std::fs::write(\"part.rs\", \"fn f() { alpha::f(); }\").unwrap(); }\n";
    let define = "macro_rules! code { ($file:literal) => { include!($file); }; }\n";
    let local = format!("{define}code!(\"part.rs\");\n");
    let nested =
        format!("{define}macro_rules! pb {{ () => {{ code!(\"part.rs\"); }}; }}\npb!();\n");
    // The code, the build script and the dependencies with a finding.
    let cases: [(&str, Option<&str>, &[&str]); 5] = [
        (
            "mod part { beta::generated!(\"part.rs\"); }\n",
            Some(build),
            &["gamma"],
        ),
        (
            "tonic::include_proto!(\"part\");\n",
            Some(build),
            &["beta", "gamma"],
        ),
        (&local, None, &[]),
        (&nested, None, &[]),
        (define, None, &["alpha", "beta", "gamma"]),
    ];
    let deps = format!(
        "[dependencies]\n{}",
        ["alpha", "beta", "gamma"].map(path_dep).concat()
    );
    for (code, script, unused) in cases {
        let mut files = vec![("app/src/lib.rs", code), ("libs/beta/src/lib.rs", library)];
        files.extend(script.map(|text| ("app/build.rs", text)));
        let dir = workspace(&deps, &files);
        let (_, report) = run(&dir, &[]);
        let row = |name: &&str| format!("unused-dependency app dependencies {name}");
        let expected: BTreeSet<String> = unused.iter().map(row).collect();
        assert_eq!(findings(&report), expected, "{code}");
        let (_, trace) = run(&dir, &["--trace-dependency", "alpha"]);
        assert_eq!(trace["is_used"], !unused.contains(&"alpha"), "{trace}");
    }
}

#[test]
fn ignore_lists_hide_findings_and_a_stale_entry_is_reported() {
    let deps = format!(
        "[package.metadata.fallow.deps]\nignored = [\"alpha\", \"beta\"]\n\n\
         [package.metadata.cargo-shear]\nignored = [\"gamma\"]\n\n[dependencies]\n{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma")
    );
    let dir = workspace(&deps, &[("app/src/lib.rs", "pub use beta::f;\n")]);
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["redundant-ignore app package.metadata.fallow.deps beta"])
    );
}

#[test]
fn cargo_machete_lists_hide_findings_and_are_not_reported_as_stale() {
    let deps = format!(
        "[package.metadata.cargo-machete]\nignored = [\"alpha\", \"delta\"]\n\n[dependencies]\n{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma")
    );
    let dir = workspace(&deps, &[("app/src/lib.rs", "")]);
    let root = dir.path().join("Cargo.toml");
    let mut text = fs::read_to_string(&root).expect("read the root manifest");
    text.push_str("\n[workspace.metadata.cargo-machete]\nignored = [\"beta\"]\n");
    fs::write(&root, text).expect("write the root manifest");
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies gamma"])
    );
}

#[test]
fn workspace_dependencies_inherit_and_unused_entries_are_reported() {
    let dir = workspace(
        "[dependencies]\nalpha = { workspace = true }\nbeta.workspace = true\n",
        &[("app/src/lib.rs", "pub use alpha::f;\n")],
    );
    let root = dir.path().join("Cargo.toml");
    let mut text = fs::read_to_string(&root).expect("read the root manifest");
    text.push_str(
        "\n[workspace.dependencies]\nalpha = { path = \"libs/alpha\" }\n\
         beta = { path = \"libs/beta\" }\ngamma = { path = \"libs/gamma\" }\n",
    );
    fs::write(&root, text).expect("write the root manifest");
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "unused-dependency app dependencies beta",
            "unused-workspace-dependency ? workspace.dependencies beta",
            "unused-workspace-dependency ? workspace.dependencies gamma",
        ])
    );
    let beta = report["findings"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|f| f["dependency"] == "beta" && f["package"] == "app")
        })
        .expect("the beta finding");
    assert_eq!(beta["line"], 9);
}

#[test]
fn workspace_entry_that_members_declare_without_inheritance_is_unused() {
    let dir = workspace(
        &format!(
            "[dependencies]\n{}[dev-dependencies.beta]\nworkspace = true\n",
            path_dep("alpha")
        ),
        &[("app/src/lib.rs", "pub use alpha::f;\n")],
    );
    let root = dir.path().join("Cargo.toml");
    let mut text = fs::read_to_string(&root).expect("read the root manifest");
    text.push_str(
        "\n[workspace.dependencies]\nalpha = { path = \"libs/alpha\" }\n\
         beta = { path = \"libs/beta\" }\n",
    );
    fs::write(&root, text).expect("write the root manifest");
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "unused-dev-dependency app dev-dependencies beta",
            "unused-workspace-dependency ? workspace.dependencies alpha",
            "unused-workspace-dependency ? workspace.dependencies beta",
        ])
    );
}

#[test]
fn derive_inside_cfg_attr_counts() {
    let deps = "[dependencies]\nalpha = { path = \"../libs/alpha\", optional = true }\n";
    let dir = workspace(
        deps,
        &[(
            "app/src/lib.rs",
            "#[cfg_attr(feature = \"alpha\", derive(alpha::Thing))]\npub struct S;\n",
        )],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

#[test]
fn optional_dependency_with_a_links_key_is_a_warning() {
    let deps = "[dependencies]\nalpha = { path = \"../libs/alpha\", optional = true }\n";
    let dir = workspace(
        deps,
        &[
            (
                "libs/alpha/Cargo.toml",
                "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\nlinks = \"alpha\"\n",
            ),
            ("libs/alpha/build.rs", "fn main() {}\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-optional-dependency app dependencies alpha"])
    );
}

#[test]
fn file_that_does_not_parse_skips_its_package() {
    let deps = format!("[dependencies]\n{}", path_dep("alpha"));
    let dir = workspace(&deps, &[("app/src/lib.rs", &"(".repeat(20_000))]);
    let root = dir.path().join("Cargo.toml");
    let mut text = fs::read_to_string(&root).expect("read the root manifest");
    text.push_str("\n[workspace.metadata.fallow.deps]\nignored = [\"alpha\"]\n");
    fs::write(&root, text).expect("write the root manifest");
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
    assert_eq!(report["skipped"][0]["package"], "app");
}

/// The package that declares the file is skipped, not the package whose folder
/// holds the file.
#[test]
fn an_unread_file_skips_the_package_that_declares_it() {
    let text = "(".repeat(20_000);
    for path in ["shared/deep.rs", "libs/beta/src/deep.rs"] {
        let declaration = format!("#[path = \"../../{path}\"]\nmod deep;\n");
        let dir = workspace(
            &format!("[dependencies]\n{}", path_dep("alpha")),
            &[("app/src/lib.rs", &declaration), (path, &text)],
        );
        let (_, report) = run(&dir, &[]);
        assert_eq!(findings(&report), set(&[]), "{path}");
        let skipped = report["skipped"].as_array().expect("skipped is an array");
        assert_eq!(skipped.len(), 1, "{path}: {skipped:?}");
        assert_eq!(skipped[0]["package"], "app", "{path}");
    }
}

/// A module file of an `include!` file is part of the package too.
#[test]
fn an_unread_module_of_an_included_file_skips_the_package() {
    let dir = workspace(
        &format!("[dependencies]\n{}", path_dep("alpha")),
        &[
            ("app/src/lib.rs", "include!(\"part/list.rs\");\n"),
            ("app/src/part/list.rs", "mod deep;\n"),
            ("app/src/part/deep.rs", &"(".repeat(20_000)),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
    assert_eq!(report["skipped"][0]["package"], "app");
}

#[test]
fn human_and_sarif_forms_name_the_finding() {
    let dir = workspace(&format!("[dependencies]\n{}", path_dep("alpha")), &[]);
    let human = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args(["dead-code", "--only-rules", "deps", "--quiet", "--offline"])
        .output()
        .expect("run the binary");
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("app/Cargo.toml\n    :8 alpha"), "{text}");
    let sarif = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args([
            "dead-code",
            "--only-rules",
            "deps",
            "--quiet",
            "--offline",
            "--format",
            "sarif",
        ])
        .output()
        .expect("run the binary");
    let log: Value = serde_json::from_slice(&sarif.stdout).expect("SARIF is JSON");
    let result = &log["runs"][0]["results"][0];
    assert_eq!(result["ruleId"], "unused-dependency");
    // An error finding is a SARIF error, also when the gate is not enforced.
    assert_eq!(result["level"], "error");
    assert_eq!(
        result["locations"][0]["physicalLocation"]["region"]["startLine"],
        8
    );
}

#[test]
fn json_output_is_stable_between_runs() {
    let deps = format!(
        "[dependencies]\n{}{}{}",
        path_dep("gamma"),
        path_dep("alpha"),
        path_dep("beta")
    );
    let dir = workspace(&deps, &[]);
    let (_, first) = run(&dir, &[]);
    let (_, second) = run(&dir, &[]);
    assert_eq!(first, second);
    let keys: Vec<&str> = first["findings"]
        .as_array()
        .expect("an array")
        .iter()
        .filter_map(|finding| finding["dependency"].as_str())
        .collect();
    assert_eq!(keys, ["gamma", "alpha", "beta"]);
}

#[test]
fn local_include_gives_credit_to_the_names_of_the_included_file() {
    let deps = format!(
        "[dependencies]\n{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma")
    );
    let dir = workspace(
        &deps,
        &[
            ("app/src/lib.rs", "include!(\"inc.rs\");\n"),
            (
                "app/src/inc.rs",
                "pub fn t() { alpha::f(); }\ninclude!(\"nested/more.rs\");\n",
            ),
            (
                "app/src/nested/more.rs",
                "use gamma::f;\npub fn u() { f(); }\n",
            ),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies beta"])
    );
}

#[test]
fn local_include_of_a_missing_file_gives_credit_to_each_dependency() {
    let deps = format!("[dependencies]\n{}", path_dep("alpha"));
    let dir = workspace(&deps, &[("app/src/lib.rs", "include!(\"missing.rs\");\n")]);
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]));
}

/// rustdoc tests the code blocks of a README that the library includes through
/// the folder of the package.
#[test]
fn readme_doctest_through_the_package_folder_gives_credit() {
    let deps = format!(
        "[dev-dependencies]\n{}{}",
        path_dep("alpha"),
        path_dep("beta")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#![doc = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/README.md\"))]\n",
            ),
            ("app/README.md", "# App\n\n```\nalpha::f();\n```\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dev-dependency app dev-dependencies beta"])
    );
}

/// rustc loads the module files that an `include!` file declares, also in the
/// tokens of a macro call. A test file and a production file can have one
/// module name.
#[test]
fn a_module_file_that_an_included_file_declares_gives_credit() {
    let deps: String = ["alpha", "beta", "gamma", "delta"].map(path_dep).concat();
    let dir = workspace(
        &format!("[dependencies]\n{deps}"),
        &[
            ("app/src/lib.rs", "include!(\"inc.rs\");\n"),
            (
                "app/src/inc.rs",
                "#[cfg(test)]\n#[path = \"t.rs\"]\nmod imp;\n#[cfg(not(test))]\n#[path = \"p.rs\"]\nmod imp;\n\
                 items! { mod child; }\n",
            ),
            ("app/src/p.rs", "pub fn g() { alpha::f(); }\n"),
            ("app/src/t.rs", "pub fn g() { beta::f(); }\n"),
            ("app/src/child.rs", "pub fn g() { gamma::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "misplaced-dependency app dependencies beta",
            "unused-dependency app dependencies delta",
        ])
    );
}

/// Only an `env!` call moves the folder of the path, not a comment with the
/// name of the variable.
#[test]
fn a_comment_does_not_change_the_folder_of_a_readme() {
    let deps = format!(
        "[dev-dependencies]\n{}{}",
        path_dep("alpha"),
        path_dep("beta")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#![doc = include_str!(/* CARGO_MANIFEST_DIR */ \"../README.md\")]\n",
            ),
            ("app/README.md", "```\nalpha::f();\n```\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dev-dependency app dev-dependencies beta"])
    );
}

/// A lock file that names no package. Cargo rewrites it when it resolves.
const STALE_LOCK: &str = "# stale\nversion = 4\n";

#[test]
fn run_does_not_create_a_lock_file() {
    let dir = workspace(&format!("[dependencies]\n{}", path_dep("alpha")), &[]);
    let (code, _) = run(&dir, &["--report-only"]);
    assert_eq!(code, 0);
    assert!(!dir.path().join("Cargo.lock").exists());
}

#[test]
fn run_does_not_change_an_existing_lock_file() {
    let dir = workspace(&format!("[dependencies]\n{}", path_dep("alpha")), &[]);
    write(dir.path(), "Cargo.lock", STALE_LOCK);
    let (code, _) = run(&dir, &["--report-only"]);
    assert_eq!(code, 0);
    let lock = fs::read_to_string(dir.path().join("Cargo.lock")).expect("read the lock file");
    assert_eq!(lock, STALE_LOCK);
}

#[test]
fn locked_and_frozen_flags_reach_cargo() {
    for flag in ["--locked", "--frozen"] {
        let dir = workspace(&format!("[dependencies]\n{}", path_dep("alpha")), &[]);
        write(dir.path(), "Cargo.lock", STALE_LOCK);
        let (code, report) = run(&dir, &[flag]);
        assert_eq!(code, 2, "{flag}: {report}");
        assert!(
            report["message"]
                .as_str()
                .is_some_and(|message| message.contains("cargo metadata")),
            "{flag}: {report}"
        );
        let lock = fs::read_to_string(dir.path().join("Cargo.lock")).expect("read the lock file");
        assert_eq!(lock, STALE_LOCK, "{flag}");
    }
}

#[test]
fn include_cycle_with_many_calls_finishes() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let calls = "include!(\"a.rs\");\n".repeat(20);
    let dir = workspace(
        &deps,
        &[
            ("app/src/lib.rs", "include!(\"a.rs\");\n"),
            (
                "app/src/a.rs",
                &format!("{calls}pub fn t() {{ alpha::f(); }}\n"),
            ),
        ],
    );
    let (code, report) = run(&dir, &[]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(findings(&report), set(&[]));
}

#[test]
fn each_cfg_attr_path_of_a_module_is_part_of_the_graph() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg_attr(unix, path = \"plat/unix.rs\")]\n\
                 #[cfg_attr(\n    windows,\n    path = \"plat/windows.rs\"\n)]\n\
                 #[cfg_attr(not(unix), cfg_attr(feature = \"x\", path = \"plat/nested.rs\"))]\n\
                 mod platform;\npub fn run() { platform::f(); }\n",
            ),
            ("app/src/plat/unix.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/plat/windows.rs", "pub fn f() { beta::f(); }\n"),
            ("app/src/plat/nested.rs", "pub fn f() { gamma::f(); }\n"),
        ],
    );
    let (code, report) = run(&dir, &["--report-only"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies delta"])
    );
}

/// A test build can load a mock file for a module of the production code. The
/// removal of a dependency of the production file then breaks the build.
#[test]
fn a_mock_file_for_a_test_build_does_not_make_the_module_test_code() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg(not(test))]\nmod imp;\n#[cfg(test)]\n#[path = \"mock.rs\"]\nmod imp;\n",
            ),
            ("app/src/imp.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/mock.rs", "pub fn f() { beta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["misplaced-dependency app dependencies beta"]),
        "{report}"
    );
}

/// Without the module declarations of a macro call, each dependency that only
/// such a module uses gets a false finding.
#[test]
fn a_module_that_a_macro_call_declares_is_part_of_the_graph() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}{}\n[dev-dependencies]\n{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("theta"),
        path_dep("delta"),
        path_dep("epsilon"),
        path_dep("zeta"),
        path_dep("eta"),
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "cfg_rt! {\n    /// Docs.\n    pub(crate) mod runtime;\n    pub mod outer { mod inner; }\n}\n\
                 cfg_if::cfg_if! {\n    if #[cfg(unix)] {\n        #[path = \"sys/unix.rs\"]\n        mod imp;\n    }\n}\n\
                 cfg_rt! { #[cfg(test)] mod mocks; }\n\
                 #[path = \"moved\"]\nmod named { cfg_rt! { mod below; } }\n",
            ),
            ("app/src/runtime.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/outer/inner.rs", "pub fn f() { beta::f(); }\n"),
            ("app/src/sys/unix.rs", "pub fn f() { gamma::f(); }\n"),
            ("app/src/moved/below.rs", "pub fn f() { theta::f(); }\n"),
            ("app/src/mocks.rs", "pub fn f() { epsilon::f(); }\n"),
            (
                "app/tests/suite/main.rs",
                "automod::dir!(\"tests/suite\");\n",
            ),
            (
                "app/tests/suite/one-case.rs",
                "#[test]\nfn t() { zeta::f(); }\n",
            ),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "unused-dependency app dependencies delta",
            "unused-dev-dependency app dev-dependencies eta",
        ]),
        "{report}"
    );
}

/// The graph does not expand a macro, so the definition gives the name of the
/// module, or shows that the call gives it.
#[test]
fn a_module_that_a_macro_definition_declares_is_part_of_the_graph() {
    let deps: String = ["alpha", "beta", "gamma", "theta", "iota", "kappa", "delta"]
        .map(path_dep)
        .concat();
    let dir = workspace(
        &format!("[dependencies]\n{deps}"),
        &[
            (
                "app/src/lib.rs",
                "#[macro_use]\nmod macros;\nplatform!(\"zz\");\nmodels!(user, order);\nhelpers!();\n",
            ),
            (
                "app/src/macros.rs",
                "macro_rules! platform {\n    ($f:literal) => {\n        \
                 #[cfg(not(feature = $f))]\n        \
                 #[cfg_attr(windows, path = \"sys/windows.rs\")]\n        mod sys;\n        \
                 #[cfg(windows)] #[path = \"win\"] mod plat { pub mod imp; }\n        \
                 #[cfg(unix)] #[path = \"nix\"] mod plat { pub mod imp; }\n    };\n}\n\
                 macro_rules! test_helpers {\n    () => { #[cfg(test)] mod helpers; };\n}\n\
                 macro_rules! helpers {\n    () => { mod helpers; };\n}\n\
                 macro_rules! models {\n    ($($mod:ident),*) => { $(mod $mod;)* };\n}\n",
            ),
            ("app/src/sys.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/sys/windows.rs", "pub fn f() { beta::f(); }\n"),
            ("app/src/user.rs", "pub fn f() { gamma::f(); }\n"),
            ("app/src/order.rs", "mod line;\n"),
            ("app/src/order/line.rs", "pub fn f() { theta::f(); }\n"),
            ("app/src/nix/imp.rs", "pub fn f() { iota::f(); }\n"),
            ("app/src/helpers.rs", "pub fn f() { kappa::f(); }\n"),
            ("app/src/orphan.rs", "pub fn f() { delta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies delta"]),
        "{report}"
    );
}

#[test]
fn a_module_file_that_a_function_declares_is_part_of_the_graph() {
    let deps: String = ["alpha", "beta"].map(path_dep).concat();
    let dir = workspace(
        &format!("[dependencies]\n{deps}"),
        &[
            (
                "app/src/lib.rs",
                "pub fn run() {\n    #[path = \"sys/lazy.rs\"]\n    mod lazy;\n    lazy::f();\n}\n",
            ),
            ("app/src/sys/lazy.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/sys/orphan.rs", "pub fn f() { beta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies beta"]),
        "{report}"
    );
}

#[test]
fn the_default_file_of_a_module_with_cfg_attr_paths_is_part_of_the_graph() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg_attr(windows, path = \"imp_windows.rs\")]\nmod imp;\npub fn run() { imp::f(); }\n",
            ),
            ("app/src/imp.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/imp_windows.rs", "pub fn f() { beta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(findings(&report), set(&[]), "{report}");
}

#[test]
fn a_cfg_attr_test_path_of_a_module_is_test_code() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg_attr(test, path = \"mock.rs\")]\n\
                 #[cfg_attr(unix, cfg_attr(test, path = \"mock_unix.rs\"))]\n\
                 mod imp;\npub fn run() { imp::f(); }\n",
            ),
            ("app/src/imp.rs", "pub fn f() {}\n"),
            ("app/src/mock.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/mock_unix.rs", "pub fn f() { beta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "misplaced-dependency app dependencies alpha",
            "misplaced-dependency app dependencies beta",
        ]),
        "{report}"
    );
}

#[test]
fn a_raw_or_escaped_path_literal_of_a_module_is_part_of_the_graph() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta"),
        path_dep("epsilon")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[path = r\"plat/raw.rs\"]\nmod raw;\n\
                 #[cfg_attr(unix, path = r#\"plat/cfg_raw.rs\"#)]\nmod cfg_raw;\n\
                 #[cfg_attr(windows, path = \"plat\\\\win.rs\")]\nmod win;\n\
                 #[path = \"plat/es\\u{63}.rs\"]\nmod esc;\n\
                 #[doc = \"plat/doc.rs\"]\nmod doc;\n\
                 pub fn run() { raw::f(); cfg_raw::f(); win::f(); esc::f(); doc::f(); }\n",
            ),
            ("app/src/plat/raw.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/cfg_raw.rs", "pub fn f() {}\n"),
            ("app/src/plat/cfg_raw.rs", "pub fn f() { beta::f(); }\n"),
            ("app/src/win.rs", "pub fn f() {}\n"),
            ("app/src/plat/win.rs", "pub fn f() { gamma::f(); }\n"),
            ("app/src/plat/esc.rs", "pub fn f() { delta::f(); }\n"),
            // A `doc` value is not a module file, so `epsilon` stays unused.
            ("app/src/doc.rs", "pub fn f() {}\n"),
            ("app/src/plat/doc.rs", "pub fn f() { epsilon::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies epsilon"]),
        "{report}"
    );
}

#[test]
fn a_path_on_an_inline_module_sets_the_folder_of_its_modules() {
    let deps = format!(
        "[dependencies]\n{}{}{}{}{}{}{}",
        path_dep("alpha"),
        path_dep("beta"),
        path_dep("gamma"),
        path_dep("delta"),
        path_dep("epsilon"),
        path_dep("zeta"),
        path_dep("eta")
    );
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[path = \"imp\"]\nmod outer { pub mod inner; }\n\
                 mod m { #[path = \"deep\"] pub mod o { pub mod di; } }\n\
                 #[cfg_attr(unix, path = \"cimp\")]\nmod co { pub mod ci; }\n\
                 mod a;\n\
                 pub fn run() { outer::inner::f(); m::o::di::f(); co::ci::f(); a::run(); }\n",
            ),
            ("app/src/imp/inner.rs", "pub fn f() { alpha::f(); }\n"),
            // rustc does not load the default folder of `outer`.
            ("app/src/outer/inner.rs", "pub fn f() { epsilon::f(); }\n"),
            ("app/src/m/deep/di.rs", "pub fn f() { beta::f(); }\n"),
            ("app/src/cimp/ci.rs", "pub fn f() { gamma::f(); }\n"),
            ("app/src/co/ci.rs", "pub fn f() { delta::f(); }\n"),
            (
                "app/src/a.rs",
                "#[path = \"imp\"]\nmod o2 { pub mod ai; }\npub fn run() { o2::ai::f(); }\n",
            ),
            // In `a.rs`, the path starts at `src/`, not at `src/a/`.
            ("app/src/imp/ai.rs", "pub fn f() { eta::f(); }\n"),
            ("app/src/a/imp/ai.rs", "pub fn f() { zeta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&[
            "unused-dependency app dependencies epsilon",
            "unused-dependency app dependencies zeta",
        ]),
        "{report}"
    );
}

#[test]
fn a_cfg_attr_path_that_no_build_loads_is_not_part_of_the_graph() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg_attr(any(), path = \"never.rs\")]\nmod a;\n\
                 #[cfg_attr(not(feature = \"x\"), path = \"off.rs\")]\nmod b;\n\
                 pub fn run() { a::f(); b::f(); }\n",
            ),
            ("app/src/a.rs", "pub fn f() {}\n"),
            ("app/src/never.rs", "pub fn f() { alpha::f(); }\n"),
            ("app/src/b.rs", "pub fn f() {}\n"),
            ("app/src/off.rs", "pub fn f() { beta::f(); }\n"),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["unused-dependency app dependencies alpha"]),
        "{report}"
    );
}

#[test]
fn cfg_test_include_import_is_reported_as_misplaced_dependency() {
    let deps = format!("[dependencies]\n{}", path_dep("alpha"));
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg(test)]\ninclude!(\"test_part.rs\");\n",
            ),
            (
                "app/src/test_part.rs",
                "use alpha::f;\n#[test]\nfn t() { f(); }\n",
            ),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["misplaced-dependency app dependencies alpha"]),
        "{report}"
    );
}

#[test]
fn mock_file_inline_module_import_is_reported_as_misplaced_dependency() {
    let deps = format!("[dependencies]\n{}{}", path_dep("alpha"), path_dep("beta"));
    let dir = workspace(
        &deps,
        &[
            (
                "app/src/lib.rs",
                "#[cfg(not(test))] mod backend;\n\
                 #[cfg(test)] #[path = \"mock.rs\"] mod backend;\n",
            ),
            (
                "app/src/backend.rs",
                "mod sub { use beta::f; pub fn real() { f(); } }\n",
            ),
            (
                "app/src/mock.rs",
                "mod sub { use alpha::f; pub fn real() { f(); } }\n",
            ),
        ],
    );
    let (_, report) = run(&dir, &[]);
    assert_eq!(
        findings(&report),
        set(&["misplaced-dependency app dependencies alpha"]),
        "{report}"
    );
}
