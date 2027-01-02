//! Black-box integration tests for `cargo fallow mcp` parity, compile-time
//! resources, actionable validation, verified `fix_apply`, and warm session
//! invalidation.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when an MCP session or fixture fails"
)]

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");
const LIMIT: Duration = Duration::from_secs(60);

struct McpSession {
    child: Child,
    input: Option<ChildStdin>,
    messages: Receiver<Value>,
}

impl McpSession {
    fn start(root: &Path) -> Self {
        let mut child = Command::new(BIN)
            .args(["mcp", "--offline"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start cargo-fallow mcp");
        let stdout = child.stdout.take().expect("stdout pipe");
        let input = child.stdin.take();
        let (sender, messages) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    let _ = sender.send(value);
                }
            }
        });
        Self {
            child,
            input,
            messages,
        }
    }

    fn request(&mut self, id: u32, method: &str, params: &Value) -> Value {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let input = self.input.as_mut().expect("open stdin");
        writeln!(input, "{payload}").expect("write request");
        input.flush().expect("flush stdin");
        let reply = self
            .messages
            .recv_timeout(LIMIT)
            .expect("receive MCP reply");
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    fn call_tool(&mut self, id: u32, name: &str, arguments: &Value) -> Value {
        let reply = self.request(
            id,
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            reply.get("error").is_none(),
            "unexpected RPC error: {reply}"
        );
        reply["result"].clone()
    }

    fn finish(mut self) -> (Option<i32>, String) {
        drop(self.input.take());
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let status = self.child.wait().expect("wait for mcp child");
        (status.code(), stderr)
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_file(root: &Path, rel: &str, text: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(full, text).expect("write file");
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} failed: {output:?}");
}

fn make_git_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_file(
        root,
        "Cargo.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"
publish = false

[workspace]
members = ["helper", "unused_dep"]

[dependencies]
helper = { path = "helper" }
unused_dep = { path = "unused_dep" }

[features]
unused_flag = []

[[workspace.metadata.fallow.boundaries.sources]]
rule = "no-dbg"
paths = ["src"]
deny = ["dbg!"]
"#,
    );
    write_file(
        root,
        "helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write_file(root, "helper/src/lib.rs", "pub fn help() -> i32 { 42 }\n");
    write_file(
        root,
        "unused_dep/Cargo.toml",
        "[package]\nname = \"unused_dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write_file(root, "unused_dep/src/lib.rs", "pub fn idle() {}\n");
    write_file(
        root,
        "src/main.rs",
        "mod util;\n\nfn main() {\n    let _ = helper::help();\n    util::greet();\n}\n",
    );
    write_file(
        root,
        "src/util.rs",
        "// fallow-ignore-next-line complexity -- intentional test suppression\npub fn greet() {}\n",
    );
    write_file(root, ".gitignore", "/target\n");

    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "initial"]);
    dir
}

