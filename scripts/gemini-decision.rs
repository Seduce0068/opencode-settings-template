#!/usr/bin/env rust-script
//! Lightweight CLI for Gemini Decisions API (`gemini-decision-1`).
//!
//! Sends typed closed-ended questions (`noul` / `choice` / `score`) over shared
//! input and returns calibrated probabilities with 0 output tokens.
//! Secrets are passed to `curl` solely via stdin (`-K -`) and never in argv.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_MODEL: &str = "gemini-decision-1";
const DEFAULT_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";

#[derive(Debug, Clone, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Number(String),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_all(input: &str) -> Result<JsonVal, String> {
        let mut p = JsonParser::new(input);
        let val = p.parse_val()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err("trailing characters in JSON".to_string());
        }
        Ok(val)
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        match self.peek() {
            Some(b'{') => self.parse_obj(),
            Some(b'[') => self.parse_arr(),
            Some(b'"') => self.parse_str().map(JsonVal::Str),
            Some(b't') => self.expect_lit(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.expect_lit(b"false", JsonVal::Bool(false)),
            Some(b'n') => self.expect_lit(b"null", JsonVal::Null),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.parse_num(),
            Some(c) => Err(format!("unexpected byte in JSON: 0x{c:02x}")),
            None => Err("unexpected EOF in JSON".to_string()),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        self.skip_ws();
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("invalid JSON literal".to_string())
        }
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let mut has_digit = false;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                if b.is_ascii_digit() {
                    has_digit = true;
                }
                self.pos += 1;
            } else {
                break;
            }
        }
        if !has_digit {
            return Err("invalid JSON number".to_string());
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid utf-8 in number".to_string())?;
        Ok(JsonVal::Number(s.to_string()))
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("incomplete \\uXXXX escape".to_string());
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid utf-8 in \\u escape".to_string())?;
        let val = u16::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid hex digits in \\u escape: {hex}"))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("expected '\"'".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape".to_string());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.pos + 2 <= self.bytes.len()
                                && self.bytes[self.pos] == b'\\'
                                && self.bytes[self.pos + 1] == b'u'
                            {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(combined) {
                                        out.push(ch);
                                        continue;
                                    }
                                }
                            }
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        } else {
                            out.push(char::REPLACEMENT_CHARACTER);
                        }
                    }
                    other => return Err(format!("unknown JSON escape: \\{}", other as char)),
                }
            } else if b < 0x20 {
                return Err("control character in JSON string".to_string());
            } else {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let c = self.bytes[self.pos];
                    if c == b'"' || c == b'\\' || c < 0x20 {
                        break;
                    }
                    self.pos += 1;
                }
                let chunk = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "invalid utf-8 in JSON string".to_string())?;
                out.push_str(chunk);
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        self.pos += 1;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err("expected ',' or ']' in array".to_string()),
            }
        }
        Ok(JsonVal::Arr(items))
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        self.pos += 1;
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            let key = self.parse_str()?;
            if self.peek() != Some(b':') {
                return Err("expected ':' in object".to_string());
            }
            self.pos += 1;
            let val = self.parse_val()?;
            map.insert(key, val);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err("expected ',' or '}' in object".to_string()),
            }
        }
        Ok(JsonVal::Obj(map))
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn serialize_json(val: &JsonVal) -> String {
    match val {
        JsonVal::Null => "null".to_string(),
        JsonVal::Bool(true) => "true".to_string(),
        JsonVal::Bool(false) => "false".to_string(),
        JsonVal::Number(n) => n.clone(),
        JsonVal::Str(s) => format!("\"{}\"", escape_json(s)),
        JsonVal::Arr(items) => {
            let inner: Vec<String> = items.iter().map(serialize_json).collect();
            format!("[{}]", inner.join(","))
        }
        JsonVal::Obj(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("\"{}\":{}", escape_json(k), serialize_json(v)))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    input_text: Option<String>,
    file_path: Option<PathBuf>,
    use_stdin: bool,
    nouls: Vec<(String, String)>,
    questions_json: Option<String>,
    model: String,
    endpoint: String,
    dry_run: bool,
    no_cache: bool,
    help: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            input_text: None,
            file_path: None,
            use_stdin: false,
            nouls: Vec::new(),
            questions_json: None,
            model: DEFAULT_MODEL.to_string(),
            endpoint: DEFAULT_ENDPOINT.to_string(),
            dry_run: false,
            no_cache: false,
            help: false,
        }
    }
}

