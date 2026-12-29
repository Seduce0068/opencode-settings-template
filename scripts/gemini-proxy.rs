#!/usr/bin/env rust-script
//! Route a prompt to the right Gemini surface.
//!
//! Surfaces:
//!   api          Gemini API (AI Studio key). Good for cheap, repeatable text.
//!   antigravity  Local Antigravity CLI (`agy -p`). Allowed as a tool/subagent.
//!   colab        Colab's bundled `agy`. Needs a human sign-in per runtime.
//!   app          Gemini app. Human relay only; no API, no automation.
//!
//! The proxy never extracts OAuth tokens. For `app` and `colab` it writes a
//! batch file and copies the prompt to the clipboard, like a meat prompt proxy.
//!
//! Usage:
//!   gemini-proxy route "prompt"
//!   gemini-proxy run --route auto --profile review "prompt"
//!   gemini-proxy run --route antigravity --cwd ~/repo "prompt"
//!   gemini-proxy run --route api --model gemini-3.6-flash "prompt"
//!   gemini-proxy relay --surface app "prompt"
//!   gemini-proxy save 20261205-... answer.txt
//!   gemini-proxy list
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! [dependencies]
//! serde_json = { version = "1", features = ["preserve_order"] }
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use serde_json::Value;
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const DEFAULT_MODELS: &[&str] = &[
    "gemini-2.5-flash-lite",
    "gemini-3.6-flash",
    "gemini-4-hydrogen",
    "gemini-3.8-flash",
];
const RESPONSE_MARK: &str = "## Response";

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// fnox(age) から GEMINI_API_KEY を取得する（値は出力しない）。
fn fnox_get(name: &str) -> Option<String> {
    let fnox = home().join(".local/share/mise/shims/fnox");
    let config = home().join(".config/fnox/config.toml");
    let output = Command::new(fnox)
        .args(["-c", &config.to_string_lossy(), "get", name])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn store_dir() -> PathBuf {
    match env::var("GEMINI_PROXY_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => home().join(".local/share/gemini-proxy"),
    }
}

fn profiles() -> BTreeMap<&'static str, &'static str> {
    let mut m = BTreeMap::new();
    m.insert("none", "");
    m.insert(
        "review",
        "You are a strict code reviewer. Prioritize correctness, security, and failure modes over style. \
         Cite files and lines when the context provides them. Output findings ordered by severity, \
         then open questions. Do not invent code that is not in the context.",
    );
    m.insert(
        "research",
        "You are a research assistant. Separate facts, inferences, and unknowns. Give source URLs with \
         dates when you have them. If a source is missing, say so instead of guessing. Prefer primary \
         sources over summaries.",
    );
    m.insert(
        "writing",
        "You write concise Japanese technical documents. Preserve the user's meaning and constraints. \
         Avoid decoration, vague subjects, and copied marketing tone. Use headings and tables only when \
         they make the content easier to scan.",
    );
    m.insert(
        "plan",
        "You produce an implementation plan. List assumptions, ordered steps, risks, rollback, and how to \
         verify each step. Do not write production code unless the user asks for it.",
    );
    m.insert(
        "extract",
        "Return only JSON that matches the requested schema. No prose outside the JSON. If a value is \
         unknown, use null rather than guessing.",
    );
    m.insert(
        "orchestrator",
        "You are the orchestrator. Decompose the goal into independent work packages. For each package, \
         state the worker (free-explore, nvidia-fast, amd-long-context, Antigravity, Colab, or a human), \
         the inputs, the expected output, and how to verify it. Keep the plan minimal and ordered. \
         Do not write production code. Call out assumptions and the first failing check.",
    );
    m
}

fn slug(text: &str, limit: usize) -> String {
    let lower = text.to_lowercase();
    let mut out = String::new();
    for c in lower.chars() {
        if c.is_alphanumeric() || c == '_' || c == '-' || c.is_whitespace() {
            out.push(c);
        }
    }
    let trimmed = out.trim();
    let mut res = String::new();
    let mut prev_sep = false;
    for c in trimmed.chars() {
        if c.is_whitespace() || c == '_' {
            if !prev_sep {
                res.push('-');
            }
            prev_sep = true;
        } else {
            res.push(c);
            prev_sep = false;
        }
    }
    let res = res.trim_matches('-');
    let truncated: String = res.chars().take(limit).collect();
    let truncated = truncated.trim_matches('-');
    if truncated.is_empty() {
        "prompt".to_string()
    } else {
        truncated.to_string()
    }
}

fn expanduser(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().to_string();
    if s == "~" {
        return home();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return home().join(rest);
    }
    p
}

fn command_exists(name: &str) -> bool {
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            let full = dir.join(name);
            if full.is_file() {
                return true;
            }
        }
    }
    false
}

fn copy_to_clipboard(text: &str) -> String {
    let candidates: &[&[&str]] = &[
        &["wl-copy"],
        &["xclip", "-selection", "clipboard"],
        &["xsel", "--clipboard", "--input"],
    ];
    for command in candidates {
        if !command_exists(command[0]) {
            continue;
        }
        let mut child = match Command::new(command[0])
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => continue,
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        match child.wait() {
            Ok(status) if status.success() => return command[0].to_string(),
            _ => continue,
        }
    }
    String::new()
}

