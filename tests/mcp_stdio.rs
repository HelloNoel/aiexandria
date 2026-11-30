//! MCP wire-protocol smoke test: launch the compiled `aiexandria` binary and
//! drive it through `initialize` -> `tools/list` -> a few `tools/call` requests
//! over stdio. Validates that JSON-RPC framing, schema, and tool dispatch all
//! work end-to-end.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use git2::{Repository, Signature};
use serde_json::{json, Value};
use tempfile::TempDir;

fn write(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn make_repo(dir: &Path) -> String {
    write(
        &dir.join("pinakes.yaml"),
        r#"
version: 1
name: smoke
command_policy:
  allow: '^git -c aiexandria.query='
entries:
  - id: readme
    name: README
    kind: doc
    path: README.md
  - id: greet
    name: greet
    kind: command
    argv: ["git", "-c", "aiexandria.query=hi {query}", "config", "--get", "aiexandria.query"]
"#,
    );
    write(&dir.join("README.md"), "smoke readme\n");
    write(
        &dir.join("details.md"),
        "before excerpt\ncertificate provisioning evidence\nafter excerpt\n",
    );

    let repo = Repository::init_opts(dir, git2::RepositoryInitOptions::new().initial_head("main"))
        .unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["."].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree_oid = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_oid).unwrap();
    let sig = Signature::now("t", "t@t").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    url::Url::from_directory_path(dir).unwrap().into()
}

fn read_response(reader: &mut BufReader<std::process::ChildStdout>, deadline: Instant) -> Value {
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        return serde_json::from_str(&line).unwrap();
    }
    panic!("timed out waiting for response");
}

// Claude and other clients can consume only structuredContent when it is present.
fn structured_text(response: &Value) -> &str {
    let result = &response["result"];
    let structured = &result["structuredContent"];
    assert_eq!(structured["status"], "ready");
    assert!(structured["snapshot"].is_string());
    let text = structured["content"][0]["text"]
        .as_str()
        .expect("structured result must include the tool output");
    assert_eq!(result["content"][0]["text"], text);
    text
}

#[test]
fn mcp_stdio_round_trip() {
    let tmp = TempDir::new().unwrap();
    let url = make_repo(&tmp.path().join("repo"));

    let registry = tmp.path().join("registry.yaml");
    write(
        &registry,
        &format!(
            "indexes:\n  smoke:\n    repo:\n      url: {url}\n      branch: main\n    path: pinakes.yaml\n"
        ),
    );

    let bin = env!("CARGO_BIN_EXE_aiexandria");
    let search_config = tmp.path().join("search.yaml");
    write(&search_config, "enabled: false\n");
    let mut child = Command::new(bin)
        .arg("--search-config")
        .arg(&search_config)
        .arg("--registry")
        .arg(&registry)
        .arg("--cache")
        .arg(tmp.path().join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let send = |stdin: &mut std::process::ChildStdin, v: Value| {
        let s = serde_json::to_string(&v).unwrap();
        writeln!(stdin, "{s}").unwrap();
        stdin.flush().unwrap();
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}
        }),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let init = read_response(&mut stdout, deadline);
    assert_eq!(init["id"], 1);
    assert!(init["result"]["serverInfo"].is_object());
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("discover_sources"));
    assert!(instructions.contains("not document evidence"));
    assert!(instructions.contains("query guidance"));

    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
    );

    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    );
    let list = read_response(&mut stdout, deadline);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 8);
    let search_schema = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "search_docs")
        .unwrap();
    assert!(search_schema["inputSchema"]["properties"]["refresh_wait_ms"].is_object());
    for expected in [
        "list_indexes",
        "list_docs",
        "read_doc",
        "read_file",
        "read_url",
        "search_docs",
        "update_source",
        "discover_sources",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }

    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
               "params":{"name":"read_doc","arguments":{"index":"smoke","path":[],"entry_id":"readme"}}}),
    );
    let read = read_response(&mut stdout, deadline);
    let text = read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("smoke readme"), "got: {text}");
    assert_eq!(structured_text(&read), "smoke readme\n");

    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
               "params":{"name":"search_docs","arguments":{"index":"smoke","path":[],"query":"world","command_id":"greet"}}}),
    );
    let cmd = read_response(&mut stdout, deadline);
    let cmd_text = cmd["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(cmd_text.trim(), "hi world");
    assert_eq!(structured_text(&cmd).trim(), "hi world");

    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":5, "method":"tools/call",
        "params":{"name":"discover_sources", "arguments":{"query":"greet", "kinds":["command"]}}}),
    );
    let discovery = read_response(&mut stdout, deadline);
    let result: Value =
        serde_json::from_str(discovery["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["catalog"]["complete"], true);
    let source_id = result["sources"][0]["source_id"].as_str().unwrap();
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":6, "method":"tools/call",
        "params":{"name":"search_docs", "arguments":{"source_id":source_id, "query":"words AND (syntax.*)", "refresh_wait_ms":1000}}}),
    );
    let selected = read_response(&mut stdout, deadline);
    assert_eq!(
        selected["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .trim(),
        "hi words AND (syntax.*)"
    );
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":7, "method":"tools/call",
        "params":{"name":"list_docs", "arguments":{"index":"smoke", "entry_id":"greet"}}}),
    );
    let guidance = read_response(&mut stdout, deadline);
    let structured_entries: Value = serde_json::from_str(structured_text(&guidance)).unwrap();
    assert_eq!(structured_entries[0]["id"], "greet");
    let entries: Value =
        serde_json::from_str(guidance["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["id"], "greet");
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":8, "method":"tools/call",
        "params":{"name":"list_docs", "arguments":{"index":"smoke", "metadata_only":true}}}),
    );
    let metadata = read_response(&mut stdout, deadline);
    let structured_metadata: Value = serde_json::from_str(structured_text(&metadata)).unwrap();
    assert_eq!(structured_metadata["name"], "smoke");
    let metadata: Value =
        serde_json::from_str(metadata["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(metadata["name"], "smoke");
    assert!(metadata.get("entries").is_none());
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":9, "method":"tools/call",
        "params":{"name":"search_docs", "arguments":{"index":"smoke", "query":"x", "refresh_wait_ms":0}}}),
    );
    let invalid = read_response(&mut stdout, deadline);
    assert!(invalid["error"]["message"]
        .as_str()
        .unwrap()
        .contains("refresh_wait_ms"));
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":10, "method":"tools/call",
        "params":{"name":"read_file", "arguments":{"index":"smoke", "entry_id":"greet",
            "file":"details.md", "offset":2, "limit":1,
            "snapshot":read["result"]["structuredContent"]["snapshot"]}}}),
    );
    let excerpt = read_response(&mut stdout, deadline);
    assert_eq!(
        structured_text(&excerpt),
        "[lines 2-2 of 3]\ncertificate provisioning evidence"
    );
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0", "id":11, "method":"tools/call",
        "params":{"name":"search_docs", "arguments":{"index":"smoke", "query":"README", "deep":true}}}),
    );
    let search = read_response(&mut stdout, deadline);
    let hits: Value = serde_json::from_str(structured_text(&search)).unwrap();
    assert_eq!(hits[0]["id"], "readme");
    drop(stdin);
    let _ = child.wait();
}
