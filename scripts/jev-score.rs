#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! Score markdown notes with Jev (OpenCode Go systemone endpoint).
//!
//! The endpoint is a decision model, not a chat model:
//!   POST https://opencode.ai/inference/go/systemone/v1/systemone
//!
//! Usage:
//!   export OPENCODE_GO_API_KEY=...   # or let the caller supply it
//!   jev-score.rs notes/*.md
//!   jev-score.rs --json notes/2026-12-05-*.md
//!   jev-score.rs --no-cache docs/
//!
//! Output is TSV by default: path, keep, kind, expand, quality, cost.
//! Results are cached under ~/.cache/jev-score/ keyed by model + content hash.
//! The API key is read from the environment only; it is never logged.
//!
//! std には TLS が無いため、HTTPS の送信だけは curl を子プロセスとして使う
//! （API キーは 0600 の一時 curl 設定ファイル経由で渡し、argv には出さない）。

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const ENDPOINT: &str = "https://opencode.ai/inference/go/systemone/v1/systemone";
const DEFAULT_MODEL: &str = "jev-1.14";
const USER_AGENT: &str = "opencode/1.0";

// ---------------------------------------------------------------------------
// Minimal JSON (std only): parse, compact serialize.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let current = self.peek();
        if current.is_some() {
            self.pos += 1;
        }
        current
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => self.parse_string().map(Json::Str),
            Some('t') => {
                self.expect_word("true")?;
                Ok(Json::Bool(true))
            }
            Some('f') => {
                self.expect_word("false")?;
                Ok(Json::Bool(false))
            }
            Some('n') => {
                self.expect_word("null")?;
                Ok(Json::Null)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            Some(c) => Err(format!("unexpected character {c:?}")),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<(), String> {
        for expected in word.chars() {
            if self.bump() != Some(expected) {
                return Err(format!("invalid literal, expected {word}"));
            }
        }
        Ok(())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.bump(); // opening quote
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000c}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let high = self.hex4()?;
                        let code = if (0xD800..0xDC00).contains(&high) {
                            if self.bump() != Some('\\') || self.bump() != Some('u') {
                                return Err("lone surrogate in unicode escape".to_string());
                            }
                            let low = self.hex4()?;
                            if !(0xDC00..0xE000).contains(&low) {
                                return Err("invalid surrogate pair".to_string());
                            }
                            0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00)
                        } else {
                            high
                        };
                        out.push(char::from_u32(code).ok_or("invalid unicode escape")?);
                    }
                    other => return Err(format!("invalid escape \\{other:?}")),
                },
                Some(c) => out.push(c),
                None => return Err("unterminated string".to_string()),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut value = 0u32;
        for _ in 0..4 {
            let c = self.bump().ok_or("truncated unicode escape")?;
            value = value * 16 + c.to_digit(16).ok_or("invalid unicode escape")?;
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        raw.parse::<f64>()
            .map_err(|_| format!("invalid number {raw}"))?;
        Ok(Json::Num(raw))
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.bump(); // '{'
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Json::Obj(fields));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err("expected object key".to_string());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("expected ':' after object key".to_string());
            }
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some('}') => return Ok(Json::Obj(fields)),
                _ => return Err("expected ',' or '}' in object".to_string()),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.bump(); // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some(']') => return Ok(Json::Arr(items)),
                _ => return Err("expected ',' or ']' in array".to_string()),
            }
        }
    }
}

fn parse_json(input: &str) -> Result<Json, String> {
    let mut parser = Parser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.peek().is_some() {
        return Err("trailing characters after JSON value".to_string());
    }
    Ok(value)
}

fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Python の `json.dumps(value)` 相当（区切りは ", " と ": "）。
fn to_json(value: &Json) -> String {
    let mut out = String::new();
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(raw) => out.push_str(raw),
        Json::Str(text) => out.push_str(&escape_json(text)),
        Json::Arr(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&to_json(item));
            }
            out.push(']');
        }
        Json::Obj(fields) => {
            out.push('{');
            for (index, (key, item)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&escape_json(key));
                out.push_str(": ");
                out.push_str(&to_json(item));
            }
            out.push('}');
        }
    }
    out
}