fn open_url(url: &str) -> bool {
    if !command_exists("xdg-open") {
        return false;
    }
    Command::new("xdg-open")
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn api_keys() -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    if let Some(k) = fnox_get("GEMINI_API_KEY") {
        keys.push(k);
    }
    let env_key = env::var("GEMINI_API_KEY").unwrap_or_default();
    let env_key = env_key.trim().trim_start_matches('\u{feff}').to_string();
    if !env_key.is_empty() && !keys.contains(&env_key) {
        keys.push(env_key);
    }
    keys
}

fn log_run(record: &Value) {
    let store = store_dir();
    let _ = fs::create_dir_all(&store);
    let compact = serde_json::to_string(record).unwrap_or_default();
    let line = py_json(&compact);
    let path = store.join("runs.jsonl");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", line);
    }
}

fn now_iso() -> String {
    Command::new("date")
        .arg("+%Y-%m-%dT%H:%M:%S%:z")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn stamp_now() -> String {
    Command::new("date")
        .arg("+%Y%m%d-%H%M%S")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn recommend(prompt: &str, confidential: bool) -> (String, String) {
    let text = prompt.to_lowercase();
    if confidential {
        return (
            "api".to_string(),
            "機密扱い。有料の Gemini API か、データ管理を確認した surface だけを使う".to_string(),
        );
    }
    let colab_words = [
        "colab", "notebook", ".ipynb", "gpu", "tpu", "kaggle", "dataset",
    ];
    for w in &colab_words {
        if text.contains(w) {
            return (
                "colab".to_string(),
                "Colab のノートブックと GPU が前提。ランタイム内の agy が向く".to_string(),
            );
        }
    }
    let code_words = [
        "repo",
        "repository",
        "codebase",
        "git",
        "test",
        "build",
        "typescript",
        "rust",
        "コード",
        "ファイル",
        "リポジトリ",
        "テスト",
        "実装",
        "修正",
        "デバッグ",
        "ビルド",
        "依存",
    ];
    for w in &code_words {
        if text.contains(w) {
            return (
                "antigravity".to_string(),
                "ローカルのファイルとコマンドを見る必要がある。agy をサブエージェントとして使う"
                    .to_string(),
            );
        }
    }
    let web_words = [
        "最新",
        "ニュース",
        "調べ",
        "検索",
        "web",
        "比較",
        "市場",
        "出典",
    ];
    for w in &web_words {
        if text.contains(w) {
            return (
                "task".to_string(),
                "Web 参照と調査。Gemini アプリの Task + Gemini 4 Neon に渡す".to_string(),
            );
        }
    }
    (
        "api".to_string(),
        "短いテキスト処理。API が最も再現性が高い".to_string(),
    )
}

#[derive(Debug)]
struct ApiResult {
    text: String,
    model: String,
    usage: Value,
    latency: f64,
    finish: Option<String>,
}

#[derive(Debug)]
struct ApiError {
    code: i32,
    message: String,
}

/// Deletes a temporary file when it goes out of scope.
struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Writes `payload` to a fresh 0600 file. `create_new` fails instead of
/// following a pre-existing symlink at the generated path.
fn create_secure_temp_payload(payload: &str) -> Result<TempFileGuard, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let path = env::temp_dir().join(format!("gemini-proxy-req-{pid}-{nanos}.json"));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)
        .map_err(|e| format!("failed to create temp payload {}: {e}", path.display()))?;
    file.write_all(payload.as_bytes())
        .map_err(|e| format!("failed to write temp payload: {e}"))?;
    Ok(TempFileGuard { path })
}