#[test]
fn initialize_lists_tools_resources_and_templates() {
    let dir = make_git_workspace();
    let mut mcp = McpSession::start(dir.path());

    let init = mcp.request(
        1,
        "initialize",
        &json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        }),
    );
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["capabilities"]["resources"].is_object());

    let tools = mcp.request(2, "tools/list", &json!({}));
    let list = tools["result"]["tools"].as_array().expect("tools array");
    assert_eq!(list.len(), 12);
    for item in list {
        let name = item["name"].as_str().expect("tool name");
        if name == "fix_apply" {
            assert_eq!(item["annotations"]["readOnlyHint"], false);
            assert_eq!(item["annotations"]["destructiveHint"], true);
            assert_eq!(item["annotations"]["idempotentHint"], false);
        } else {
            assert_eq!(item["annotations"]["readOnlyHint"], true, "{name}");
            assert_eq!(item["annotations"]["destructiveHint"], false, "{name}");
            assert_eq!(item["annotations"]["idempotentHint"], true, "{name}");
        }
    }

    let resources = mcp.request(3, "resources/list", &json!({}));
    let uris: Vec<&str> = resources["result"]["resources"]
        .as_array()
        .expect("resources array")
        .iter()
        .map(|entry| entry["uri"].as_str().expect("uri"))
        .collect();
    assert_eq!(
        uris,
        [
            "cargo-fallow://tools",
            "cargo-fallow://task-matrix",
            "cargo-fallow://rules",
            "cargo-fallow://explain",
            "cargo-fallow://schema/output",
        ]
    );

    let templates = mcp.request(4, "resources/templates/list", &json!({}));
    let tmpl_uris: Vec<&str> = templates["result"]["resourceTemplates"]
        .as_array()
        .expect("templates array")
        .iter()
        .map(|entry| entry["uriTemplate"].as_str().expect("uriTemplate"))
        .collect();
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "RFC 6570 URI template literal"
    )]
    let expected_templates = [
        "cargo-fallow://explain/{rule}",
        "cargo-fallow://tools/{name}",
    ];
    assert_eq!(tmpl_uris, expected_templates);
    assert_resources_readable(&mut mcp);

    let bad_uri = mcp.request(
        20,
        "resources/read",
        &json!({ "uri": "cargo-fallow://rulez" }),
    );
    assert_eq!(bad_uri["error"]["code"], -32002);
    assert!(
        bad_uri["error"]["message"]
            .as_str()
            .expect("err msg")
            .contains("Did you mean `cargo-fallow://rules`"),
        "{bad_uri}"
    );

    let missing_uri = mcp.request(21, "resources/read", &json!({}));
    assert_eq!(missing_uri["error"]["code"], -32602);

    let non_object_args = mcp.request(
        22,
        "tools/call",
        &json!({ "name": "analyze", "arguments": [] }),
    );
    assert_eq!(non_object_args["error"]["code"], -32602);

    assert_eq!(mcp.finish().0, Some(0));
}

fn assert_resources_readable(mcp: &mut McpSession) {
    for (id, uri) in (10_u32..).zip([
        "cargo-fallow://tools",
        "cargo-fallow://task-matrix",
        "cargo-fallow://rules",
        "cargo-fallow://explain",
        "cargo-fallow://schema/output",
        "cargo-fallow://explain/unused-dependency",
        "cargo-fallow://tools/fix_apply",
    ]) {
        let reply = mcp.request(id, "resources/read", &json!({ "uri": uri }));
        let text = reply["result"]["contents"][0]["text"]
            .as_str()
            .expect("resource text");
        let parsed: Value = serde_json::from_str(text).expect("valid JSON resource");
        assert!(parsed.is_object(), "{uri}");
        if uri == "cargo-fallow://schema/output" {
            assert_eq!(
                reply["result"]["contents"][0]["mimeType"],
                "application/schema+json"
            );
            assert!(parsed["$defs"].is_object(), "schema $defs missing");
        }
    }
}

