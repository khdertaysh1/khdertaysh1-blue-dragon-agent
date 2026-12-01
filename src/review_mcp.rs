//! Stdio MCP adapter for pure transformations of caller-supplied JSON.
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn handle(packet: Value, initialized: &mut bool) -> Option<Value> {
    let id = &packet["id"];
    if packet["jsonrpc"] != "2.0" || !packet["method"].is_string() {
        return Some(error(id, -32600, "Invalid request"));
    }
    packet.get("id")?;
    let params = &packet["params"];
    let result = match packet["method"].as_str()? {
        "initialize" => {
            *initialized = true;
            json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"blue-dragon-workspace-review","version":env!("BLUE_DRAGON_PUBLIC_VERSION")}})
        }
        "ping" => json!({}),
        _ if !*initialized => return Some(error(id, -32002, "Initialize the server first")),
        "tools/list" => json!({"tools":[
            {"name":"compare_openapi","description":"Compare inline HTTP operations in two supplied OpenAPI JSON documents","inputSchema":{"type":"object","properties":{"before":{"type":"object"},"after":{"type":"object"}},"required":["before","after"]}},
            {"name":"plan_dependencies","description":"Validate task dependencies and compute ready tasks without executing them","inputSchema":{"type":"object","properties":{"tasks":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"depends_on":{"type":"array","items":{"type":"string"}},"completed":{"type":"boolean"}},"required":["id"]}}},"required":["tasks"]}}
        ]}),
        "tools/call" => {
            let args = &params["arguments"];
            let value = match params["name"].as_str() {
                Some("compare_openapi") => {
                    crate::workspace_review::compare(&args["before"], &args["after"])
                }
                Some("plan_dependencies") => {
                    crate::workspace_review::schedule(args["tasks"].clone())
                }
                _ => return Some(error(id, -32602, "Unknown tool")),
            };
            let (is_error, text) = match value {
                Ok(v) => (false, v.to_string()),
                Err(e) => (true, e.to_string()),
            };
            json!({"content":[{"type":"text","text":text}],"isError":is_error})
        }
        _ => return Some(error(id, -32601, "Unknown method")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub fn serve(mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    const LIMIT: usize = 1024 * 1024;
    let mut initialized = false;
    loop {
        let mut frame = Vec::new();
        let size = (&mut input)
            .take((LIMIT + 1) as u64)
            .read_until(b'\n', &mut frame)?;
        if size == 0 {
            return Ok(());
        }
        ensure!(size <= LIMIT, "MCP frame exceeds 1 MiB");
        let response = match serde_json::from_slice(&frame) {
            Ok(packet) => handle(packet, &mut initialized),
            Err(_) => Some(error(&Value::Null, -32700, "Invalid JSON")),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}