fn escape_curl_cfg(s: &str) -> Result<String, String> {
    if s.contains('\n') || s.contains('\r') || s.contains('\0') {
        return Err("control character not allowed in curl config value".to_string());
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    Ok(out)
}

/// curl argv. The API key and the prompt body are passed via `-K -` (stdin)
/// and a 0600 file, so they never appear in the process argument list.
fn curl_args(timeout: f64) -> Vec<String> {
    vec![
        "-q".to_string(),
        "-sS".to_string(),
        "--max-time".to_string(),
        format!("{timeout}"),
        "-w".to_string(),
        "\n%{http_code}".to_string(),
        "-K".to_string(),
        "-".to_string(),
    ]
}

fn build_curl_config(url: &str, key: &str, payload_path: &Path) -> Result<String, String> {
    let url_esc = escape_curl_cfg(url)?;
    let key_esc = escape_curl_cfg(key)?;
    let path_str = payload_path
        .to_str()
        .ok_or_else(|| "non-utf8 temp payload path".to_string())?;
    let data_esc = escape_curl_cfg(&format!("@{path_str}"))?;
    Ok(format!(
        "url = \"{url_esc}\"\n\
         request = \"POST\"\n\
         header = \"x-goog-api-key: {key_esc}\"\n\
         header = \"Content-Type: application/json\"\n\
         header = \"User-Agent: gemini-proxy/1.0\"\n\
         data-binary = \"{data_esc}\"\n"
    ))
}

fn call_api(
    prompt: &str,
    model: &str,
    profile: &str,
    max_tokens: i64,
    key: &str,
    timeout: f64,
) -> Result<ApiResult, ApiError> {
    let mut body = serde_json::json!({
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": {"maxOutputTokens": max_tokens, "temperature": 0.2},
    });
    if !profile.is_empty() {
        body["systemInstruction"] = serde_json::json!({"parts": [{"text": profile}]});
    }
    let body_str = serde_json::to_string(&body).unwrap_or_default();
    let url = format!("{}/{}:generateContent", API_BASE, model);
    let started = Instant::now();
    let payload_file =
        create_secure_temp_payload(&body_str).map_err(|message| ApiError { code: 0, message })?;
    let curl_cfg = build_curl_config(&url, key, &payload_file.path)
        .map_err(|message| ApiError { code: 0, message })?;
    let child = Command::new("curl")
        .args(curl_args(timeout))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(o) => o,
        Err(e) => {
            return Err(ApiError {
                code: 0,
                message: e.to_string(),
            })
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(e) = stdin.write_all(curl_cfg.as_bytes()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ApiError {
                code: 0,
                message: e.to_string(),
            });
        }
    }
    let output = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => {
            return Err(ApiError {
                code: 0,
                message: e.to_string(),
            })
        }
    };
    let combined = String::from_utf8_lossy(&output.stdout).into_owned();
    let (payload_str, code) = match combined.rsplit_once('\n') {
        Some((body, code_str)) => (
            body.to_string(),
            code_str.trim().parse::<i32>().unwrap_or(0),
        ),
        None => (String::new(), 0),
    };
    if code >= 400 {
        let detail = payload_str.clone();
        let message = (|| {
            if let Ok(v) = serde_json::from_str::<Value>(&detail) {
                if let Some(m) = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    return m.to_string();
                }
            }
            detail.clone()
        })();
        return Err(ApiError { code, message });
    }
    if !output.status.success() && code == 0 {
        return Err(ApiError {
            code: 0,
            message: String::from_utf8_lossy(&output.stderr).to_string(),
        });
    }
    let payload: Value = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
    let elapsed = started.elapsed().as_secs_f64();
    let candidates = payload
        .get("candidates")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    let first = candidates.first().cloned().unwrap_or(Value::Null);
    let content = first.get("content").cloned().unwrap_or(Value::Null);
    let parts = content
        .get("parts")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    let mut text = String::new();
    for part in &parts {
        if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
            text.push_str(t);
        }
    }
    let text = text.trim().to_string();
    let model_version = payload
        .get("modelVersion")
        .and_then(|m| m.as_str())
        .unwrap_or(model)
        .to_string();
    let usage = payload.get("usageMetadata").cloned().unwrap_or(Value::Null);
    let finish = first
        .get("finishReason")
        .and_then(|f| f.as_str())
        .map(|s| s.to_string());
    Ok(ApiResult {
        text,
        model: model_version,
        usage,
        latency: (elapsed * 100.0).round() / 100.0,
        finish,
    })
}

fn run_api(
    prompt: &str,
    models: &[String],
    profile: &str,
    max_tokens: i64,
    timeout: f64,
    json_out: bool,
) -> i32 {
    let keys = api_keys();
    if keys.is_empty() {
        eprintln!("gemini-proxy: GEMINI_API_KEY is not set in fnox (age) or environment");
        return 2;
    }
    let mut errors: Vec<String> = Vec::new();
    for (key_index, key) in keys.iter().enumerate() {
        for model in models {
            match call_api(prompt, model, profile, max_tokens, key, timeout) {
                Ok(result) => {
                    if result.text.is_empty() {
                        eprintln!(
                            "gemini-proxy: empty response ({})",
                            result.finish.clone().unwrap_or_default()
                        );
                        return 1;
                    }
                    if json_out {
                        let mut obj = serde_json::json!({"route": "api"});
                        obj["text"] = Value::String(result.text.clone());
                        obj["model"] = Value::String(result.model.clone());
                        obj["usage"] = result.usage.clone();
                        obj["latency"] = serde_json::json!(result.latency);
                        obj["finish"] = result
                            .finish
                            .clone()
                            .map(Value::String)
                            .unwrap_or(Value::Null);
                        let compact = serde_json::to_string(&obj).unwrap_or_default();
                        println!("{}", py_json(&compact));
                    } else {
                        println!("{}", result.text);
                        let usage = &result.usage;
                        eprintln!(
                            "[gemini-proxy] api {} {}s in={} out={}",
                            result.model,
                            result.latency,
                            usage
                                .get("promptTokenCount")
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "?".to_string()),
                            usage
                                .get("candidatesTokenCount")
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "?".to_string())
                        );
                    }
                    let record = serde_json::json!({
                        "at": now_iso(),
                        "route": "api",
                        "model": result.model,
                        "latency": result.latency,
                        "usage": result.usage,
                        "chars": prompt.chars().count(),
                    });
                    log_run(&record);
                    return 0;
                }
                Err(err) => {
                    errors.push(format!(
                        "key{}/{}: HTTP {} {}",
                        key_index + 1,
                        model,
                        err.code,
                        &err.message.chars().take(160).collect::<String>()
                    ));
                    if err.code == 400 && err.message.contains("API key not valid") {
                        break;
                    }
                    if err.code == 400 || err.code == 401 || err.code == 403 {
                        return 1;
                    }
                    continue;
                }
            }
        }
    }
    eprintln!(
        "gemini-proxy: all API models failed:\n  {}",
        errors.join("\n  ")
    );
    1
}

