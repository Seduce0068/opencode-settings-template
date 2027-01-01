#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! Export the links that appeared in an OpenCode session.
//!
//! Reads the read-only session database and writes two TSV files plus a summary:
//!
//!   x-links.tsv     one row per unique X/Twitter post or article
//!   documents.tsv   one row per unique non-X URL (search/internal URLs filtered)
//!   summary.json    counts and the session id
//!
//! The archive is meant for later triage, not for redistribution. Snippets are
//! short context fragments from the session, not copies of the linked pages.
//!
//! Usage:
//!   session-links-export.rs [--session ses_...] [--out DIR] [--db PATH]

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

const SKIP_HOSTS: &[&str] = &[
    "127.0.0.1",
    "localhost",
    "t.co",
    "pbs.twimg.com",
    "abs.twimg.com",
    "video.twimg.com",
    "www.gstatic.com",
    "ssl.gstatic.com",
    "duckduckgo.com",
    "html.duckduckgo.com",
    "lite.duckduckgo.com",
    "www.bing.com",
    "www.google.com",
    "google.com",
    "search.example.invalid",
];
const SKIP_SUFFIXES: &[&str] = &[".example.invalid"];

// ---------------------------------------------------------------------------
// Minimal JSON (std only): parse and Python json.dumps-compatible serialize.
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
                .rev()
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

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Num(raw) => raw.parse().ok(),
            Json::Str(raw) => raw.parse().ok(),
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
        self.bump();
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
        let digits_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err("invalid number".to_string());
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            let fraction_start = self.pos;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == fraction_start {
                return Err("invalid number".to_string());
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            let exponent_start = self.pos;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == exponent_start {
                return Err("invalid number".to_string());
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        raw.parse::<f64>()
            .map_err(|_| format!("invalid number {raw}"))?;
        Ok(Json::Num(raw))
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.bump();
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
            if let Some((_, existing)) = fields.iter_mut().find(|(name, _)| name == &key) {
                *existing = value;
            } else {
                fields.push((key, value));
            }
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some('}') => return Ok(Json::Obj(fields)),
                _ => return Err("expected ',' or '}' in object".to_string()),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.bump();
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
    out
}

fn write_json(value: &Json, indent: Option<usize>, level: usize, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(raw) => out.push_str(raw),
        Json::Str(text) => {
            out.push('"');
            out.push_str(&escape_json(text));
            out.push('"');
        }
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
                out.push('"');
                out.push_str(&escape_json(key));
                out.push_str("\": ");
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

// ---------------------------------------------------------------------------
// URL scanning (equiv. Python regexes, std only).
// ---------------------------------------------------------------------------

fn slice_starts(chars: &[char], start: usize, pattern: &str) -> bool {
    let mut index = start;
    for expected in pattern.chars() {
        if chars.get(index).copied() != Some(expected) {
            return false;
        }
        index += 1;
    }
    true
}

fn slice_starts_ignore_ascii_case(chars: &[char], start: usize, pattern: &str) -> bool {
    let mut index = start;
    for expected in pattern.chars() {
        match chars.get(index).copied() {
            Some(actual) if actual.to_ascii_lowercase() == expected => {}
            _ => return false,
        }
        index += 1;
    }
    true
}

fn forbidden_url_char(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '\\' | ')' | ']')
}

fn find_urls(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut urls = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let scheme_len = if slice_starts(&chars, i, "https://") {
            Some(8)
        } else if slice_starts(&chars, i, "http://") {
            Some(7)
        } else {
            None
        };
        if let Some(length) = scheme_len {
            let start = i + length;
            let mut end = start;
            while end < chars.len() && !forbidden_url_char(chars[end]) {
                end += 1;
            }
            if end > start {
                urls.push(chars[i..end].iter().collect());
                i = end;
                continue;
            }
        }
        i += 1;
    }
    urls
}

fn is_x_url(url: &str) -> bool {
    let rest = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    rest.starts_with("x.com/") || rest.starts_with("twitter.com/")
}

