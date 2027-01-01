#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! Record Antigravity quota from `agy usage --json` as one JSONL line.
//!
//! Usage:
//!   agy-usage-log.rs            # record now and print a summary
//!   agy-usage-log.rs --show     # print the last record only
//!
//! The log lives in $AGY_USAGE_LOG (default ~/.local/share/agy-usage-log/usage.jsonl).
//! Only quota fractions and reset times are stored. conversation_id, tokens and any
//! account identifier are dropped on purpose.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Minimal JSON (std only): parse, pretty/compact serialize.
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

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(raw) => raw.parse().ok(),
            _ => None,
        }
    }

    fn as_array(&self) -> &[Json] {
        match self {
            Json::Arr(items) => items,
            _ => &[],
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Json::Null)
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

fn to_json(value: &Json) -> String {
    let mut out = String::new();
    write_json(value, None, 0, &mut out);
    out
}

fn to_json_pretty(value: &Json) -> String {
    let mut out = String::new();
    write_json(value, Some(2), 0, &mut out);
    out
}

fn write_json(value: &Json, indent: Option<usize>, level: usize, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(raw) => out.push_str(raw),
        Json::Str(text) => out.push_str(&escape_json(text)),
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                match indent {
                    Some(width) => {
                        out.push('\n');
                        out.push_str(&" ".repeat(width * (level + 1)));
                    }
                    None => {
                        if index > 0 {
                            out.push(' ');
                        }
                    }
                }
                write_json(item, indent, level + 1, out);
            }
            if let Some(width) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(width * level));
            }
            out.push(']');
        }
        Json::Obj(fields) => {
            if fields.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (index, (key, item)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                match indent {
                    Some(width) => {
                        out.push('\n');
                        out.push_str(&" ".repeat(width * (level + 1)));
                    }
                    None => {
                        if index > 0 {
                            out.push(' ');
                        }
                    }
                }
                out.push_str(&escape_json(key));
                out.push_str(": ");
                write_json(item, indent, level + 1, out);
            }
            if let Some(width) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(width * level));
            }
            out.push('}');
        }
    }
}

/// Python `str()` of a JSON value, as the original f-strings would print it.
fn display(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null) => "None".to_string(),
        Some(Json::Str(text)) => text.clone(),
        Some(Json::Num(raw)) => raw.clone(),
        Some(Json::Bool(true)) => "True".to_string(),
        Some(Json::Bool(false)) => "False".to_string(),
        Some(other) => to_json(other),
    }
}

/// Python `repr()` for the values that can appear as `status`.
fn python_repr(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null) => "None".to_string(),
        Some(Json::Str(text)) => format!("'{text}'"),
        Some(Json::Bool(true)) => "True".to_string(),
        Some(Json::Bool(false)) => "False".to_string(),
        Some(Json::Num(raw)) => raw.clone(),
        Some(other) => to_json(other),
    }
}

// ---------------------------------------------------------------------------
// Paths and time.
// ---------------------------------------------------------------------------

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn expand_user(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        return home();
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home().join(rest);
    }
    path.to_path_buf()
}

fn log_path() -> PathBuf {
    let raw = env::var_os("AGY_USAGE_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share/agy-usage-log/usage.jsonl"));
    expand_user(&raw)
}

fn now_local_iso() -> String {
    if let Ok(output) = Command::new("date").arg("+%Y-%m-%dT%H:%M:%S%:z").output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    }
    utc_now_iso()
}

fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (year, month, day).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month as u32, day as u32)
}

// ---------------------------------------------------------------------------
// Command execution with a timeout (std has no wait-timeout).
// ---------------------------------------------------------------------------

fn run_with_timeout(program: &str, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to run {program}: {error}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .map_err(|error| format!("failed to read {program} output: {error}"))
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{program} timed out after {}s", timeout.as_secs()));
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(format!("failed to wait for {program}: {error}")),
        }
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// ---------------------------------------------------------------------------
// agy usage handling.
// ---------------------------------------------------------------------------

fn fetch() -> Result<Json, String> {
    let output = run_with_timeout("agy", &["usage", "--json"], Duration::from_secs(120))?;
    if !output.status.success() {
        let code = output.status.code().unwrap_or(1);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "agy usage failed ({code}): {}",
            truncate_chars(stderr.trim(), 400)
        ));
    }
    let payload = parse_json(&String::from_utf8_lossy(&output.stdout))?;
    if payload.get("status").and_then(|value| value.as_str()) != Some("SUCCESS") {
        return Err(format!(
            "agy usage status={}",
            python_repr(payload.get("status"))
        ));
    }
    Ok(payload)
}

fn extract(payload: &Json) -> Vec<Json> {
    let groups = payload
        .get("command")
        .and_then(|value| value.get("data"))
        .and_then(|value| value.get("groups"))
        .map(Json::as_array)
        .unwrap_or(&[]);
    let mut buckets = Vec::new();
    for group in groups {
        let group_buckets = group.get("buckets").map(Json::as_array).unwrap_or(&[]);
        for bucket in group_buckets {
            let remaining = bucket.get("remaining_fraction");
            if remaining.map_or(true, Json::is_null) {
                continue;
            }
            buckets.push(Json::Obj(vec![
                (
                    "group".to_string(),
                    group.get("name").cloned().unwrap_or(Json::Null),
                ),
                (
                    "bucket".to_string(),
                    bucket.get("id").cloned().unwrap_or(Json::Null),
                ),
                (
                    "window".to_string(),
                    bucket.get("window").cloned().unwrap_or(Json::Null),
                ),
                (
                    "remaining_fraction".to_string(),
                    remaining.cloned().unwrap_or(Json::Null),
                ),
                (
                    "reset_time".to_string(),
                    bucket.get("reset_time").cloned().unwrap_or(Json::Null),
                ),
            ]));
        }
    }
    buckets
}

fn show_last(path: &Path) -> Result<String, String> {
    if !path.exists() {
        return Err(format!("no log at {}", path.display()));
    }
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let last = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .last()
        .ok_or_else(|| format!("empty log at {}", path.display()))?;
    let value = parse_json(last)?;
    Ok(format!("{}\n", to_json_pretty(&value)))
}

fn record(path: &Path) -> Result<(), String> {
    let payload = fetch()?;
    let buckets = extract(&payload);
    let record = Json::Obj(vec![
        ("captured_at".to_string(), Json::Str(now_local_iso())),
        ("buckets".to_string(), Json::Arr(buckets.clone())),
    ]);

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let parent_existed = parent.exists();
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
            #[cfg(unix)]
            if !parent_existed {
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
                    .map_err(|error| format!("cannot chmod {}: {error}", parent.display()))?;
            }
            #[cfg(not(unix))]
            let _ = parent_existed;
        }
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut handle = opts
        .open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    writeln!(handle, "{}", to_json(&record))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    drop(handle);
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))?;

    for item in &buckets {
        let fraction = item
            .get("remaining_fraction")
            .and_then(Json::as_f64)
            .unwrap_or(0.0);
        let pct = fraction * 100.0;
        println!(
            "{:<26} {:<7} remaining {:5.1}%  reset {}",
            display(item.get("group")),
            display(item.get("window")),
            pct,
            display(item.get("reset_time"))
        );
    }
    println!("appended: {}", path.display());
    Ok(())
}

fn main() -> ExitCode {
    let mut show = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--show" => show = true,
            "-h" | "--help" => {
                println!("usage: agy-usage-log [-h] [--show]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("agy-usage-log: unrecognized argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let path = log_path();
    let result = if show {
        show_last(&path).map(|text| print!("{text}"))
    } else {
        record(&path)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
    }
}