fn run_antigravity(
    prompt: &str,
    model: Option<&str>,
    effort: Option<&str>,
    cwd: Option<&str>,
    timeout: f64,
    unsafe_flag: bool,
    json_out: bool,
) -> i32 {
    if !command_exists("agy") {
        eprintln!("gemini-proxy: agy is not installed");
        return 2;
    }
    let mut command = Command::new("agy");
    command.args([
        "-p",
        prompt,
        "--output-format",
        "json",
        "--print-timeout",
        &format!("{}s", timeout as i64),
    ]);
    if let Some(m) = model {
        command.args(["--model", m]);
    }
    if let Some(e) = effort {
        command.args(["--effort", e]);
    }
    if unsafe_flag {
        command.arg("--dangerously-skip-permissions");
    }
    if let Some(c) = cwd {
        command.current_dir(expanduser(PathBuf::from(c)));
    }
    let started = Instant::now();
    let completed = command.output();
    let completed = match completed {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gemini-proxy: {}", e);
            return 1;
        }
    };
    let elapsed = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    if !completed.status.success() {
        let detail = {
            let stderr = String::from_utf8_lossy(&completed.stderr).to_string();
            let stdout = String::from_utf8_lossy(&completed.stdout).to_string();
            let s = if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            };
            s.trim().to_string()
        };
        let detail = if detail.chars().count() > 500 {
            detail
                .chars()
                .rev()
                .take(500)
                .collect::<String>()
                .chars()
                .rev()
                .collect()
        } else {
            detail
        };
        let mut hint = String::new();
        if detail.to_lowercase().contains("sign in") {
            hint = "\n  hint: run `agy` once in a terminal and sign in".to_string();
        }
        eprintln!(
            "gemini-proxy: agy exited {}: {}{}",
            completed.status.code().unwrap_or(-1),
            detail,
            hint
        );
        return 1;
    }
    let raw = String::from_utf8_lossy(&completed.stdout)
        .trim()
        .to_string();
    let payload: Value =
        serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({"response": raw}));
    let text = payload
        .get("response")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        eprintln!("gemini-proxy: agy returned an empty response");
        return 1;
    }
    if json_out {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "route".to_string(),
            Value::String("antigravity".to_string()),
        );
        obj.insert("latency".to_string(), serde_json::json!(elapsed));
        if let Value::Object(m) = payload.clone() {
            for (k, v) in m {
                obj.insert(k, v);
            }
        }
        let compact = serde_json::to_string(&Value::Object(obj)).unwrap_or_default();
        println!("{}", py_json(&compact));
    } else {
        println!("{}", text);
        let usage = payload.get("usage").cloned().unwrap_or(Value::Null);
        let duration = payload
            .get("duration_seconds")
            .map(|v| v.to_string())
            .unwrap_or_else(|| elapsed.to_string());
        eprintln!(
            "[gemini-proxy] antigravity {}s in={} out={}",
            duration,
            usage
                .get("input_tokens")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string()),
            usage
                .get("output_tokens")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string())
        );
    }
    let record = serde_json::json!({
        "at": now_iso(),
        "route": "antigravity",
        "latency": elapsed,
        "usage": payload.get("usage").cloned().unwrap_or(Value::Null),
        "chars": prompt.chars().count(),
        "model": model.unwrap_or(""),
    });
    log_run(&record);
    0
}

fn create_relay(
    surface: &str,
    prompt: &str,
    profile: &str,
    open_window: bool,
    clipboard: bool,
) -> i32 {
    let store = store_dir();
    let _ = fs::create_dir_all(&store);
    let stamp = stamp_now();
    let path = store.join(format!("{}-{}-{}.md", stamp, surface, slug(prompt, 40)));
    let model = if surface == "task" {
        "Gemini 4 Neon"
    } else {
        ""
    };
    let instruction = profiles().get(profile).copied().unwrap_or("").to_string();
    let content = format!(
        "# Gemini relay {} {}\n\n- surface: {}\n{}- profile: {}\n- copied: {}\n- created: {}\n\n{}## Prompt\n\n{}\n",
        surface,
        stamp,
        surface,
        if model.is_empty() {
            String::new()
        } else {
            format!("- model: {}\n", model)
        },
        if profile.is_empty() { "none" } else { profile },
        if clipboard { "yes" } else { "no" },
        now_iso(),
        if instruction.is_empty() {
            String::new()
        } else {
            format!("## System instruction\n\n{}\n\n", instruction)
        },
        prompt,
    );
    if let Err(e) = fs::write(&path, content.as_bytes()) {
        eprintln!("gemini-proxy: {}", e);
        return 1;
    }
    let clipboard_text = if instruction.is_empty() {
        prompt.to_string()
    } else {
        format!("{}\n\n{}", instruction, prompt)
    };
    let copied = if clipboard {
        copy_to_clipboard(&clipboard_text)
    } else {
        String::new()
    };
    let mut opened = false;
    if open_window {
        let url = if surface == "colab" {
            "https://colab.research.google.com/"
        } else {
            "https://gemini.google.com/app"
        };
        opened = open_url(url);
    }
    println!("{}", path.display());
    if clipboard {
        println!(
            "clipboard: {}",
            if copied.is_empty() {
                "unavailable (copy from the file)".to_string()
            } else {
                copied
            }
        );
    }
    if open_window {
        println!("opened: {}", if opened { "yes" } else { "no" });
    }
    let target = match surface {
        "app" => "Gemini app",
        "task" => "Gemini app (select Gemini 4 Neon, then switch the composer to Task mode)",
        "colab" => "Colab notebook terminal running agy",
        _ => surface,
    };
    eprintln!(
        "next: paste into the {}, then run: gemini-proxy save {} <answer-file|->",
        target,
        path.file_name().unwrap_or_default().to_string_lossy()
    );
    0
}