// ---------------------------------------------------------------------------
// SHA-256 (std only) for the cache key.
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks(64) {
        let mut w = [0u32; 64];
        for index in 0..16 {
            w[index] = u32::from_be_bytes([
                chunk[4 * index],
                chunk[4 * index + 1],
                chunk[4 * index + 2],
                chunk[4 * index + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }

        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];

        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    h.iter().map(|value| format!("{value:08x}")).collect()
}

// ---------------------------------------------------------------------------
// Paths and input files.
// ---------------------------------------------------------------------------

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn cache_dir() -> PathBuf {
    home().join(".cache/jev-score")
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path)
        .map_err(|error| format!("jev-score: cannot create {}: {error}", path.display()))?;
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("jev-score: cannot chmod {}: {error}", path.display()))?;
    Ok(())
}

fn write_cache_atomic(path: &Path, hash: &str, content: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("jev-score: invalid cache path {}", path.display()))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut temp_path = PathBuf::new();
    let mut handle = None;
    for attempt in 0..100u32 {
        let candidate = dir.join(format!(
            ".{hash}.{}-{nanos}-{attempt}.tmp",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&candidate) {
            Ok(file) => {
                temp_path = candidate;
                handle = Some(file);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "jev-score: cannot write {}: {error}",
                    candidate.display()
                ))
            }
        }
    }
    let mut handle = handle.ok_or_else(|| {
        format!(
            "jev-score: cannot create temporary cache in {}",
            dir.display()
        )
    })?;
    let write_result = handle.write_all(content.as_bytes());
    drop(handle);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "jev-score: cannot write {}: {error}",
            temp_path.display()
        ));
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "jev-score: cannot write {}: {error}",
            path.display()
        ));
    }
    Ok(())
}

fn expand_user(text: &str) -> PathBuf {
    if text == "~" {
        return home();
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home().join(rest);
    }
    PathBuf::from(text)
}

fn collect_markdown(dir: &Path, found: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            collect_markdown(&path, found);
        } else if path
            .extension()
            .map(|extension| extension == "md")
            .unwrap_or(false)
        {
            found.push(path);
        }
    }
}

fn expand_targets(targets: &[String]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for target in targets {
        let path = expand_user(target);
        if path.is_dir() {
            let mut found = Vec::new();
            collect_markdown(&path, &mut found);
            found.sort();
            files.extend(found);
        } else if path.is_file() {
            files.push(path);
        } else {
            eprintln!("jev-score: not found: {target}");
        }
    }
    files
}

// ---------------------------------------------------------------------------
// Scoring.
// ---------------------------------------------------------------------------

fn read_state(path: &Path, limit: i64) -> Result<String, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("jev-score: cannot read {}: {error}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if limit <= 0 {
        return Ok(String::new());
    }
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return Ok(text);
    }
    let marker = "\n\n[...]\n\n";
    let marker_len = marker.chars().count();
    if limit <= marker_len {
        return Ok(chars[..limit].iter().collect());
    }
    let budget = limit - marker_len;
    let tail_len = budget / 5;
    let head_len = budget - tail_len;
    let tail: String = if tail_len > 0 {
        chars[chars.len() - tail_len..].iter().collect()
    } else {
        String::new()
    };
    let mut state: String = chars[..head_len].iter().collect();
    state.push_str(marker);
    state.push_str(&tail);
    Ok(state)
}