#[test]
fn expanded_tools_validation_and_warm_invalidation_work_end_to_end() {
    let dir = make_git_workspace();
    let root = dir.path();
    let mut mcp = McpSession::start(root);

    // analyze with summary: true and blank scope stripping
    let summary = mcp.call_tool(
        1,
        "analyze",
        &json!({ "summary": true, "changed_since": "   " }),
    );
    assert_eq!(summary["isError"], false, "{summary}");
    assert_eq!(summary["structuredContent"]["profile"], "summary");

    // analyze with kind: "flags"
    let flags = mcp.call_tool(2, "analyze", &json!({ "kind": "flags" }));
    assert_eq!(flags["isError"], false, "{flags}");
    assert_eq!(flags["structuredContent"]["kind"], "flags");

    // audit: report, brief, decisions
    let audit_report = mcp.call_tool(3, "audit", &json!({ "kind": "report", "base": "HEAD" }));
    assert_eq!(audit_report["isError"], false, "{audit_report}");
    let audit_brief = mcp.call_tool(4, "audit", &json!({ "kind": "brief", "base": "HEAD" }));
    assert_eq!(audit_brief["isError"], false, "{audit_brief}");
    let audit_decisions =
        mcp.call_tool(5, "audit", &json!({ "kind": "decisions", "base": "HEAD" }));
    assert_eq!(audit_decisions["isError"], false, "{audit_decisions}");

    // project: info, boundaries, suppressions
    let info = mcp.call_tool(6, "project", &json!({ "kind": "info" }));
    assert_eq!(info["isError"], false, "{info}");
    assert_eq!(info["structuredContent"]["kind"], "project-info");

    let boundaries = mcp.call_tool(7, "project", &json!({ "kind": "boundaries" }));
    assert_eq!(boundaries["isError"], false, "{boundaries}");
    assert_eq!(
        boundaries["structuredContent"]["kind"],
        "project-boundaries"
    );

    let suppressions = mcp.call_tool(8, "project", &json!({ "kind": "suppressions" }));
    assert_eq!(suppressions["isError"], false, "{suppressions}");
    assert_eq!(
        suppressions["structuredContent"]["kind"],
        "project-suppressions"
    );

    // trace with dependency + sites
    let trace_dep = mcp.call_tool(
        9,
        "trace",
        &json!({ "dependency": "helper", "sites": true }),
    );
    assert_eq!(trace_dep["isError"], false, "{trace_dep}");
    assert!(
        trace_dep["structuredContent"]["sites"].is_array(),
        "{trace_dep}"
    );

    // security
    let sec = mcp.call_tool(10, "security", &json!({ "summary": true }));
    assert_eq!(sec["isError"], false, "{sec}");

    // mutation plan (strictly read-only, no compile)
    let mut_plan = mcp.call_tool(
        11,
        "mutation",
        &json!({ "kind": "plan", "package": "helper" }),
    );
    assert_eq!(mut_plan["isError"], false, "{mut_plan}");

    // similar_code
    let similar = mcp.call_tool(12, "similar_code", &json!({ "top": 5 }));
    assert_eq!(similar["isError"], false, "{similar}");

    // explain(tool) and explain(rule)
    let guide = mcp.call_tool(13, "explain", &json!({ "tool": "analyze" }));
    assert_eq!(guide["isError"], false, "{guide}");
    assert_eq!(guide["structuredContent"]["tool"], "analyze");

    let rule = mcp.call_tool(14, "explain", &json!({ "rule": "unused-dependency" }));
    assert_eq!(rule["isError"], false, "{rule}");
    assert_eq!(rule["structuredContent"]["rule"], "unused-dependency");

    // Validation & nearest-name suggestions
    let bad_tool = mcp.request(
        15,
        "tools/call",
        &json!({ "name": "analyz", "arguments": {} }),
    );
    assert_eq!(bad_tool["error"]["code"], -32602);
    assert!(
        bad_tool["error"]["message"]
            .as_str()
            .expect("msg")
            .contains("Did you mean `analyze`?"),
        "{bad_tool}"
    );

    let bad_param = mcp.call_tool(16, "analyze", &json!({ "summaryz": true }));
    assert_eq!(bad_param["isError"], true);
    assert!(
        bad_param["content"][0]["text"]
            .as_str()
            .expect("msg")
            .contains("Did you mean `summary`?"),
        "{bad_param}"
    );

    // Warm session picks up edits on disk immediately
    write_file(root, "src/orphan.rs", "pub fn unused_orphan() {}\n");
    let after_edit = mcp.call_tool(17, "analyze", &json!({ "kind": "dead-code" }));
    assert_eq!(after_edit["isError"], false, "{after_edit}");
    let rules: Vec<&str> = after_edit["structuredContent"]["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter_map(|f| f["rule"].as_str())
        .collect();
    assert!(
        rules.contains(&"unused-file"),
        "expected unused-file: {rules:?}"
    );

    assert_eq!(mcp.finish().0, Some(0));
}

#[test]
fn fix_preview_and_fix_apply_verify_digest_and_staleness() {
    let dir = make_git_workspace();
    let root = dir.path();
    let mut mcp = McpSession::start(root);

    // Preview fixes (unused_dep in Cargo.toml)
    let preview = mcp.call_tool(1, "fix_preview", &json!({ "only_rules": ["deps"] }));
    assert_eq!(preview["isError"], false, "{preview}");
    let report = preview["structuredContent"].clone();
    assert!(report["plan_digest"].is_string(), "{report}");
    assert!(report["plan"].is_object(), "{report}");

    // Tampered plan digest must fail cleanly
    let mut tampered = report.clone();
    tampered["plan"]["digest"] = json!("00000000000000000000000000000000");
    let bad_apply = mcp.call_tool(2, "fix_apply", &json!({ "plan": tampered }));
    assert_eq!(bad_apply["isError"], true, "{bad_apply}");

    // Stale file modification must fail cleanly without editing
    let original_manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read manifest");
    write_file(
        root,
        "Cargo.toml",
        &format!("{original_manifest}\n# modified after preview\n"),
    );
    let stale_apply = mcp.call_tool(3, "fix_apply", &json!({ "plan": report }));
    assert_eq!(stale_apply["isError"], true, "{stale_apply}");

    // Restore original manifest and apply cleanly
    write_file(root, "Cargo.toml", &original_manifest);
    let clean_apply = mcp.call_tool(4, "fix_apply", &json!({ "plan": report }));
    assert_eq!(clean_apply["isError"], false, "{clean_apply}");
    assert_eq!(clean_apply["structuredContent"]["dry_run"], false);
    assert!(
        clean_apply["structuredContent"]["total_fixed"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "{clean_apply}"
    );
    let updated_manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read manifest");
    assert!(
        !updated_manifest.contains("unused_dep = { path = \"unused_dep\" }"),
        "expected unused_dep to be removed:\n{updated_manifest}"
    );

    assert_eq!(mcp.finish().0, Some(0));
}

#[test]
fn wave_two_inspect_trace_and_project_work_end_to_end() {
    let dir = make_git_workspace();
    let root = dir.path();
    let baseline_path = root.join("fallow-baseline.json");
    write_file(
        root,
        "fallow-baseline.json",
        r#"{"schema_version":1,"kind":"baseline","language":"rust","identity":"cargo-fallow-finding-id-v1","findings":[{"check":"deps","rule":"unused-dependency","id":"stale-nonexistent-finding-id"}]}"#,
    );
    let baseline_before = fs::read_to_string(&baseline_path).expect("read baseline");

    let mut mcp = McpSession::start(root);

    // inspect: backwards-compatible file and symbol without kind
    let inspect_file = mcp.call_tool(1, "inspect", &json!({ "file": "src/util.rs" }));
    assert_eq!(inspect_file["isError"], false, "{inspect_file}");
    assert_eq!(inspect_file["structuredContent"]["kind"], "inspect");

    let inspect_symbol = mcp.call_tool(2, "inspect", &json!({ "symbol": "demo::util::greet" }));
    assert_eq!(inspect_symbol["isError"], false, "{inspect_symbol}");
    assert_eq!(inspect_symbol["structuredContent"]["kind"], "inspect");

    // inspect: impact-closure and graph query
    let impact = mcp.call_tool(
        3,
        "inspect",
        &json!({ "kind": "impact-closure", "file": "src/util.rs" }),
    );
    assert_eq!(impact["isError"], false, "{impact}");
    assert_eq!(impact["structuredContent"]["kind"], "impact-closure");

    let query = mcp.call_tool(
        4,
        "inspect",
        &json!({ "kind": "query", "queries": [{ "op": "graph.packages" }] }),
    );
    assert_eq!(query["isError"], false, "{query}");
    assert_eq!(query["structuredContent"]["kind"], "graph-query");
    assert_eq!(
        query["structuredContent"]["results"][0]["op"],
        "graph.packages"
    );

    // trace: multi-hop callers/callees/depth and error_trace
    let chain = mcp.call_tool(
        5,
        "trace",
        &json!({
            "symbol": "demo::util::greet",
            "callers": true,
            "callees": true,
            "depth": 2,
        }),
    );
    assert_eq!(chain["isError"], false, "{chain}");
    assert_eq!(chain["structuredContent"]["kind"], "trace-chain");

    let error_trace = mcp.call_tool(
        6,
        "trace",
        &json!({
            "error_trace": "error[E0308]: mismatched types\n --> src/main.rs:5:13\n"
        }),
    );
    assert_eq!(error_trace["isError"], false, "{error_trace}");
    assert_eq!(error_trace["structuredContent"]["kind"], "trace-error");
    assert_eq!(error_trace["structuredContent"]["source"], "error_trace");

    // project: config --resolved, doctor, baseline-prune-preview (strictly read-only)
    let config_show = mcp.call_tool(7, "project", &json!({ "kind": "config", "resolved": true }));
    assert_eq!(config_show["isError"], false, "{config_show}");
    assert_eq!(config_show["structuredContent"]["kind"], "config-show");
    assert_eq!(config_show["structuredContent"]["resolved"], true);
    assert!(config_show["structuredContent"]["rules"].is_object());

    let doctor = mcp.call_tool(8, "project", &json!({ "kind": "doctor" }));
    assert_eq!(doctor["isError"], false, "{doctor}");
    assert_eq!(doctor["structuredContent"]["kind"], "doctor");
    assert!(doctor["structuredContent"]["checks"].is_array());

    let prune_preview = mcp.call_tool(
        9,
        "project",
        &json!({
            "kind": "baseline-prune-preview",
            "baseline": baseline_path.to_string_lossy(),
        }),
    );
    assert_eq!(prune_preview["isError"], false, "{prune_preview}");
    assert_eq!(prune_preview["structuredContent"]["kind"], "baseline-prune");
    assert_eq!(prune_preview["structuredContent"]["dry_run"], true);
    assert_eq!(
        fs::read_to_string(&baseline_path).expect("baseline unchanged"),
        baseline_before,
        "baseline-prune-preview must be read-only"
    );

    assert_eq!(mcp.finish().0, Some(0));
}

const SIMILAR_FUNCTIONS: &str = r#"use std::collections::HashMap;

pub struct Line { pub sku: String, pub quantity: u32, pub discount: Option<f64> }

pub fn invoice_total(lines: &[Line], prices: &HashMap<String, f64>) -> Result<f64, String> {
    let mut total = 0.0;
    for line in lines {
        let price = prices.get(&line.sku).ok_or_else(|| missing_price(&line.sku))?;
        let mut amount = price * f64::from(line.quantity);
        if let Some(discount) = line.discount {
            amount -= amount * discount;
        }
        total += amount;
    }
    if total < 0.0 {
        return Err(negative_total(total));
    }
    Ok(total)
}

pub fn sum_cart(cart: Vec<Line>, table: HashMap<String, f64>) -> Result<f64, String> {
    println!("adding {} items", cart.len());
    let mut sum = 0.0;
    for entry in &cart {
        let mut cost = f64::from(entry.quantity)
            * match table.get(&entry.sku) {
                Some(found) => found,
                None => return Err(missing_price(&entry.sku)),
            };
        if let Some(part) = entry.discount {
            cost -= cost * part;
        }
        sum += cost;
    }
    if 0.0 > sum {
        Err(negative_total(sum))
    } else {
        Ok(sum)
    }
}

fn missing_price(sku: &str) -> String { format!("no price for {sku}") }
fn negative_total(total: f64) -> String { format!("negative total {total}") }
"#;

#[test]
fn wave_two_similar_code_inspect_and_budget_guard_work_end_to_end() {
    let dir = make_git_workspace();
    let root = dir.path();

    // Add two structurally similar (non-clone) functions so `similar_code` find -> inspect has a candidate.
    write_file(root, "src/sim.rs", SIMILAR_FUNCTIONS);
    write_file(
        root,
        "src/main.rs",
        "mod sim;\nmod util;\n\nfn main() {\n    let _ = helper::help();\n    let _ = sim::invoice_total;\n    let _ = sim::sum_cart;\n    util::greet();\n}\n",
    );

    let mut mcp = McpSession::start(root);

    // similar_code: find -> inspect -> stale-source rejection
    let found = mcp.call_tool(
        1,
        "similar_code",
        &json!({ "min_tokens": 5, "min_score": 0.5, "top": 5 }),
    );
    assert_eq!(found["isError"], false, "{found}");
    let snapshot = found["structuredContent"].clone();
    let pair_id = snapshot["candidates"][0]["id"]
        .as_str()
        .expect("expected at least one similar candidate")
        .to_owned();

    let inspected = mcp.call_tool(
        2,
        "similar_code",
        &json!({ "kind": "inspect", "snapshot": snapshot, "id": pair_id }),
    );
    assert_eq!(inspected["isError"], false, "{inspected}");
    assert_eq!(
        inspected["structuredContent"]["kind"],
        "similar-code-inspect"
    );

    // Modify src/sim.rs so snapshot hashes become stale; inspect must fail cleanly.
    let sim_before = fs::read_to_string(root.join("src/sim.rs")).expect("read sim.rs");
    write_file(
        root,
        "src/sim.rs",
        &format!("{sim_before}\n// stale edit\n"),
    );
    let stale_inspect = mcp.call_tool(
        3,
        "similar_code",
        &json!({ "kind": "inspect", "snapshot": snapshot }),
    );
    assert_eq!(stale_inspect["isError"], true, "{stale_inspect}");

    // max_output_bytes: truncation envelope and < 1024 rejection
    let truncated = mcp.call_tool(
        4,
        "analyze",
        &json!({ "kind": "combined", "max_output_bytes": 1024 }),
    );
    assert_eq!(truncated["isError"], false, "{truncated}");
    let env = &truncated["structuredContent"];
    assert_eq!(env["truncated"], true, "{truncated}");
    assert_eq!(env["tool"], "analyze");
    assert_eq!(env["max_output_bytes"], 1024);
    assert!(env["actual_bytes"].as_u64().unwrap_or(0) > 1024);
    assert!(env["total_issues"].is_u64(), "{env}");
    assert!(env["gate_outcomes"].is_object(), "{env}");
    assert!(
        !env["next_steps"].as_array().expect("next_steps").is_empty(),
        "{env}"
    );
    let content_text = truncated["content"][0]["text"].as_str().expect("text");
    assert!(
        content_text.len() <= 1024,
        "truncated envelope exceeded 1024 bytes ({}): {content_text}",
        content_text.len()
    );
    let reparsed: Value = serde_json::from_str(content_text).expect("valid truncated JSON");
    assert_eq!(&reparsed, env);

    let too_small = mcp.call_tool(
        5,
        "analyze",
        &json!({ "kind": "combined", "max_output_bytes": 512 }),
    );
    assert_eq!(too_small["isError"], true, "{too_small}");

    // project(kind="cache-status") is read-only and returns config-cache status.
    let cache_status = mcp.call_tool(6, "project", &json!({ "kind": "cache-status" }));
    assert_eq!(cache_status["isError"], false, "{cache_status}");
    assert_eq!(cache_status["structuredContent"]["kind"], "config-cache");
    assert_eq!(cache_status["structuredContent"]["action"], "status");

    // analyze(kind="flags", retirement=true) attaches summary.retirement.
    let flags_retire = mcp.call_tool(
        7,
        "analyze",
        &json!({ "kind": "flags", "retirement": true }),
    );
    assert_eq!(flags_retire["isError"], false, "{flags_retire}");
    assert_eq!(flags_retire["structuredContent"]["kind"], "flags");
    assert!(
        flags_retire["structuredContent"]["summary"]["retirement"]["candidates"].is_array(),
        "{flags_retire}"
    );

    // analyze(kind="health", retirement=true) is rejected as invalid for non-flags kinds.
    let bad_retire = mcp.call_tool(
        8,
        "analyze",
        &json!({ "kind": "health", "retirement": true }),
    );
    assert_eq!(bad_retire["isError"], true, "{bad_retire}");

    assert_eq!(mcp.finish().0, Some(0));
}