fn create_relay_dir(root: PathBuf, force: bool) -> i32 {
    let root = expanduser(root);
    let _ = fs::create_dir_all(root.join("in"));
    let _ = fs::create_dir_all(root.join("out"));
    let handoff = root.join("HANDOFF.md");
    if handoff.exists() && !force {
        eprintln!("keep: {} (exists)", handoff.display());
    } else {
        let _ = fs::write(&handoff, HANDOFF_TEMPLATE);
    }
    println!("{}", root.display());
    println!("handoff: {}", handoff.display());
    println!("in: {}", root.join("in").display());
    println!("out: {}", root.join("out").display());
    eprintln!("note: keep .git, node_modules and build outputs out of the synced folder");
    0
}

const HANDOFF_TEMPLATE: &str =
    "# HANDOFF\n\n## 現在の進捗\n\n## 次にやってほしいこと\n\n## 守るルール\n\n## 参照ファイル\n\n";

fn batches() -> Vec<PathBuf> {
    let store = store_dir();
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(&store) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(ext) = p.extension() {
                    if ext == "md" {
                        out.push(p);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

fn resolve(target: &str) -> Result<PathBuf, String> {
    let path = expanduser(PathBuf::from(target));
    if path.exists() {
        return Ok(path);
    }
    let matches: Vec<PathBuf> = batches()
        .into_iter()
        .filter(|p| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .starts_with(target)
        })
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    if matches.is_empty() {
        return Err(format!("gemini-proxy: no batch matches '{}'", target));
    }
    let names: Vec<String> = matches
        .iter()
        .map(|p| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        })
        .collect();
    Err(format!(
        "gemini-proxy: ambiguous batch '{}': {}",
        target,
        names.join(", ")
    ))
}

const TOP_USAGE: &str = "usage: gemini-proxy [-h] {route,run,relay,relay-dir,save,list,show} ...";

fn print_top_help() {
    println!("{}", TOP_USAGE);
    println!();
    println!("Route prompts to the right Gemini surface.");
    println!();
    println!("positional arguments:");
    println!("  {{route,run,relay,relay-dir,save,list,show}}");
    println!("    route               recommend a surface without calling it");
    println!("    run                 send the prompt to one surface");
    println!("    relay               create a human relay batch");
    println!("    relay-dir           create a Google Drive handoff folder");
    println!("    save                attach an answer to a relay batch");
    println!("    list                list relay batches");
    println!("    show                print a relay batch");
    println!();
    println!("options:");
    println!("  -h, --help            show this help message and exit");
}

fn read_stdin() -> String {
    let mut s = String::new();
    let _ = io::stdin().read_to_string(&mut s);
    s
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("{}", TOP_USAGE);
        eprintln!("gemini-proxy: error: the following arguments are required: command");
        return ExitCode::from(2u8);
    }
    if args[0] == "-h" || args[0] == "--help" {
        print_top_help();
        return ExitCode::SUCCESS;
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];

    match cmd {
        "route" | "run" | "relay" | "relay-dir" | "save" | "list" | "show" => {}
        other => {
            eprintln!("{}", TOP_USAGE);
            eprintln!(
                "gemini-proxy: error: argument command: invalid choice: '{}' (choose from route, run, relay, relay-dir, save, list, show)",
                other
            );
            return ExitCode::from(2u8);
        }
    }

    match cmd {
        "route" => handle_route(rest),
        "run" => handle_run(rest),
        "relay" => handle_relay(rest),
        "relay-dir" => handle_relay_dir(rest),
        "save" => handle_save(rest),
        "list" => handle_list(rest),
        "show" => handle_show(rest),
        _ => ExitCode::from(2u8),
    }
}

fn handle_route(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: gemini-proxy route [-h] [--confidential] prompt");
        return ExitCode::SUCCESS;
    }
    let mut confidential = false;
    let mut prompt: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--confidential" => {
                confidential = true;
                i += 1;
            }
            s if s.starts_with("--confidential=") => {
                confidential = s == "--confidential=true";
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("usage: gemini-proxy route [-h] [--confidential] prompt");
                eprintln!("gemini-proxy: error: unrecognized arguments: {}", s);
                return ExitCode::from(2u8);
            }
            _ => {
                if prompt.is_none() {
                    prompt = Some(args[i].clone());
                } else {
                    eprintln!("usage: gemini-proxy route [-h] [--confidential] prompt");
                    eprintln!("gemini-proxy: error: unrecognized arguments: {}", args[i]);
                    return ExitCode::from(2u8);
                }
                i += 1;
            }
        }
    }
    let prompt = match prompt {
        Some(p) => p,
        None => {
            eprintln!("usage: gemini-proxy route [-h] [--confidential] prompt");
            eprintln!("gemini-proxy: error: the following arguments are required: prompt");
            return ExitCode::from(2u8);
        }
    };
    let (surface, reason) = recommend(&prompt, confidential);
    let compact = serde_json::to_string(&serde_json::json!({"surface": surface, "reason": reason}))
        .unwrap_or_default();
    println!("{}", py_json(&compact));
    ExitCode::SUCCESS
}