fn questions() -> Json {
    Json::Obj(vec![
        (
            "keep".to_string(),
            Json::Obj(vec![
                ("type".to_string(), Json::Str("noul".to_string())),
                (
                    "instructions".to_string(),
                    Json::Str("Is this document worth keeping and expanding, rather than merging or deleting?".to_string()),
                ),
            ]),
        ),
        (
            "kind".to_string(),
            Json::Obj(vec![
                ("type".to_string(), Json::Str("choice".to_string())),
                ("instructions".to_string(), Json::Str("Which document type fits best?".to_string())),
                (
                    "criteria".to_string(),
                    Json::Obj(vec![
                        ("note".to_string(), Json::Str("a thinking memo or investigation note".to_string())),
                        ("chat".to_string(), Json::Str("a record of a conversation".to_string())),
                        (
                            "adr".to_string(),
                            Json::Str("a decision record with options and consequences".to_string()),
                        ),
                        (
                            "report".to_string(),
                            Json::Str("a finished investigation or evaluation report".to_string()),
                        ),
                        ("reference".to_string(), Json::Str("stable reference material".to_string())),
                    ]),
                ),
            ]),
        ),
        (
            "expand".to_string(),
            Json::Obj(vec![
                ("type".to_string(), Json::Str("noul".to_string())),
                (
                    "instructions".to_string(),
                    Json::Str("Does this document need more work before it is usable?".to_string()),
                ),
            ]),
        ),
        (
            "quality".to_string(),
            Json::Obj(vec![
                ("type".to_string(), Json::Str("score".to_string())),
                ("instructions".to_string(), Json::Str("How complete and usable is it now?".to_string())),
                (
                    "criteria".to_string(),
                    Json::Arr(vec![
                        Json::Str("stub".to_string()),
                        Json::Str("partial".to_string()),
                        Json::Str("complete".to_string()),
                        Json::Str("exemplary".to_string()),
                    ]),
                ),
            ]),
        ),
    ])
}

fn curl_escape(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

fn create_curl_config(key: &str) -> Result<PathBuf, String> {
    let dir = env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut config_path = PathBuf::new();
    let mut handle = None;
    for attempt in 0..100u32 {
        let candidate = dir.join(format!(
            ".jev-score-curl-{}-{nanos}-{attempt}.conf",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&candidate) {
            Ok(file) => {
                config_path = candidate;
                handle = Some(file);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "jev-score: network error: cannot create curl config: {error}"
                ))
            }
        }
    }
    let mut handle = handle.ok_or_else(|| {
        "jev-score: network error: cannot create temporary curl config".to_string()
    })?;
    let content = format!(
        "header = \"Authorization: Bearer {}\"\nheader = \"Content-Type: application/json\"\nheader = \"User-Agent: {}\"\n",
        curl_escape(key),
        curl_escape(USER_AGENT)
    );
    if let Err(error) = handle.write_all(content.as_bytes()) {
        drop(handle);
        let _ = fs::remove_file(&config_path);
        return Err(format!(
            "jev-score: network error: cannot write curl config: {error}"
        ));
    }
    drop(handle);
    Ok(config_path)
}