fn print_usage() {
    println!(
        "\
Usage: gemini-decision [options]

Options:
  --input <text>             Shared text input
  --file <path>              Read shared text input from file
  --stdin                    Read shared text input from stdin
  --noul <key>=<instr>       Add a yes/no (noul) question (repeatable)
  --questions-json <json|@p> Questions JSON object inline or @file
  --model <id>               Model ID (default: {DEFAULT_MODEL})
  --endpoint <url>           Decisions API endpoint (default: {DEFAULT_ENDPOINT})
  --dry-run                  Print request JSON payload without sending
  --no-cache                 Bypass ~/.cache/gemini-decision cache
  -h, --help                 Show this help message"
    );
}

fn parse_args<I>(args: I) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = String>,
{
    let mut cfg = CliArgs::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                cfg.help = true;
                return Ok(cfg);
            }
            "--input" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "missing value for --input".to_string())?;
                cfg.input_text = Some(v);
            }
            "--file" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "missing value for --file".to_string())?;
                cfg.file_path = Some(PathBuf::from(v));
            }
            "--stdin" => cfg.use_stdin = true,
            "--noul" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "missing value for --noul".to_string())?;
                let Some((k, instr)) = v.split_once('=') else {
                    return Err("--noul requires <key>=<instructions>".to_string());
                };
                if k.trim().is_empty() || instr.trim().is_empty() {
                    return Err("--noul key and instructions must be non-empty".to_string());
                }
                cfg.nouls.push((k.trim().to_string(), instr.to_string()));
            }
            "--questions-json" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "missing value for --questions-json".to_string())?;
                cfg.questions_json = Some(v);
            }
            "--model" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "missing value for --model".to_string())?;
                cfg.model = v;
            }
            "--endpoint" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "missing value for --endpoint".to_string())?;
                cfg.endpoint = v;
            }
            "--dry-run" => cfg.dry_run = true,
            "--no-cache" => cfg.no_cache = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(cfg)
}

fn load_input_text(cfg: &CliArgs) -> Result<String, String> {
    let mut sources = 0usize;
    if cfg.input_text.is_some() {
        sources += 1;
    }
    if cfg.file_path.is_some() {
        sources += 1;
    }
    if cfg.use_stdin {
        sources += 1;
    }
    if sources == 0 {
        return Err("one of --input, --file, or --stdin is required".to_string());
    }
    if sources > 1 {
        return Err("specify only one of --input, --file, or --stdin".to_string());
    }
    if let Some(t) = &cfg.input_text {
        return Ok(t.clone());
    }
    if let Some(p) = &cfg.file_path {
        return fs::read_to_string(p).map_err(|e| format!("failed to read {}: {e}", p.display()));
    }
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| format!("failed to read stdin: {e}"))?;
    Ok(buf)
}

fn build_questions_map(cfg: &CliArgs) -> Result<BTreeMap<String, JsonVal>, String> {
    let mut map: BTreeMap<String, JsonVal> = BTreeMap::new();
    if let Some(raw_or_at) = &cfg.questions_json {
        let json_str = if let Some(path) = raw_or_at.strip_prefix('@') {
            fs::read_to_string(path)
                .map_err(|e| format!("failed to read questions JSON {path}: {e}"))?
        } else {
            raw_or_at.clone()
        };
        let parsed = JsonParser::parse_all(&json_str)
            .map_err(|e| format!("invalid --questions-json: {e}"))?;
        let JsonVal::Obj(obj) = parsed else {
            return Err("--questions-json must be a JSON object".to_string());
        };
        for (k, v) in obj {
            map.insert(k, v);
        }
    }
    for (k, instr) in &cfg.nouls {
        let mut q = BTreeMap::new();
        q.insert("type".to_string(), JsonVal::Str("noul".to_string()));
        q.insert("instructions".to_string(), JsonVal::Str(instr.clone()));
        map.insert(k.clone(), JsonVal::Obj(q));
    }
    if map.is_empty() {
        return Err("at least one question (--noul or --questions-json) is required".to_string());
    }
    Ok(map)
}

fn build_payload_json(cfg: &CliArgs, input_text: &str) -> Result<String, String> {
    let questions = build_questions_map(cfg)?;
    let mut root = BTreeMap::new();
    root.insert("model".to_string(), JsonVal::Str(cfg.model.clone()));
    root.insert("input".to_string(), JsonVal::Str(input_text.to_string()));
    root.insert("questions".to_string(), JsonVal::Obj(questions));
    Ok(serialize_json(&JsonVal::Obj(root)))
}