fn handle_relay(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: gemini-proxy relay [-h] --surface {{app,colab,task}} [--profile PROFILE] [--no-open] [--no-clipboard] prompt");
        return ExitCode::SUCCESS;
    }
    let mut surface: Option<String> = None;
    let mut profile = "none".to_string();
    let mut open_window = true;
    let mut clipboard = true;
    let mut prompt: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--surface" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --surface: expected one argument");
                    return ExitCode::from(2u8);
                }
                surface = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--surface=") => {
                surface = Some(s.trim_start_matches("--surface=").to_string());
                i += 1;
            }
            "--profile" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --profile: expected one argument");
                    return ExitCode::from(2u8);
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            s if s.starts_with("--profile=") => {
                profile = s.trim_start_matches("--profile=").to_string();
                i += 1;
            }
            "--no-open" => {
                open_window = false;
                i += 1;
            }
            "--no-clipboard" => {
                clipboard = false;
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("gemini-proxy: error: unrecognized arguments: {}", s);
                return ExitCode::from(2u8);
            }
            _ => {
                if prompt.is_none() {
                    prompt = Some(args[i].clone());
                } else {
                    eprintln!("gemini-proxy: error: unrecognized arguments: {}", args[i]);
                    return ExitCode::from(2u8);
                }
                i += 1;
            }
        }
    }
    let surface = match surface {
        Some(s) => s,
        None => {
            eprintln!("usage: gemini-proxy relay [-h] --surface {{app,colab,task}} [--profile PROFILE] [--no-open] [--no-clipboard] prompt");
            eprintln!("gemini-proxy: error: the following arguments are required: --surface");
            return ExitCode::from(2u8);
        }
    };
    if !["app", "colab", "task"].contains(&surface.as_str()) {
        eprintln!("usage: gemini-proxy relay [-h] --surface {{app,colab,task}} [--profile PROFILE] [--no-open] [--no-clipboard] prompt");
        eprintln!(
            "gemini-proxy: error: argument --surface: invalid choice: '{}' (choose from app, colab, task)",
            surface
        );
        return ExitCode::from(2u8);
    }
    let profs = profiles();
    if !profs.contains_key(profile.as_str()) {
        let sorted = sorted_keys(&profs);
        eprintln!(
            "gemini-proxy: error: argument --profile: invalid choice: '{}' (choose from {})",
            profile, sorted
        );
        return ExitCode::from(2u8);
    }
    let prompt = match prompt {
        Some(p) => p,
        None => {
            eprintln!("usage: gemini-proxy relay [-h] --surface {{app,colab,task}} [--profile PROFILE] [--no-open] [--no-clipboard] prompt");
            eprintln!("gemini-proxy: error: the following arguments are required: prompt");
            return ExitCode::from(2u8);
        }
    };
    ExitCode::from(create_relay(&surface, &prompt, &profile, open_window, clipboard) as u8)
}

fn handle_relay_dir(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: gemini-proxy relay-dir [-h] --root ROOT [--force]");
        return ExitCode::SUCCESS;
    }
    let mut root: Option<String> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --root: expected one argument");
                    return ExitCode::from(2u8);
                }
                root = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--root=") => {
                root = Some(s.trim_start_matches("--root=").to_string());
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("gemini-proxy: error: unrecognized arguments: {}", s);
                return ExitCode::from(2u8);
            }
            _ => {
                eprintln!("gemini-proxy: error: unrecognized arguments: {}", args[i]);
                return ExitCode::from(2u8);
            }
        }
    }
    let root = match root {
        Some(r) => r,
        None => {
            eprintln!("usage: gemini-proxy relay-dir [-h] --root ROOT [--force]");
            eprintln!("gemini-proxy: error: the following arguments are required: --root");
            return ExitCode::from(2u8);
        }
    };
    ExitCode::from(create_relay_dir(PathBuf::from(root), force) as u8)
}

fn handle_save(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: gemini-proxy save [-h] batch response");
        return ExitCode::SUCCESS;
    }
    if args.len() < 2 {
        eprintln!("usage: gemini-proxy save [-h] batch response");
        eprintln!(
            "gemini-proxy: error: the following arguments are required: {}",
            if args.is_empty() {
                "batch, response"
            } else {
                "response"
            }
        );
        return ExitCode::from(2u8);
    }
    let batch = &args[0];
    let response_arg = &args[1];
    let path = match resolve(batch) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", e);
            return ExitCode::from(1u8);
        }
    };
    let response = if response_arg == "-" {
        read_stdin()
    } else {
        match fs::read_to_string(expanduser(PathBuf::from(response_arg))) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("gemini-proxy: {}", e);
                return ExitCode::from(1u8);
            }
        }
    };
    let response = response.trim().to_string();
    if response.is_empty() {
        eprintln!("gemini-proxy: empty response");
        return ExitCode::from(2u8);
    }
    let mut f = match fs::OpenOptions::new().append(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gemini-proxy: {}", e);
            return ExitCode::from(1u8);
        }
    };
    if let Err(e) = write!(f, "\n{}\n\n{}\n", RESPONSE_MARK, response) {
        eprintln!("gemini-proxy: {}", e);
        return ExitCode::from(1u8);
    }
    println!("{}", path.display());
    ExitCode::SUCCESS
}

fn handle_list(_args: &[String]) -> ExitCode {
    for path in batches() {
        let text = fs::read_to_string(&path).unwrap_or_default();
        let status = if text.contains(RESPONSE_MARK) {
            "answered"
        } else {
            "pending"
        };
        println!(
            "{}\t{}",
            status,
            path.file_name().unwrap_or_default().to_string_lossy()
        );
    }
    ExitCode::SUCCESS
}

