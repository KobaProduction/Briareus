//! Synthetic stdio engine: no real binary analysis or production state.
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, Write},
    time::Duration,
};
fn result(text: &str, error: bool) -> Value {
    json!({"content":[{"type":"text","text":text}],"isError":error})
}
fn main() {
    let root = std::env::current_dir().unwrap();
    let marker = root.join("started");
    let generation = fs::read_to_string(&marker)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    fs::write(&marker, generation.to_string()).unwrap();
    let mode = fs::read_to_string(root.join("mode")).unwrap_or_default();
    let mut selected = String::new();
    let mut opened = false;
    let mut calls = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("calls"))
        .unwrap();
    for line in io::stdin().lock().lines() {
        let message: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message["method"].as_str().unwrap();
        let name = message["params"]["name"].as_str().unwrap_or("");
        writeln!(calls, "{generation}:{method}:{name}").unwrap();
        calls.flush().unwrap();
        let mut response = json!({"jsonrpc":"2.0","id":id});
        match method {
            "initialize" => {
                response["result"] = json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"fixture","version":"1"},"capabilities":{"tools":{}}})
            }
            "tools/list" => {
                let tools = [
                    "open_file",
                    "list_files",
                    "use_decompiler",
                    "show_info",
                    "set_comment",
                    "failure",
                    "hang",
                    "malformed",
                    "wrong_id",
                    "large",
                ];
                response["result"] = json!({"tools":tools.iter().map(|name|json!({"name":name,"description":format!("Fixture {name}"),"inputSchema":{"type":"object","properties":{}}})).collect::<Vec<_>>()});
            }
            "tools/call" => {
                let args = &message["params"]["arguments"];
                match name {
                    "list_files" if !opened => {
                        response["error"] = json!({"code":-32611,"message":"Use the open_file method before calling any other method"})
                    }
                    "list_files" => response["result"] = result("fixture file", false),
                    "open_file"
                        if (mode == "handoff" && generation == 1) || mode == "repeat_handoff" =>
                    {
                        response["error"] = json!({"code":-32071,"message":"Verified checkpoint handoff; open not executed"})
                    }
                    "open_file" if mode == "wrong_handoff" => {
                        response["error"] = json!({"code":-32071,"message":"Unexpected handoff"})
                    }
                    "open_file" => {
                        opened = true;
                        response["result"] = result("File opened successfully.", false);
                    }
                    "use_decompiler" => {
                        selected = args["name"].as_str().unwrap_or("").into();
                        response["result"] = result("ok", false);
                    }
                    "show_info" => {
                        response["result"] =
                            result(&format!("{generation}:{opened}:{selected}"), false)
                    }
                    "set_comment" if mode == "mutation_handoff" => {
                        response["error"] = json!({"code":-32071,"message":"Verified checkpoint handoff; open not executed"})
                    }
                    "set_comment" => response["result"] = result("synthetic tool rejection", true),
                    "failure" => {
                        response["error"] =
                            json!({"code":-32602,"message":"invalid fixture parameters"})
                    }
                    "hang" => {
                        std::thread::sleep(Duration::from_secs(30));
                        response["result"] = result("late", false);
                    }
                    "malformed" => {
                        println!("not-json");
                        continue;
                    }
                    "wrong_id" => {
                        response["id"] = json!(999999);
                        response["result"] = result("wrong response", false);
                    }
                    "large" => {
                        println!("{}", "a".repeat(16 * 1024 * 1024 + 1));
                        continue;
                    }
                    _ => response["error"] = json!({"code":-32001,"message":"backend failure"}),
                }
            }
            _ => response["error"] = json!({"code":-32601,"message":"unknown method"}),
        }
        println!("{response}");
        io::stdout().flush().unwrap();
    }
}