fn find_post(url: &str) -> Option<(String, String)> {
    let chars: Vec<char> = url.chars().collect();
    for i in 0..chars.len() {
        for kind in ["status", "article"] {
            let pattern = format!("/{kind}/");
            if !slice_starts(&chars, i, &pattern) {
                continue;
            }
            let start = i + pattern.chars().count();
            let mut end = start;
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            if end > start {
                return Some((kind.to_string(), chars[start..end].iter().collect()));
            }
        }
    }
    None
}

fn find_author(url: &str) -> Option<String> {
    let chars: Vec<char> = url.chars().collect();
    for i in 0..chars.len() {
        for host in ["x.com/", "twitter.com/"] {
            if !slice_starts_ignore_ascii_case(&chars, i, host) {
                continue;
            }
            let start = i + host.chars().count();
            let mut end = start;
            while end < chars.len() && chars[end] != '/' {
                end += 1;
            }
            if end > start && end < chars.len() && chars[end] == '/' {
                return Some(chars[start..end].iter().collect());
            }
        }
    }
    None
}

fn is_document(url: &str) -> bool {
    if is_x_url(url) {
        return false;
    }
    let authority = authority_without_userinfo(url);
    let host = if authority.starts_with('[') {
        authority.to_string()
    } else {
        authority.split(':').next().unwrap_or("").to_lowercase()
    };
    if SKIP_HOSTS.contains(&host.as_str()) {
        return false;
    }
    if SKIP_SUFFIXES.iter().any(|suffix| host.ends_with(suffix)) {
        return false;
    }
    let octets: Vec<&str> = host.split('.').collect();
    if octets.len() == 4
        && octets
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    true
}

fn authority_without_userinfo(url: &str) -> &str {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let end = without_scheme
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(without_scheme.len());
    let authority = &without_scheme[..end];
    match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    }
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::new();
    let mut previous_whitespace = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !previous_whitespace {
                out.push(' ');
            }
            previous_whitespace = true;
        } else {
            out.push(c);
            previous_whitespace = false;
        }
    }
    out.trim().to_string()
}

fn snippet(text: &str, url: &str, width: usize) -> String {
    let Some(byte_index) = text.find(url) else {
        return String::new();
    };
    let char_index = text[..byte_index].chars().count();
    let start = char_index.saturating_sub(100);
    let end = char_index + width;
    let slice: String = text
        .chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    collapse_whitespace(&slice)
}

