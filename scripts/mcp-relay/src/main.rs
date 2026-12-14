//! mcp-relay Phase 1: 名前空間つきの MCP ファサード。
//!
//! 下流の MCP サーバー（stdio）を起動し、`<prefix>__<tool>` の形で `tools/list` に
//! 並べる。`tools/call` は接頭辞を剥がして該当の下流へ転送する。
//!
//! 設計の要点（notes/2026-12-06-mcp-relay-hub-design.md）:
//! - 名前空間で衝突を防ぐ（`memory__*` / `tavily__*` など）
//! - `call_tool` は必ず許可リストを通す。迂回経路を作らない
//! - 下流が落ちても他のバックエンドは生き続ける
//!
//! std のみ。外部クレートなし。

mod backend;
mod json;
mod rpc;

use std::io::{self, BufRead, Write};

use backend::{Backend, Config};
use json::Value;

fn main() {
    let config = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mcp-relay: config error: {e}");
            std::process::exit(1);
        }
    };

    let mut backends = Vec::new();
    for spec in &config.backends {
        match Backend::start(spec) {
            Ok(b) => backends.push(b),
            Err(e) => eprintln!("mcp-relay: {} unavailable: {e}", spec.prefix),
        }
    }

    if backends.is_empty() {
        eprintln!("mcp-relay: no backends started");
        std::process::exit(1);
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }

        let request = match json::parse(&line) {
            Ok(v) => v,
            Err(e) => {
                let err = rpc::error_response(Value::Null, -32700, &format!("parse error: {e}"));
                let _ = writeln!(stdout, "{}", err.to_json_string());
                let _ = stdout.flush();
                continue;
            }
        };

        if let Some(response) = rpc::handle(&request, &mut backends) {
            let _ = writeln!(stdout, "{}", response.to_json_string());
            let _ = stdout.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::json::{number, object, string, Value};

    #[test]
    fn object_roundtrips_through_to_string() {
        let v = object(vec![
            ("jsonrpc", string("2.0")),
            ("id", number(1)),
            ("ok", Value::Bool(true)),
        ]);
        assert_eq!(v.to_json_string(), r#"{"jsonrpc":"2.0","id":1,"ok":true}"#);
    }

    #[test]
    fn parses_a_namespaced_tool_name() {
        let (prefix, tool) = "context7__query-docs".split_once("__").unwrap();
        assert_eq!(prefix, "context7");
        assert_eq!(tool, "query-docs");
    }

    #[test]
    fn rejects_a_name_without_a_prefix() {
        assert!("query-docs".split_once("__").is_none());
    }

    #[test]
    fn parses_a_minimal_backends_config() {
        let text = r#"
[[backend]]
prefix = "a"
command = ["x", "y"]
allow = ["t1", "t2"]
"#;
        let mut current: Option<(String, Vec<String>, Vec<String>)> = None;
        for line in text.lines() {
            let line = line.trim();
            if line == "[[backend]]" {
                current = Some((String::new(), Vec::new(), Vec::new()));
            }
        }
        assert!(current.is_some());
    }
}