fn handle_show(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("usage: gemini-proxy show [-h] batch");
        eprintln!("gemini-proxy: error: the following arguments are required: batch");
        return ExitCode::from(2u8);
    }
    let path = match resolve(&args[0]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", e);
            return ExitCode::from(1u8);
        }
    };
    let text = fs::read_to_string(&path).unwrap_or_default();
    print!("{}", text);
    ExitCode::SUCCESS
}

fn handle_run(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: gemini-proxy run [-h] [--stdin] [--route {{auto,api,antigravity,colab,app,task}}] [--profile PROFILE] [--model MODEL] [--effort EFFORT] [--cwd CWD] [--max-tokens MAX_TOKENS] [--timeout TIMEOUT] [--confidential] [--paid] [--unsafe] [--json] [--no-open] [--no-clipboard] [prompt]");
        return ExitCode::SUCCESS;
    }
    let mut stdin_flag = false;
    let mut route = "auto".to_string();
    let mut profile = "none".to_string();
    let mut model: Option<String> = None;
    let mut effort: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut max_tokens: i64 = 2048;
    let mut timeout: f64 = 180.0;
    let mut confidential = false;
    let mut paid = false;
    let mut unsafe_flag = false;
    let mut json_out = false;
    let mut open_window = true;
    let mut clipboard = true;
    let mut prompt: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--stdin" => {
                stdin_flag = true;
                i += 1;
            }
            "--route" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --route: expected one argument");
                    return ExitCode::from(2u8);
                }
                route = args[i + 1].clone();
                i += 2;
            }
            s if s.starts_with("--route=") => {
                route = s.trim_start_matches("--route=").to_string();
                i += 1;
            }
            "--profile" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --profile: expected one argument");
                    return ExitCode::from(2u8);
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            s if s.starts_with("--profile=") => {
                profile = s.trim_start_matches("--profile=").to_string();
                i += 1;
            }
            "--model" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --model: expected one argument");
                    return ExitCode::from(2u8);
                }
                model = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--model=") => {
                model = Some(s.trim_start_matches("--model=").to_string());
                i += 1;
            }
            "--effort" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --effort: expected one argument");
                    return ExitCode::from(2u8);
                }
                effort = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--effort=") => {
                effort = Some(s.trim_start_matches("--effort=").to_string());
                i += 1;
            }
            "--cwd" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --cwd: expected one argument");
                    return ExitCode::from(2u8);
                }
                cwd = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--cwd=") => {
                cwd = Some(s.trim_start_matches("--cwd=").to_string());
                i += 1;
            }
            "--max-tokens" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --max-tokens: expected one argument");
                    return ExitCode::from(2u8);
                }
                match args[i + 1].parse::<i64>() {
                    Ok(v) => max_tokens = v,
                    Err(_) => {
                        eprintln!("usage: gemini-proxy run [-h] [--stdin] [--route {{auto,api,antigravity,colab,app,task}}] [--profile PROFILE] [--model MODEL] [--effort EFFORT] [--cwd CWD] [--max-tokens MAX_TOKENS] [--timeout TIMEOUT] [--confidential] [--paid] [--unsafe] [--json] [--no-open] [--no-clipboard] [prompt]");
                        eprintln!(
                            "gemini-proxy: error: argument --max-tokens: invalid int value: '{}'",
                            args[i + 1]
                        );
                        return ExitCode::from(2u8);
                    }
                }
                i += 2;
            }
            s if s.starts_with("--max-tokens=") => {
                let v = s.trim_start_matches("--max-tokens=");
                match v.parse::<i64>() {
                    Ok(x) => max_tokens = x,
                    Err(_) => {
                        eprintln!(
                            "gemini-proxy: error: argument --max-tokens: invalid int value: '{}'",
                            v
                        );
                        return ExitCode::from(2u8);
                    }
                }
                i += 1;
            }
            "--timeout" => {
                if i + 1 >= args.len() {
                    eprintln!("gemini-proxy: error: argument --timeout: expected one argument");
                    return ExitCode::from(2u8);
                }
                match args[i + 1].parse::<f64>() {
                    Ok(v) => timeout = v,
                    Err(_) => {
                        eprintln!(
                            "gemini-proxy: error: argument --timeout: invalid float value: '{}'",
                            args[i + 1]
                        );
                        return ExitCode::from(2u8);
                    }
                }
                i += 2;
            }
            s if s.starts_with("--timeout=") => {
                let v = s.trim_start_matches("--timeout=");
                match v.parse::<f64>() {
                    Ok(x) => timeout = x,
                    Err(_) => {
                        eprintln!(
                            "gemini-proxy: error: argument --timeout: invalid float value: '{}'",
                            v
                        );
                        return ExitCode::from(2u8);
                    }
                }
                i += 1;
            }
            "--confidential" => {
                confidential = true;
                i += 1;
            }
            "--paid" => {
                paid = true;
                i += 1;
            }
            "--unsafe" => {
                unsafe_flag = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--no-open" => {
                open_window = false;
                i += 1;
            }
            "--no-clipboard" => {
                clipboard = false;
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("gemini-proxy: error: unrecognized arguments: {}", s);
                return ExitCode::from(2u8);
            }
            _ => {
                if prompt.is_none() {
                    prompt = Some(args[i].clone());
                } else {
                    eprintln!("gemini-proxy: error: unrecognized arguments: {}", args[i]);
                    return ExitCode::from(2u8);
                }
                i += 1;
            }
        }
    }

    let valid_routes = ["auto", "api", "antigravity", "colab", "app", "task"];
    if !valid_routes.contains(&route.as_str()) {
        eprintln!("usage: gemini-proxy run [-h] [--stdin] [--route {{auto,api,antigravity,colab,app,task}}] [--profile PROFILE] [--model MODEL] [--effort EFFORT] [--cwd CWD] [--max-tokens MAX_TOKENS] [--timeout TIMEOUT] [--confidential] [--paid] [--unsafe] [--json] [--no-open] [--no-clipboard] [prompt]");
        eprintln!(
            "gemini-proxy: error: argument --route: invalid choice: '{}' (choose from auto, api, antigravity, colab, app, task)",
            route
        );
        return ExitCode::from(2u8);
    }
    let profs = profiles();
    if !profs.contains_key(profile.as_str()) {
        let sorted = sorted_keys(&profs);
        eprintln!("usage: gemini-proxy run [-h] [--stdin] [--route {{auto,api,antigravity,colab,app,task}}] [--profile PROFILE] [--model MODEL] [--effort EFFORT] [--cwd CWD] [--max-tokens MAX_TOKENS] [--timeout TIMEOUT] [--confidential] [--paid] [--unsafe] [--json] [--no-open] [--no-clipboard] [prompt]");
        eprintln!(
            "gemini-proxy: error: argument --profile: invalid choice: '{}' (choose from {})",
            profile, sorted
        );
        return ExitCode::from(2u8);
    }

    if stdin_flag && prompt.is_some() {
        eprintln!("gemini-proxy: cannot combine --stdin with prompt argument");
        return ExitCode::from(2u8);
    }
    let prompt_text = if stdin_flag {
        read_stdin().trim().to_string()
    } else {
        prompt.unwrap_or_default().trim().to_string()
    };
    if prompt_text.is_empty() {
        eprintln!("gemini-proxy: empty prompt (pass prompt or --stdin)");
        return ExitCode::from(2u8);
    }

    let mut surface = route.clone();
    if surface == "auto" {
        let (s, reason) = recommend(&prompt_text, confidential);
        surface = s;
        eprintln!("[gemini-proxy] route={}: {}", surface, reason);
    }
    if surface == "app" || surface == "colab" || surface == "task" {
        let prof = profile.clone();
        return ExitCode::from(
            create_relay(&surface, &prompt_text, &prof, open_window, clipboard) as u8,
        );
    }
    if confidential && !paid {
        eprintln!("gemini-proxy: --confidential needs --paid (or use app/colab with data controls checked)");
        return ExitCode::from(2u8);
    }
    let profile_text = profs
        .get(profile.as_str())
        .copied()
        .unwrap_or("")
        .to_string();
    if surface == "api" {
        let models = if let Some(m) = model {
            vec![m]
        } else {
            DEFAULT_MODELS.iter().map(|s| s.to_string()).collect()
        };
        return ExitCode::from(run_api(
            &prompt_text,
            &models,
            &profile_text,
            max_tokens,
            timeout,
            json_out,
        ) as u8);
    }
    if surface == "antigravity" {
        return ExitCode::from(run_antigravity(
            &prompt_text,
            model.as_deref(),
            effort.as_deref(),
            cwd.as_deref(),
            timeout,
            unsafe_flag,
            json_out,
        ) as u8);
    }
    eprintln!("gemini-proxy: unsupported route {}", surface);
    ExitCode::from(2u8)
}