fn request(key: &str, model: &str, state: &str, timeout: f64) -> Result<Json, String> {
    let body = to_json(&Json::Obj(vec![
        ("model".to_string(), Json::Str(model.to_string())),
        ("state".to_string(), Json::Str(state.to_string())),
        ("questions".to_string(), questions()),
    ]));

    let config_path = create_curl_config(key)?;
    let timeout_text = timeout.to_string();
    let mut command = Command::new("curl");
    command
        .args(["-sS", "-L", "--max-time"])
        .arg(&timeout_text)
        .args(["-X", "POST", ENDPOINT])
        .arg("-K")
        .arg(&config_path)
        .args(["--data-binary", "@-", "--write-out", "\\n%{http_code}"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_file(&config_path);
            return Err(format!("jev-score: network error: {error}"));
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(error) = stdin.write_all(body.as_bytes()) {
            drop(stdin);
            let _ = child.wait();
            let _ = fs::remove_file(&config_path);
            return Err(format!("jev-score: network error: {error}"));
        }
    }
    let output = child.wait_with_output();
    let _ = fs::remove_file(&config_path);
    let output = output.map_err(|error| format!("jev-score: network error: {error}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("jev-score: network error: {reason}"));
    }

    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (payload, code_text) = match text.rsplit_once('\n') {
        Some((payload, code)) => (payload, code.trim()),
        None => ("", text.trim()),
    };
    let code: u16 = code_text
        .parse()
        .map_err(|_| "jev-score: network error: missing HTTP status".to_string())?;
    if !(200..300).contains(&code) {
        return Err(format!(
            "jev-score: HTTP {code} for {ENDPOINT}: {}",
            payload.chars().take(300).collect::<String>()
        ));
    }
    parse_json(payload)
}

fn score_file(
    path: &Path,
    key: &str,
    model: &str,
    limit: i64,
    timeout: f64,
    cache: bool,
) -> Result<Json, String> {
    let state = read_state(path, limit)?;
    let hash = sha256_hex(format!("{model}\u{0}{state}").as_bytes());
    let cached = cache_dir().join(format!("{hash}.json"));
    if cache && cached.exists() {
        if let Ok(text) = fs::read_to_string(&cached) {
            if let Ok(result) = parse_json(&text) {
                return Ok(result);
            }
        }
    }
    let result = request(key, model, &state, timeout)?;
    if cache {
        let content = to_json(&result);
        match ensure_private_dir(&cache_dir()) {
            Ok(()) => {
                if let Err(error) = write_cache_atomic(&cached, &hash, &content) {
                    eprintln!("{error}");
                }
            }
            Err(error) => eprintln!("{error}"),
        }
    }
    Ok(result)
}

struct Summary {
    path: String,
    keep: String,
    kind: Json,
    kind_p: Json,
    expand: String,
    quality: Json,
    cost: Json,
}

fn summarize(path: &Path, result: &Json) -> Summary {
    let empty = Json::Obj(Vec::new());
    let answers = result.get("answers").unwrap_or(&empty);
    let usage = result.get("usage").unwrap_or(&empty);

    let noul = |name: &str| -> String {
        match answers.get(name).and_then(|value| value.get("noul")) {
            Some(Json::Num(raw)) => format!("{:.3}", raw.parse::<f64>().unwrap_or(0.0)),
            _ => "-".to_string(),
        }
    };

    let kind = answers.get("kind");
    let kind_choice = kind
        .and_then(|value| value.get("choice"))
        .cloned()
        .unwrap_or(Json::Str("-".to_string()));
    let kind_p = kind
        .and_then(|value| value.get("probability"))
        .cloned()
        .unwrap_or(Json::Null);
    let quality = answers
        .get("quality")
        .and_then(|value| value.get("score"))
        .cloned()
        .unwrap_or(Json::Str("-".to_string()));
    let cost = usage
        .get("opencode")
        .and_then(|value| value.get("list_cost"))
        .cloned()
        .or_else(|| usage.get("cost").cloned())
        .unwrap_or(Json::Num("0".to_string()));

    Summary {
        path: path.display().to_string(),
        keep: noul("keep"),
        kind: kind_choice,
        kind_p,
        expand: noul("expand"),
        quality,
        cost,
    }
}

/// Python の `str()` 相当（TSV 出力用）。
fn tsv_value(value: &Json) -> String {
    match value {
        Json::Null => "None".to_string(),
        Json::Str(text) => text.clone(),
        Json::Num(raw) => raw.clone(),
        Json::Bool(true) => "True".to_string(),
        Json::Bool(false) => "False".to_string(),
        other => to_json(other),
    }
}

fn summary_json(summary: &Summary) -> Json {
    Json::Obj(vec![
        ("path".to_string(), Json::Str(summary.path.clone())),
        ("keep".to_string(), Json::Str(summary.keep.clone())),
        ("kind".to_string(), summary.kind.clone()),
        ("kind_p".to_string(), summary.kind_p.clone()),
        ("expand".to_string(), Json::Str(summary.expand.clone())),
        ("quality".to_string(), summary.quality.clone()),
        ("cost".to_string(), summary.cost.clone()),
    ])
}

fn cost_value(value: &Json) -> f64 {
    match value {
        Json::Num(raw) => raw.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Command line.
// ---------------------------------------------------------------------------

struct Args {
    targets: Vec<String>,
    model: String,
    limit_chars: i64,
    timeout: f64,
    json: bool,
    no_cache: bool,
}

enum ParsedArgs {
    Help,
    Run(Args),
}

fn usage() -> &'static str {
    "usage: jev-score [-h] [--model MODEL] [--limit-chars LIMIT_CHARS] [--timeout TIMEOUT]\n\
     \x20                [--json] [--no-cache] targets [targets ...]"
}

fn option_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("argument {name}: expected one argument"))
}

fn parse_args() -> Result<ParsedArgs, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut targets = Vec::new();
    let mut model = DEFAULT_MODEL.to_string();
    let mut limit_chars: i64 = 6000;
    let mut timeout: f64 = 90.0;
    let mut json = false;
    let mut no_cache = false;

    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            targets.extend(args[index + 1..].iter().cloned());
            break;
        }
        if arg == "-h" || arg == "--help" {
            return Ok(ParsedArgs::Help);
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value)),
                None => (arg.clone(), None),
            };
            match name.as_str() {
                "--model" => model = option_value(&args, &mut index, inline, "--model")?,
                "--limit-chars" => {
                    let raw = option_value(&args, &mut index, inline, "--limit-chars")?;
                    limit_chars = raw.parse().map_err(|_| {
                        format!("argument --limit-chars: invalid int value: '{raw}'")
                    })?;
                }
                "--timeout" => {
                    let raw = option_value(&args, &mut index, inline, "--timeout")?;
                    timeout = raw
                        .parse()
                        .map_err(|_| format!("argument --timeout: invalid float value: '{raw}'"))?;
                }
                "--json" if inline.is_none() => json = true,
                "--no-cache" if inline.is_none() => no_cache = true,
                other => return Err(format!("unrecognized arguments: {other}")),
            }
        } else if arg.starts_with('-') && arg.len() > 1 {
            return Err(format!("unrecognized arguments: {arg}"));
        } else {
            targets.push(arg.clone());
        }
        index += 1;
    }

    if targets.is_empty() {
        return Err("the following arguments are required: targets".to_string());
    }
    Ok(ParsedArgs::Run(Args {
        targets,
        model,
        limit_chars,
        timeout,
        json,
        no_cache,
    }))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(ParsedArgs::Help) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Ok(ParsedArgs::Run(args)) => args,
        Err(message) => {
            eprintln!("{}", usage());
            eprintln!("jev-score: error: {message}");
            return ExitCode::from(2);
        }
    };

    let key = env::var("OPENCODE_GO_API_KEY")
        .unwrap_or_default()
        .trim()
        .to_string();
    if key.is_empty() {
        eprintln!("jev-score: OPENCODE_GO_API_KEY is not set");
        return ExitCode::from(2);
    }

    let files = expand_targets(&args.targets);
    if files.is_empty() {
        eprintln!("jev-score: no markdown files matched");
        return ExitCode::from(1);
    }

    let mut total = 0.0;
    if !args.json {
        println!("path\tkeep\tkind\texpand\tquality\tcost");
    }
    for path in &files {
        let result = match score_file(
            path,
            &key,
            &args.model,
            args.limit_chars,
            args.timeout,
            !args.no_cache,
        ) {
            Ok(result) => result,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(1);
            }
        };
        let summary = summarize(path, &result);
        total += cost_value(&summary.cost);
        if args.json {
            println!("{}", to_json(&summary_json(&summary)));
        } else {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                summary.path,
                summary.keep,
                tsv_value(&summary.kind),
                summary.expand,
                tsv_value(&summary.quality),
                tsv_value(&summary.cost)
            );
        }
    }
    if !args.json {
        eprintln!("# {} files, list_cost={total:.6}", files.len());
    }
    ExitCode::SUCCESS
}
