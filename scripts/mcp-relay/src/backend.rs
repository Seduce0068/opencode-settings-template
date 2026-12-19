//! 下流 MCP サーバー（stdio）の起動と 1 往復のやり取り。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use crate::json::Value;

static NEXT_ID: AtomicI64 = AtomicI64::new(1);

#[derive(Debug, Clone)]
pub struct Spec {
    pub prefix: String,
    pub command: Vec<String>,
    /// 空なら全ツールを許可する。非空ならここに載る接尾辞だけ通す。
    pub allow: Vec<String>,
}

pub struct Config {
    pub backends: Vec<Spec>,
}

impl Config {
    /// `~/.config/mcp-relay/backends.toml` を読む。
    /// 形式は最小限: `[[backend]]` の繰り返し。
    pub fn load() -> Result<Config, String> {
        let path = home_dir()?.join(".config/mcp-relay/backends.toml");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut backends = Vec::new();
        let mut current: Option<Spec> = None;
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line == "[[backend]]" {
                if let Some(spec) = current.take() {
                    backends.push(spec);
                }
                current = Some(Spec {
                    prefix: String::new(),
                    command: Vec::new(),
                    allow: Vec::new(),
                });
                continue;
            }
            let Some(spec) = current.as_mut() else {
                continue;
            };
            if let Some(v) = strip_value(line, "prefix") {
                spec.prefix = unquote(v);
            } else if let Some(v) = strip_value(line, "command") {
                spec.command = parse_array(v).into_iter().map(|s| unquote(&s)).collect();
            } else if let Some(v) = strip_value(line, "allow") {
                spec.allow = parse_array(v).into_iter().map(|s| unquote(&s)).collect();
            }
        }
        if let Some(spec) = current.take() {
            backends.push(spec);
        }
        backends.retain(|b| !b.prefix.is_empty() && !b.command.is_empty());
        Ok(Config { backends })
    }
}

fn strip_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?;
    Some(rest.trim_start().strip_prefix('=')?.trim())
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').trim_matches('\'').to_string()
}

fn parse_array(s: &str) -> Vec<String> {
    let inner = s.trim().trim_start_matches('[').trim_end_matches(']');
    inner
        .split(',')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(|p| p.to_string())
        .collect()
}

fn home_dir() -> Result<std::path::PathBuf, String> {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_string())
}

/// 1 つの下流。`call` は 1 リクエスト 1 レスポンスで同期化する。
pub struct Backend {
    pub prefix: String,
    pub allow: Vec<String>,
    stdin: Mutex<ChildStdin>,
    stdout: Mutex<BufReader<ChildStdout>>,
    _child: Mutex<Child>,
    pub tools: Vec<String>,
    pub tool_defs: Vec<Value>,
}

impl Backend {
    pub fn start(spec: &Spec) -> Result<Backend, String> {
        let mut parts = spec.command.iter();
        let program = parts.next().ok_or("empty command")?;
        let mut child = Command::new(program)
            .args(parts)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn {program}: {e}"))?;

        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;

        let mut backend = Backend {
            prefix: spec.prefix.clone(),
            allow: spec.allow.clone(),
            stdin: Mutex::new(stdin),
            stdout: Mutex::new(BufReader::new(stdout)),
            _child: Mutex::new(child),
            tools: Vec::new(),
            tool_defs: Vec::new(),
        };

        // initialize → initialized → tools/list
        let _ = backend.send(&serde_free_request(
            1,
            "initialize",
            r#"{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"mcp-relay","version":"0.1.0"}}"#,
        ));
        let _ = backend.send_notification("notifications/initialized", "{}");
        if let Ok(resp) = backend.send(&serde_free_request(3, "tools/list", "{}")) {
            backend.tools = extract_tool_names(&resp);
            backend.tool_defs = extract_tool_defs(&resp);
        }

        Ok(backend)
    }

    /// 名前空間つきのツール名を返す。
    pub fn namespaced_tools(&self) -> Vec<String> {
        self.tools
            .iter()
            .map(|t| format!("{}__{}", self.prefix, t))
            .collect()
    }