fn py_json(compact: &str) -> String {
    let mut out = String::with_capacity(compact.len() + compact.len() / 4);
    let mut in_str = false;
    let mut escape = false;
    let chars: Vec<char> = compact.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if in_str {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        out.push(c);
        if (c == ',' || c == ':') && i + 1 < n && chars[i + 1] != ' ' {
            out.push(' ');
        }
        i += 1;
    }
    out
}

fn sorted_keys(m: &BTreeMap<&str, &str>) -> String {
    m.keys().copied().collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn curl_argv_carries_no_api_key_or_body() {
        let key = "test-key-abc123";
        let body = "{\"contents\":[{\"parts\":[{\"text\":\"PROMPT_MARKER\"}]}]}";
        let payload = create_secure_temp_payload(body).unwrap();
        let path = payload.path.to_string_lossy().into_owned();
        let config = build_curl_config(
            "https://example.invalid/v1beta/models/m:generateContent",
            key,
            &payload.path,
        )
        .unwrap();

        let argv = curl_args(12.5).join(" ");
        assert!(!argv.contains(key), "api key leaked into argv: {argv}");
        assert!(
            !argv.contains("PROMPT_MARKER"),
            "prompt body leaked into argv: {argv}"
        );
        assert!(
            !argv.contains(&path),
            "payload path leaked into argv: {argv}"
        );
        assert!(argv.contains("-K -"), "curl must read config from stdin");

        assert!(config.contains(&format!("x-goog-api-key: {key}")));
        assert!(config.contains(&format!("data-binary = \"@{path}\"")));
        assert!(!config.contains("PROMPT_MARKER"));
    }

    #[test]
    fn temp_payload_is_0600_and_removed_on_drop() {
        let body = "{\"contents\":[{\"parts\":[{\"text\":\"secret prompt\"}]}]}";
        let path = {
            let guard = create_secure_temp_payload(body).unwrap();
            let path = guard.path.clone();
            #[cfg(unix)]
            {
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "temp payload must be 0600");
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), body);
            path
        };
        assert!(!path.exists(), "temp payload must be removed on drop");
    }
}
