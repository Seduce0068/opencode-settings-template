//! JSON-RPC のディスパッチ。MCP の最小サブセットだけを扱う。

use crate::backend::Backend;
use crate::json::{number, object, string, Value};

pub fn error_response(id: Value, code: i64, message: &str) -> Value {
    object(vec![
        ("jsonrpc", string("2.0")),
        ("id", id),
        (
            "error",
            object(vec![
                ("code", number(code)),
                ("message", string(message.to_string())),
            ]),
        ),
    ])
}

fn ok_response(id: Value, result: Value) -> Value {
    object(vec![
        ("jsonrpc", string("2.0")),
        ("id", id),
        ("result", result),
    ])
}

pub fn handle(request: &Value, backends: &mut [Backend]) -> Option<Value> {
    let method = match request.get("method") {
        Some(Value::String(m)) => m.clone(),
        _ => return None,
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let params = request.get("params").cloned().unwrap_or(Value::Null);

    match method.as_str() {
        "initialize" => {
            let result = object(vec![
                ("protocolVersion", string("2024-11-05")),
                ("capabilities", object(vec![("tools", object(vec![]))])),
                (
                    "serverInfo",
                    object(vec![("name", string("mcp-relay")), ("version", string("0.1.0"))]),
                ),
            ]);
            Some(ok_response(id, result))
        }
        "notifications/initialized" | "notifications/cancelled" => None,
        "ping" => Some(ok_response(id, object(vec![]))),
        "tools/list" => {
            let mut tools = Vec::new();
            for backend in backends.iter() {
                for name in backend.namespaced_tools() {
                    let suffix = name
                        .strip_prefix(&format!("{}__", backend.prefix))
                        .unwrap_or(&name);
                    tools.push(object(vec![
                        ("name", string(name.clone())),
                        (
                            "description",
                            string(format!(
                                "{} の {} を呼ぶ（mcp-relay 経由）",
                                backend.prefix, suffix
                            )),
                        ),
                        (
                            "inputSchema",
                            object(vec![
                                ("type", string("object")),
                                ("properties", object(vec![])),
                            ]),
                        ),
                    ]));
                }
            }
            // Phase 2 のファサード。全ツールを並べずに 2 本から到達できるようにする。
            tools.push(object(vec![
                ("name", string("search_tools")),
                (
                    "description",
                    string("名前の部分一致でツールを探す。prefix でバックエンドを絞れる。"),
                ),
                (
                    "inputSchema",
                    object(vec![
                        ("type", string("object")),
                        (
                            "properties",
                            object(vec![
                                ("query", object(vec![("type", string("string"))])),
                                ("prefix", object(vec![("type", string("string"))])),
                            ]),
                        ),
                        ("required", Value::Array(vec![string("query")])),
                    ]),
                ),
            ]));
            tools.push(object(vec![
                ("name", string("call_tool")),
                (
                    "description",
                    string("search_tools が見つけた名前をそのまま渡して実行する。"),
                ),
                (
                    "inputSchema",
                    object(vec![
                        ("type", string("object")),
                        (
                            "properties",
                            object(vec![
                                ("name", object(vec![("type", string("string"))])),
                                ("arguments", object(vec![("type", string("object"))])),
                            ]),
                        ),
                        ("required", Value::Array(vec![string("name")])),
                    ]),
                ),
            ]));
            Some(ok_response(id, object(vec![("tools", Value::Array(tools))])))
        }
        "search_tools" => {
            let query = match params.get("query") {
                Some(Value::String(q)) => q.to_lowercase(),
                _ => return Some(error_response(id, -32602, "missing query")),
            };
            let only = match params.get("prefix") {
                Some(Value::String(p)) => Some(p.clone()),
                _ => None,
            };
            let mut hits = Vec::new();
            for backend in backends.iter() {
                if let Some(p) = &only {
                    if &backend.prefix != p {
                        continue;
                    }
                }
                for name in backend.namespaced_tools() {
                    if name.to_lowercase().contains(&query) {
                        hits.push(object(vec![
                            ("name", string(name.clone())),
                            ("backend", string(backend.prefix.clone())),
                        ]));
                    }
                }
            }
            Some(ok_response(
                id,
                object(vec![
                    ("total", number(hits.len() as i64)),
                    ("tools", Value::Array(hits)),
                ]),
            ))
        }
        "call_tool" => {
            // search_tools の結果をそのまま渡せる。内部では tools/call と同じ経路。
            dispatch_tools_call(id, &params, backends)
        }
        "tools/call" => dispatch_tools_call(id, &params, backends),
        _ => Some(error_response(id, -32601, "method not found")),
    }
}

/// `tools/call` と `call_tool` の共通経路。
/// 設計ノートの指摘 1 に従い、必ず許可リストを通す。迂回路を作らない。
fn dispatch_tools_call(id: Value, params: &Value, backends: &mut [Backend]) -> Option<Value> {
    let name = match params.get("name") {
        Some(Value::String(n)) => n.clone(),
        _ => return Some(error_response(id, -32602, "missing tool name")),
    };
    let (prefix, tool) = match name.split_once("__") {
        Some(pair) => pair,
        None => {
            return Some(error_response(
                id,
                -32602,
                "tool name needs a namespace prefix",
            ))
        }
    };
    let Some(backend) = backends.iter_mut().find(|b| b.prefix == prefix) else {
        return Some(error_response(id, -32602, "unknown namespace"));
    };
    if !backend.is_allowed(tool) {
        return Some(error_response(id, -32602, "tool not allowed"));
    }

    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| object(vec![]));
    let call = object(vec![
        ("jsonrpc", string("2.0")),
        ("method", string("tools/call")),
        (
            "params",
            object(vec![("name", string(tool)), ("arguments", args)]),
        ),
    ]);

    match backend.send(&call.to_json_string()) {
        Ok(mut response) => {
            if let Value::Object(ref mut entries) = response {
                for entry in entries.iter_mut() {
                    if entry.0 == "id" {
                        entry.1 = id;
                        break;
                    }
                }
            }
            Some(response)
        }
        Err(e) => Some(error_response(id, -32603, &format!("downstream: {e}"))),
    }
}