fn fnv1a_64(data: &[u8], seed: u64) -> u64 {
    let mut hash = seed;
    for &b in data {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn cache_key_hex(endpoint: &str, payload: &str) -> String {
    let mut combined = Vec::with_capacity(endpoint.len() + payload.len() + 1);
    combined.extend_from_slice(endpoint.as_bytes());
    combined.push(b'\n');
    combined.extend_from_slice(payload.as_bytes());
    let h1 = fnv1a_64(&combined, 0xcbf29ce484222325);
    let h2 = fnv1a_64(&combined, 0xaf63bd4c8601b7df);
    format!("{h1:016x}{h2:016x}")
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn cache_file_path(key: &str) -> Option<PathBuf> {
    home_dir().map(|h| h.join(".cache/gemini-decision").join(format!("{key}.json")))
}

fn strip_env_quotes(val: &str) -> String {
    let trimmed = val.trim().trim_start_matches('\u{feff}');
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn push_unique_key(keys: &mut Vec<String>, raw: &str) {
    let cleaned = strip_env_quotes(raw);
    if !cleaned.is_empty() && !keys.iter().any(|k| k == &cleaned) {
        keys.push(cleaned);
    }
}

fn read_key_from_dotenv(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let t = t.strip_prefix("export ").unwrap_or(t).trim_start();
        if let Some(val) = t.strip_prefix("GEMINI_API_KEY=") {
            let cleaned = strip_env_quotes(val);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

fn resolve_gemini_api_keys() -> Result<Vec<String>, String> {
    let mut keys = Vec::new();
    if let Some(home) = home_dir() {
        let key_file = home.join(".config/opencode/secrets/gemini.key");
        if key_file.is_file()
            && let Ok(content) = fs::read_to_string(&key_file)
        {
            push_unique_key(&mut keys, &content);
        }
        for rel in [".dsh/.env", ".config/opencode/dsh.env"] {
            if let Some(val) = read_key_from_dotenv(&home.join(rel)) {
                push_unique_key(&mut keys, &val);
            }
        }
    }
    if let Ok(k) = env::var("GEMINI_API_KEY") {
        push_unique_key(&mut keys, &k);
    }
    if keys.is_empty() {
        return Err(
            "GEMINI_API_KEY not found in ~/.config/opencode/secrets/gemini.key, ~/.dsh/.env, ~/.config/opencode/dsh.env, or environment"
                .to_string(),
        );
    }
    Ok(keys)
}

struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn create_secure_temp_payload(payload: &str) -> Result<TempFileGuard, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let path = env::temp_dir().join(format!("gemini-decision-req-{pid}-{nanos}.json"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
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

fn send_request(endpoint: &str, api_key: &str, payload_path: &Path) -> Result<String, String> {
    let ep_esc = escape_curl_cfg(endpoint)?;
    let key_esc = escape_curl_cfg(api_key)?;
    let path_str = payload_path
        .to_str()
        .ok_or_else(|| "non-utf8 temp payload path".to_string())?;
    let data_esc = escape_curl_cfg(&format!("@{path_str}"))?;

    let curl_cfg = format!(
        "url = \"{ep_esc}\"\n\
         request = \"POST\"\n\
         header = \"x-goog-api-key: {key_esc}\"\n\
         header = \"Content-Type: application/json\"\n\
         data-binary = \"{data_esc}\"\n"
    );

    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "30", "-w", "\n%{http_code}", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(curl_cfg.as_bytes())
            .map_err(|e| format!("failed to write curl config to stdin: {e}"))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for curl: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("curl failed ({}): {}", out.status, stderr.trim()));
    }

    let combined = String::from_utf8_lossy(&out.stdout).into_owned();
    let Some((body, code_str)) = combined.rsplit_once('\n') else {
        return Err("unexpected curl response format".to_string());
    };
    let status_code = code_str.trim();
    if status_code != "200" {
        let snippet: String = body.chars().take(400).collect();
        return Err(format!("HTTP {status_code}: {snippet}"));
    }
    Ok(body.to_string())
}

fn run() -> Result<i32, String> {
    let cfg = parse_args(env::args().skip(1))?;
    if cfg.help {
        print_usage();
        return Ok(0);
    }

    let input_text = load_input_text(&cfg)?;
    let payload = build_payload_json(&cfg, &input_text)?;
    if cfg.dry_run {
        println!("{payload}");
        return Ok(0);
    }

    let key = cache_key_hex(&cfg.endpoint, &payload);
    let cache_path = if cfg.no_cache {
        None
    } else {
        cache_file_path(&key)
    };

    if let Some(cp) = &cache_path
        && cp.is_file()
        && let Ok(cached) = fs::read_to_string(cp)
    {
        println!("{cached}");
        return Ok(0);
    }

    let api_keys = resolve_gemini_api_keys()?;
    let tmp = create_secure_temp_payload(&payload)?;
    let mut last_err = String::new();
    let mut resp: Option<String> = None;
    for key in &api_keys {
        match send_request(&cfg.endpoint, key, &tmp.path) {
            Ok(body) => {
                resp = Some(body);
                break;
            }
            Err(err) => {
                let invalid_key = err.starts_with("HTTP 400:")
                    && (err.contains("API_KEY_INVALID") || err.contains("API key not valid"));
                last_err = err;
                if !invalid_key {
                    return Err(last_err);
                }
            }
        }
    }
    let resp = resp.ok_or(last_err)?;

    if let Some(cp) = &cache_path
        && let Some(parent) = cp.parent()
    {
        let _ = fs::create_dir_all(parent);
        let _ = fs::write(cp, &resp);
    }

    println!("{resp}");
    Ok(0)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("gemini-decision error: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags() {
        let cfg = parse_args(vec![
            "--input".into(),
            "hello".into(),
            "--noul".into(),
            "q1=Is it valid?".into(),
            "--dry-run".into(),
            "--no-cache".into(),
            "--model".into(),
            "gemini-decision-1".into(),
        ])
        .unwrap();
        assert_eq!(cfg.input_text.as_deref(), Some("hello"));
        assert_eq!(cfg.nouls, vec![("q1".into(), "Is it valid?".into())]);
        assert!(cfg.dry_run);
        assert!(cfg.no_cache);
    }

    #[test]
    fn builds_payload_with_noul_and_questions_json() {
        let cfg = parse_args(vec![
            "--input".into(),
            "line1\n\"quoted\"".into(),
            "--noul".into(),
            "is_ok=Is this OK?".into(),
            "--questions-json".into(),
            r#"{"kind":{"type":"choice","instructions":"Pick","criteria":{"a":"opt a","b":""}}}"#
                .into(),
        ])
        .unwrap();
        let payload = build_payload_json(&cfg, "line1\n\"quoted\"").unwrap();
        let parsed = JsonParser::parse_all(&payload).unwrap();
        let JsonVal::Obj(root) = parsed else {
            panic!("expected object");
        };
        assert_eq!(
            root.get("model"),
            Some(&JsonVal::Str("gemini-decision-1".into()))
        );
        assert_eq!(
            root.get("input"),
            Some(&JsonVal::Str("line1\n\"quoted\"".into()))
        );
        let Some(JsonVal::Obj(qs)) = root.get("questions") else {
            panic!("expected questions map");
        };
        assert!(qs.contains_key("is_ok"));
        assert!(qs.contains_key("kind"));
    }

    #[test]
    fn cache_key_is_deterministic_and_distinct() {
        let k1 = cache_key_hex(DEFAULT_ENDPOINT, "{\"a\":1}");
        let k2 = cache_key_hex(DEFAULT_ENDPOINT, "{\"a\":1}");
        let k3 = cache_key_hex(DEFAULT_ENDPOINT, "{\"a\":2}");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert_eq!(k1.len(), 32);
    }

    #[test]
    fn strips_quotes_from_env_value() {
        assert_eq!(strip_env_quotes(" \"abc123\" "), "abc123");
        assert_eq!(strip_env_quotes("'xyz'"), "xyz");
        assert_eq!(strip_env_quotes("\u{feff}plain"), "plain");
    }

    #[test]
    fn deduplicates_keys() {
        let mut keys = Vec::new();
        push_unique_key(&mut keys, "\"k1\"");
        push_unique_key(&mut keys, "k1");
        push_unique_key(&mut keys, "  ");
        push_unique_key(&mut keys, "k2");
        assert_eq!(keys, vec!["k1".to_string(), "k2".to_string()]);
    }
}