fn sanitize_tsv(value: &str) -> String {
    let mut out = String::new();
    let mut in_control = false;
    for c in value.chars() {
        if matches!(c, '\t' | '\r' | '\n') {
            if !in_control {
                out.push(' ');
            }
            in_control = true;
        } else {
            out.push(c);
            in_control = false;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// SQLite and paths.
// ---------------------------------------------------------------------------

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn escape_sql(text: &str) -> String {
    text.replace('\'', "''")
}

fn sqlite_query(db: &Path, sql: &str) -> Result<Vec<Json>, String> {
    let output = Command::new("sqlite3")
        .arg("-readonly")
        .arg("-json")
        .arg(db)
        .arg(sql)
        .output()
        .map_err(|error| format!("failed to run sqlite3: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "sqlite3 failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    match parse_json(&text)? {
        Json::Arr(items) => Ok(items),
        _ => Err("sqlite3 returned non-array JSON".to_string()),
    }
}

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

fn command_output(args: &[&str]) -> Option<String> {
    let output = Command::new("date").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn today_local() -> String {
    if let Some(text) = command_output(&["+%Y-%m-%d"]) {
        return text;
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

fn now_local_iso() -> String {
    if let Some(text) = command_output(&["+%Y-%m-%dT%H:%M:%S%:z"]) {
        return text;
    }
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

fn timestamp_local(ms: i64, cache: &mut HashMap<i64, String>) -> String {
    if let Some(text) = cache.get(&ms) {
        return text.clone();
    }
    let seconds = ms.div_euclid(1000);
    let rendered = command_output(&["-d", &format!("@{seconds}"), "+%Y-%m-%d %H:%M"])
        .unwrap_or_else(|| {
            let days = seconds.div_euclid(86_400);
            let rem = seconds.rem_euclid(86_400);
            let (year, month, day) = civil_from_days(days);
            format!(
                "{year:04}-{month:02}-{day:02} {:02}:{:02}",
                rem / 3600,
                (rem % 3600) / 60
            )
        });
    cache.insert(ms, rendered.clone());
    rendered
}

fn write_private_text(path: &Path, content: &str) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(true).write(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut handle = opts
        .open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    handle
        .write_all(content.as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    drop(handle);
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Link records.
// ---------------------------------------------------------------------------

struct XRecord {
    kind: String,
    id: String,
    first: i64,
    last: i64,
    count: u64,
    sources: BTreeMap<String, u64>,
    snippet: String,
    author: String,
}

struct DocRecord {
    url: String,
    first: i64,
    last: i64,
    count: u64,
    sources: BTreeMap<String, u64>,
}

fn add_x(
    records: &mut Vec<XRecord>,
    index: &mut BTreeMap<(String, String), usize>,
    url: &str,
    ts: i64,
    source: &str,
    text: &str,
) {
    if !is_x_url(url) {
        return;
    }
    let Some((kind, id)) = find_post(url) else {
        return;
    };
    let key = (kind, id);
    let position = if let Some(&position) = index.get(&key) {
        position
    } else {
        records.push(XRecord {
            kind: key.0.clone(),
            id: key.1.clone(),
            first: ts,
            last: ts,
            count: 0,
            sources: BTreeMap::new(),
            snippet: String::new(),
            author: String::new(),
        });
        let position = records.len() - 1;
        index.insert(key, position);
        position
    };
    let record = &mut records[position];
    record.first = record.first.min(ts);
    record.last = record.last.max(ts);
    record.count += 1;
    *record.sources.entry(source.to_string()).or_insert(0) += 1;
    if let Some(author) = find_author(url) {
        if !matches!(author.as_str(), "i" | "intent" | "hashtag" | "search") {
            record.author = author;
        }
    }
    if record.snippet.is_empty() {
        record.snippet = snippet(text, url, 180);
    }
}

fn add_document(
    records: &mut Vec<DocRecord>,
    index: &mut BTreeMap<String, usize>,
    url: &str,
    ts: i64,
    source: &str,
) {
    let clean = url.trim_end_matches(&['.', ',', ';', ':'][..]);
    if !is_document(clean) {
        return;
    }
    let position = if let Some(&position) = index.get(clean) {
        position
    } else {
        records.push(DocRecord {
            url: clean.to_string(),
            first: ts,
            last: ts,
            count: 0,
            sources: BTreeMap::new(),
        });
        let position = records.len() - 1;
        index.insert(clean.to_string(), position);
        position
    };
    let record = &mut records[position];
    record.first = record.first.min(ts);
    record.last = record.last.max(ts);
    record.count += 1;
    *record.sources.entry(source.to_string()).or_insert(0) += 1;
}

fn sources_joined(sources: &BTreeMap<String, u64>) -> String {
    sources.keys().cloned().collect::<Vec<_>>().join(",")
}

fn write_tsv(path: &Path, header: &[&str], rows: &[Vec<String>]) -> Result<(), String> {
    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(header.join("\t"));
    for row in rows {
        let fields: Vec<String> = row.iter().map(|field| sanitize_tsv(field)).collect();
        lines.push(fields.join("\t"));
    }
    write_private_text(path, &(lines.join("\n") + "\n"))
}

fn usage() -> &'static str {
    "usage: session-links-export [-h] [--session SESSION] [--out OUT] [--db DB]"
}

struct Args {
    session: String,
    out: PathBuf,
    db: PathBuf,
}

enum ParsedArgs {
    Help,
    Run(Args),
}

fn parse_args() -> Result<ParsedArgs, String> {
    let raw: Vec<String> = env::args().skip(1).collect();
    let mut session: Option<String> = env::var("OPENCODE_SESSION_ID").ok();
    let mut out = home().join(".local/share/session-archive");
    let mut db = home().join(".local/share/opencode/opencode.db");
    let mut index = 0;
    while index < raw.len() {
        let arg = &raw[index];
        if arg == "-h" || arg == "--help" {
            return Ok(ParsedArgs::Help);
        }
        let (name, inline) = if let Some(rest) = arg.strip_prefix("--") {
            match rest.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value.to_string())),
                None => (arg.clone(), None),
            }
        } else {
            (arg.clone(), None)
        };
        let mut take_value = |name: &str| -> Result<String, String> {
            if let Some(value) = inline.as_ref() {
                return Ok(value.clone());
            }
            index += 1;
            raw.get(index)
                .cloned()
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };
        match name.as_str() {
            "--session" => session = Some(take_value("--session")?),
            "--out" => out = PathBuf::from(take_value("--out")?),
            "--db" => db = PathBuf::from(take_value("--db")?),
            other => return Err(format!("unrecognized arguments: {other}")),
        }
        index += 1;
    }
    let session = match session {
        Some(value) if !value.is_empty() => value,
        _ => return Err("no session id (pass --session)".to_string()),
    };
    Ok(ParsedArgs::Run(Args { session, out, db }))
}

fn run(args: Args) -> Result<(), String> {
    let db = fs::canonicalize(&args.db).unwrap_or_else(|_| args.db.clone());
    let session_sql = escape_sql(&args.session);

    let mut x_records: Vec<XRecord> = Vec::new();
    let mut x_index: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut doc_records: Vec<DocRecord> = Vec::new();
    let mut doc_index: BTreeMap<String, usize> = BTreeMap::new();

    let message_sql = format!(
        "SELECT time_created, data FROM session_message WHERE session_id='{session_sql}' AND type='user';"
    );
    for row in sqlite_query(&db, &message_sql)? {
        let ts = row.get("time_created").and_then(Json::as_i64).unwrap_or(0);
        let Some(data) = row.get("data").and_then(Json::as_str) else {
            continue;
        };
        let Ok(payload) = parse_json(data) else {
            continue;
        };
        let text = to_json(&payload);
        for url in find_urls(&text) {
            add_x(&mut x_records, &mut x_index, &url, ts, "user", &text);
            add_document(&mut doc_records, &mut doc_index, &url, ts, "user");
        }
    }

    let part_sql = format!(
        "SELECT time_created, type, data FROM session_part WHERE session_id='{session_sql}' AND type='tool';"
    );
    for row in sqlite_query(&db, &part_sql)? {
        let ts = row.get("time_created").and_then(Json::as_i64).unwrap_or(0);
        let kind = row.get("type").and_then(Json::as_str).unwrap_or("tool");
        let Some(data) = row.get("data").and_then(Json::as_str) else {
            continue;
        };
        let Ok(payload) = parse_json(data) else {
            continue;
        };
        let name = match payload.get("name") {
            Some(Json::Str(text)) => text.clone(),
            _ => kind.to_string(),
        };
        let input = payload.get("state").and_then(|state| state.get("input"));
        let mut urls: Vec<String> = Vec::new();
        if name == "webfetch" {
            if let Some(url) = input
                .and_then(|value| value.get("url"))
                .and_then(Json::as_str)
            {
                urls.push(url.to_string());
            }
        }
        let command = input
            .and_then(|value| value.get("command"))
            .and_then(Json::as_str);
        if let Some(command) = command {
            if command.contains("curl") || command.contains("x_thread") {
                urls.extend(find_urls(command));
            }
        }
        for url in urls {
            let text = match command {
                Some(command) if !command.is_empty() => command,
                _ => url.as_str(),
            };
            add_x(&mut x_records, &mut x_index, &url, ts, &name, text);
            add_document(&mut doc_records, &mut doc_index, &url, ts, &name);
        }
    }

    let mut stamp_cache: HashMap<i64, String> = HashMap::new();
    let mut x_rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        String,
        u64,
        String,
        String,
    )> = x_records
        .iter()
        .map(|record| {
            (
                timestamp_local(record.first, &mut stamp_cache),
                timestamp_local(record.last, &mut stamp_cache),
                record.author.clone(),
                record.kind.clone(),
                record.id.clone(),
                format!(
                    "https://x.com/{}/{}/{}",
                    if record.author.is_empty() {
                        "i"
                    } else {
                        &record.author
                    },
                    record.kind,
                    record.id
                ),
                record.count,
                sources_joined(&record.sources),
                record.snippet.clone(),
            )
        })
        .collect();
    x_rows.sort_by(|left, right| {
        (left.0.as_str(), left.3.as_str(), left.4.as_str()).cmp(&(
            right.0.as_str(),
            right.3.as_str(),
            right.4.as_str(),
        ))
    });

    let mut doc_rows: Vec<(String, String, String, String, u64, String)> = doc_records
        .iter()
        .map(|record| {
            let host = authority_without_userinfo(&record.url).to_string();
            (
                timestamp_local(record.first, &mut stamp_cache),
                timestamp_local(record.last, &mut stamp_cache),
                host,
                record.url.clone(),
                record.count,
                sources_joined(&record.sources),
            )
        })
        .collect();
    doc_rows.sort_by(|left, right| left.0.cmp(&right.0));

    let out = args.out.join(today_local());
    fs::create_dir_all(&out)
        .map_err(|error| format!("cannot create {}: {error}", out.display()))?;
    #[cfg(unix)]
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("cannot chmod {}: {error}", out.display()))?;

    let x_table: Vec<Vec<String>> = x_rows
        .iter()
        .map(|row| {
            vec![
                row.0.clone(),
                row.1.clone(),
                row.2.clone(),
                row.3.clone(),
                row.4.clone(),
                row.5.clone(),
                row.6.to_string(),
                row.7.clone(),
                row.8.clone(),
            ]
        })
        .collect();
    let doc_table: Vec<Vec<String>> = doc_rows
        .iter()
        .map(|row| {
            vec![
                row.0.clone(),
                row.1.clone(),
                row.2.clone(),
                row.3.clone(),
                row.4.to_string(),
                row.5.clone(),
            ]
        })
        .collect();
    write_tsv(
        &out.join("x-links.tsv"),
        &[
            "first", "last", "author", "kind", "id", "url", "count", "sources", "snippet",
        ],
        &x_table,
    )?;
    write_tsv(
        &out.join("documents.tsv"),
        &["first", "last", "host", "url", "count", "sources"],
        &doc_table,
    )?;

    let user_pasted_x = x_rows
        .iter()
        .filter(|row| row.7.split(',').any(|source| source == "user"))
        .count();
    let summary = Json::Obj(vec![
        ("session".to_string(), Json::Str(args.session.clone())),
        ("generated_at".to_string(), Json::Str(now_local_iso())),
        ("x_links".to_string(), Json::Num(x_rows.len().to_string())),
        (
            "documents".to_string(),
            Json::Num(doc_rows.len().to_string()),
        ),
        (
            "user_pasted_x".to_string(),
            Json::Num(user_pasted_x.to_string()),
        ),
    ]);
    write_private_text(
        &out.join("summary.json"),
        &(to_json_pretty(&summary) + "\n"),
    )?;
    println!("{}", to_json(&summary));
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(ParsedArgs::Help) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Ok(ParsedArgs::Run(args)) => args,
        Err(message) => {
            eprintln!("session-links-export: {message}");
            return ExitCode::from(2);
        }
    };
    if !args.db.exists() {
        eprintln!(
            "session-links-export: database not found: {}",
            args.db.display()
        );
        return ExitCode::from(2);
    }
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("session-links-export: {message}");
            ExitCode::from(1)
        }
    }
}