    /// 名前（接尾辞）で下流ツール定義を引く。無ければ None。
    pub fn tool_def(&self, suffix: &str) -> Option<&Value> {
        self.tool_defs
            .iter()
            .find(|def| matches!(def.get("name"), Some(Value::String(name)) if name == suffix))
    }

    /// 接尾辞が許可リストを通るか。
    pub fn is_allowed(&self, tool: &str) -> bool {
        if self.allow.is_empty() {
            return self.tools.iter().any(|t| t == tool);
        }
        self.allow.iter().any(|a| a == tool)
    }

    /// 下流へ 1 往復。id は衝突しないよう内部で振る。
    pub fn send(&mut self, request: &str) -> Result<Value, String> {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let line = inject_id(request, id);

        {
            let mut stdin = self.stdin.lock().map_err(|_| "stdin poisoned")?;
            stdin
                .write_all(line.as_bytes())
                .and_then(|_| stdin.write_all(b"\n"))
                .and_then(|_| stdin.flush())
                .map_err(|e| format!("write: {e}"))?;
        }

        let mut stdout = self.stdout.lock().map_err(|_| "stdout poisoned")?;
        loop {
            let mut buf = String::new();
            let n = stdout
                .read_line(&mut buf)
                .map_err(|e| format!("read: {e}"))?;
            if n == 0 {
                return Err("downstream closed".into());
            }
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            let value = crate::json::parse(trimmed)?;
            // 通知や別 id の応答は読み飛ばす
            if value.get("id").map(|v| v.to_json_string()) == Some(id.to_string()) {
                return Ok(value);
            }
        }
    }

    /// 通知は id を付けず、応答も読まない（MCPの通知は応答対象外）。
    pub fn send_notification(&mut self, method: &str, params: &str) -> Result<(), String> {
        let line = notification_line(method, params);
        let mut stdin = self.stdin.lock().map_err(|_| "stdin poisoned")?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("write: {e}"))
    }
}

fn notification_line(method: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":{params}}}"#)
}

fn serde_free_request(id: i64, method: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#)
}

/// 既存の id を内部 id に差し替える。id が無ければ付ける。
fn inject_id(request: &str, id: i64) -> String {
    let trimmed = request.trim();
    if let Ok(Value::Object(mut entries)) = crate::json::parse(trimmed) {
        if let Some(entry) = entries.iter_mut().find(|e| e.0 == "id") {
            entry.1 = crate::json::number(id);
        } else {
            entries.insert(0, ("id".to_string(), crate::json::number(id)));
        }
        return Value::Object(entries).to_json_string();
    }
    trimmed.to_string()
}

fn extract_tool_defs(response: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(result) = response.get("result") else {
        return out;
    };
    let Some(tools) = result.get("tools") else {
        return out;
    };
    if let Value::Array(items) = tools {
        for item in items {
            if matches!(item.get("name"), Some(Value::String(_))) {
                out.push(item.clone());
            }
        }
    }
    out
}

fn extract_tool_names(response: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(result) = response.get("result") else {
        return out;
    };
    let Some(tools) = result.get("tools") else {
        return out;
    };
    if let Value::Array(items) = tools {
        for item in items {
            if let Some(Value::String(s)) = item.get("name") {
                out.push(s.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn extract_tool_defs_keeps_full_objects() {
        let resp = crate::json::parse(
            r#"{"result":{"tools":[{"name":"echo","description":"d","inputSchema":{"type":"object","properties":{"x":{"type":"string"}}}}]}}"#,
        )
        .unwrap();
        let defs = super::extract_tool_defs(&resp);
        assert_eq!(defs.len(), 1);
        assert_eq!(
            defs[0].get("description"),
            Some(&crate::json::Value::String("d".to_string()))
        );
    }

    #[test]
    fn notification_line_has_no_id() {
        let line = super::notification_line("notifications/initialized", "{}");
        assert_eq!(
            line,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#
        );
        assert!(!line.contains("\"id\""));
    }
}
