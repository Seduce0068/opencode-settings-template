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

fn relay_tool_object(prefix: &str, suffix: &str, def: Option<&Value>) -> Value {
    let description = def
        .and_then(|d| d.get("description"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| format!("{} の {} を呼ぶ（mcp-relay 経由）", prefix, suffix));
    let input_schema = def
        .and_then(|d| d.get("inputSchema"))
        .cloned()
        .unwrap_or_else(|| {
            object(vec![
                ("type", string("object")),
                ("properties", object(vec![])),
            ])
        });
    object(vec![
        ("name", string(format!("{prefix}__{suffix}"))),
        ("description", string(description)),
        ("inputSchema", input_schema),
    ])
}

fn search_hit_object(prefix: &str, namespaced_name: &str, def: Option<&Value>) -> Value {
    let mut hit = vec![
        ("name", string(namespaced_name.to_string())),
        ("backend", string(prefix.to_string())),
    ];
    if let Some(Value::String(description)) = def.and_then(|d| d.get("description")) {
        hit.push(("description", string(description.clone())));
    }
    object(hit)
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
                    object(vec![
                        ("name", string("mcp-relay")),
                        ("version", string("0.1.0")),
                    ]),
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
                    if !backend.is_allowed(suffix) {
                        continue;
                    }
                    tools.push(relay_tool_object(
                        &backend.prefix,
                        suffix,
                        backend.tool_def(suffix),
                    ));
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
            Some(ok_response(
                id,
                object(vec![("tools", Value::Array(tools))]),
            ))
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
                    let suffix = name
                        .strip_prefix(&format!("{}__", backend.prefix))
                        .unwrap_or(&name);
                    if !backend.is_allowed(suffix) {
                        continue;
                    }
                    if name.to_lowercase().contains(&query) {
                        hits.push(search_hit_object(
                            &backend.prefix,
                            &name,
                            backend.tool_def(suffix),
                        ));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_tool_object_passes_through_schema_and_description() {
        let def = crate::json::parse(
            r#"{"name":"echo","description":"downstream desc","inputSchema":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}}"#,
        )
        .unwrap();
        let obj = relay_tool_object("fake", "echo", Some(&def));
        assert_eq!(obj.get("name"), Some(&string("fake__echo")));
        assert_eq!(obj.get("description"), Some(&string("downstream desc")));
        let schema = obj.get("inputSchema").unwrap();
        assert_eq!(
            schema.get("required"),
            Some(&Value::Array(vec![string("x")]))
        );
    }

    #[test]
    fn search_hit_object_includes_description_when_present() {
        let def = crate::json::parse(r#"{"name":"echo","description":"downstream desc"}"#).unwrap();
        let hit = search_hit_object("fake", "fake__echo", Some(&def));
        assert_eq!(hit.get("name"), Some(&string("fake__echo")));
        assert_eq!(hit.get("description"), Some(&string("downstream desc")));
        let bare = search_hit_object("fake", "fake__echo", None);
        assert_eq!(bare.get("description"), None);
    }

    #[test]
    fn relay_tool_object_falls_back_without_definition() {
        let obj = relay_tool_object("fake", "echo", None);
        assert_eq!(obj.get("name"), Some(&string("fake__echo")));
        assert!(
            matches!(obj.get("description"), Some(Value::String(s)) if s.contains("mcp-relay 経由"))
        );
        assert_eq!(
            obj.get("inputSchema").and_then(|s| s.get("properties")),
            Some(&object(vec![]))
        );
    }

    fn backend_with_allow(allow: &[&str]) -> Backend {
        let spec = crate::backend::Spec {
            prefix: "fake".to_string(),
            command: vec!["true".to_string()],
            allow: allow.iter().map(|s| s.to_string()).collect(),
        };
        let mut backend = Backend::start(&spec).expect("start fake backend");
        backend.tools = vec!["echo".to_string(), "secret".to_string()];
        backend
    }

    fn request(method: &str, params: Value) -> Value {
        object(vec![
            ("jsonrpc", string("2.0")),
            ("id", number(1)),
            ("method", string(method)),
            ("params", params),
        ])
    }

    fn result_tool_names(response: &Value) -> Vec<String> {
        let Some(Value::Array(items)) = response
            .get("result")
            .and_then(|result| result.get("tools"))
        else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| match item.get("name") {
                Some(Value::String(name)) => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn tools_list_omits_tools_outside_allow_list() {
        let mut backends = vec![backend_with_allow(&["echo"])];
        let response = handle(&request("tools/list", object(vec![])), &mut backends).unwrap();
        let names = result_tool_names(&response);
        assert!(names.iter().any(|name| name == "fake__echo"));
        assert!(!names.iter().any(|name| name == "fake__secret"));
    }

    #[test]
    fn search_tools_omits_tools_outside_allow_list() {
        let mut backends = vec![backend_with_allow(&["echo"])];
        let params = object(vec![("query", string("fake__"))]);
        let response = handle(&request("search_tools", params), &mut backends).unwrap();
        let names = result_tool_names(&response);
        assert!(names.iter().any(|name| name == "fake__echo"));
        assert!(!names.iter().any(|name| name == "fake__secret"));
    }

    #[test]
    fn dispatch_rejects_tool_outside_allow_list() {
        let mut backends = vec![backend_with_allow(&["echo"])];
        let params = object(vec![
            ("name", string("fake__secret")),
            ("arguments", object(vec![])),
        ]);
        let response = handle(&request("tools/call", params), &mut backends).unwrap();
        let error = response.get("error").expect("tool not allowed error");
        assert_eq!(error.get("message"), Some(&string("tool not allowed")));
    }
}
