//! Test-only upstream MCP peer; no external language servers or Python.
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, Write},
    path::Path,
    process::{self, Command, Stdio},
    thread,
    time::Duration,
};

fn text(value: &str) -> Value {
    json!({"content":[{"type":"text","text":value}],"isError":false})
}

fn call(folder: &Path, params: &Value) -> Value {
    let args = &params["arguments"];
    assert!(args.get("project_id").is_none());
    assert!(std::env::var_os("BRIAREUS_SERVICE_TOKEN").is_none());
    assert!(std::env::var_os("OTEL_BEARER_TOKEN").is_none());
    match params["name"].as_str().unwrap() {
        "marker" => marker(folder),
        "wait_for_release" => wait_for_release(folder),
        "interrupt" => interrupt(folder),
        "spawn_descendant" => spawn_descendant(),
        "replace_content" => replace_content(args),
        "replace_in_files" => replace_in_files(args),
        _ => panic!("blocked tool reached child"),
    }
}

fn marker(folder: &Path) -> Value {
    let value = json!({"marker":fs::read_to_string(folder.join("marker.txt")).unwrap(),"pid":process::id()});
    json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value,"isError":false})
}

fn wait_for_release(folder: &Path) -> Value {
    fs::write(folder.join("started"), "").unwrap();
    while !folder.join("release").exists() {
        thread::sleep(Duration::from_millis(20));
    }
    text("released")
}

fn interrupt(folder: &Path) -> ! {
    writeln!(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join("interrupt-count"))
            .unwrap(),
        "1"
    )
    .unwrap();
    process::exit(3)
}

fn spawn_descendant() -> Value {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--sleep-child")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    // The Hand owns the process group. Deliberately keep this descendant
    // alive when the fixture peer exits; lifecycle tests check its cleanup.
    thread::spawn(move || {
        let _ = child.wait();
    });
    json!({"content":[],"structuredContent":{"pid":pid},"isError":false})
}

fn replace_content(args: &Value) -> Value {
    let message = match args["scenario"].as_str().unwrap() {
        "missing" => {
            "Error executing tool replace_content: ValueError: Error: No matches of search expression found."
        }
        "ambiguous" => {
            "Error calling tool 'replace_content': Error: Expression matches 2 occurrences. Please revise the expression to be more specific or enable allow_multiple_occurrences if this is expected."
        }
        "ambiguous_current" => {
            "Error executing tool replace_content: ValueError: Expression matches 2 occurrences. Please revise the expression to be more specific or enable allow_multiple_occurrences if this is expected."
        }
        "failure" => "backend process crashed",
        _ => return text("replaced"),
    };
    json!({"content":[{"type":"text","text":message}],"isError":true})
}

fn replace_in_files(args: &Value) -> Value {
    let message = match args["scenario"].as_str().unwrap() {
        "count_mismatch" => {
            "Error executing tool replace_in_files: ValueError: expected_count=3, but the pattern matches 2 occurrence(s) - NO changes were applied. Review the prospective changes below; re-issue with the corrected expectation, a refined pattern, or occurrence_ids selecting the intended subset.\nFound 2 occurrence(s) in 1 file(s).\n\nmarker.txt (2 occurrence(s)):\n  - verified\n  + unexpected"
        }
        "failure" => "Error executing tool replace_in_files: ValueError: writing failed",
        _ => return text("replaced"),
    };
    json!({"content":[{"type":"text","text":message}],"isError":true})
}

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    if args.iter().any(|a| a == "--sleep-child") {
        thread::sleep(Duration::from_secs(300));
        return;
    }
    let folder = args
        .windows(2)
        .find(|a| a[0] == "--project")
        .map(|a| Path::new(&a[1]));
    serve_fixture(folder, &fixture_tools());
}

fn serve_fixture(folder: Option<&Path>, tools: &[Value]) {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let Some(id) = request.get("id") else {
            continue;
        };
        let result = respond(folder, tools, &request);
        write_reply(&mut stdout, id, result);
    }
}

fn fixture_tools() -> Vec<Value> {
    [
        "marker", "wait_for_release", "replace_content", "replace_in_files", "interrupt", "spawn_descendant",
        "execute_shell_command", "activate_project", "register_project",
    ].iter().map(|name| json!({"name":name,"inputSchema":{"type":"object","properties":
        if ["replace_content", "replace_in_files"].contains(name) { json!({"scenario":{"type":"string"}}) } else { json!({}) }
    }})).collect()
}

fn respond(folder: Option<&Path>, tools: &[Value], request: &Value) -> Value {
    match request["method"].as_str().unwrap() {
        "initialize" => {
            json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"serena-fixture","version":"1"}})
        }
        "tools/list" => json!({"tools":tools}),
        "tools/call" => call(folder.unwrap(), &request["params"]),
        "ping" => json!({}),
        _ => panic!("unexpected method"),
    }
}

fn write_reply(out: &mut impl Write, id: &Value, result: Value) {
    writeln!(out, "{}", json!({"jsonrpc":"2.0","id":id,"result":result})).unwrap();
    out.flush().unwrap();
}
