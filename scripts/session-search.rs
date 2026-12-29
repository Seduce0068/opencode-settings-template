#!/usr/bin/env rust-script
#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

// ---------- minimal JSON parser (same as session-links-export) ----------
#[derive(Clone)]
#[allow(dead_code)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn get(&self, key: &str) -> Option<&JsonValue> {
        if let JsonValue::Object(items) = self {
            for (k, v) in items {
                if k == key {
                    return Some(v);
                }
            }
        }
        None
    }
    fn as_str(&self) -> Option<&str> {
        if let JsonValue::Str(s) = self {
            Some(s)
        } else {
            None
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            JsonValue::Number(s) => s.parse().ok(),
            JsonValue::Str(s) => s.parse().ok(),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&Vec<JsonValue>> {
        if let JsonValue::Array(v) = self {
            Some(v)
        } else {
            None
        }
    }
}

struct Parser {
    chars: Vec<char>,
    i: usize,
}

impl Parser {
    fn new(s: &str) -> Self {
        Parser {
            chars: s.chars().collect(),
            i: 0,
        }
    }
    fn parse(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        self.parse_value()
    }
    fn skip_ws(&mut self) {
        while self.i < self.chars.len() && self.chars[self.i].is_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<char> {
        if self.i < self.chars.len() {
            Some(self.chars[self.i])
        } else {
            None
        }
    }
    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => self.parse_string().map(JsonValue::Str),
            Some('t') | Some('f') => self.parse_bool(),
            Some('n') => self.parse_null(),
            Some(_) => self.parse_number(),
            None => Err("unexpected eof".into()),
        }
    }
    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some('"') {
            return Err("expected string".into());
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.chars.len() {
            let c = self.chars[self.i];
            self.i += 1;
            if c == '"' {
                return Ok(out);
            }
            if c == '\\' {
                if self.i >= self.chars.len() {
                    return Err("bad escape".into());
                }
                let e = self.chars[self.i];
                self.i += 1;
                match e {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        if self.i + 4 > self.chars.len() {
                            return Err("bad unicode".into());
                        }
                        let hex: String = self.chars[self.i..self.i + 4].iter().collect();
                        self.i += 4;
                        if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(cp) {
                                out.push(ch);
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else {
                            return Err("bad hex".into());
                        }
                    }
                    _ => return Err("bad escape".into()),
                }
            } else {
                out.push(c);
            }
        }
        Err("unterminated string".into())
    }
    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.i += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some('}') {
            self.i += 1;
            return Ok(JsonValue::Object(items));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(':') {
                return Err("expected colon".into());
            }
            self.i += 1;
            let val = self.parse_value()?;
            items.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.i += 1;
                }
                Some('}') => {
                    self.i += 1;
                    break;
                }
                _ => return Err("expected , or }".into()),
            }
        }
        Ok(JsonValue::Object(items))
    }
    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.i += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.i += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.i += 1;
                }
                Some(']') => {
                    self.i += 1;
                    break;
                }
                _ => return Err("expected , or ]".into()),
            }
        }
        Ok(JsonValue::Array(items))
    }
    fn parse_bool(&mut self) -> Result<JsonValue, String> {
        if self.chars[self.i..].starts_with(&['t', 'r', 'u', 'e']) {
            self.i += 4;
            Ok(JsonValue::Bool(true))
        } else if self.chars[self.i..].starts_with(&['f', 'a', 'l', 's', 'e']) {
            self.i += 5;
            Ok(JsonValue::Bool(false))
        } else {
            Err("expected bool".into())
        }
    }
    fn parse_null(&mut self) -> Result<JsonValue, String> {
        if self.chars[self.i..].starts_with(&['n', 'u', 'l', 'l']) {
            self.i += 4;
            Ok(JsonValue::Null)
        } else {
            Err("expected null".into())
        }
    }
    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.i;
        while self.i < self.chars.len() {
            let c = self.chars[self.i];
            if c.is_ascii_digit() || c == '-' || c == '+' || c == '.' || c == 'e' || c == 'E' {
                self.i += 1;
            } else {
                break;
            }
        }
        let s: String = self.chars[start..self.i].iter().collect();
        if s.is_empty() {
            Err("expected number".into())
        } else {
            Ok(JsonValue::Number(s))
        }
    }
}

fn parse_json(s: &str) -> Result<JsonValue, String> {
    let mut p = Parser::new(s);
    p.parse()
}

// ---------- helpers ----------

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn escape_sql(s: &str) -> String {
    s.replace('\0', "").replace('\'', "''")
}

fn run_sqlite_stdin(db: &PathBuf, extra_args: &[&str], sql: &str) -> Result<String, String> {
    let mut cmd = Command::new("sqlite3");
    cmd.arg("-bail");
    cmd.args(extra_args);
    cmd.arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let trimmed = sql.trim_end();
        stdin
            .write_all(trimmed.as_bytes())
            .map_err(|e| e.to_string())?;
        if !trimmed.ends_with(';') {
            stdin.write_all(b";").map_err(|e| e.to_string())?;
        }
        stdin.write_all(b"\n").map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn sqlite_exec(db: &PathBuf, sql: &str) -> Result<(), String> {
    run_sqlite_stdin(db, &[], sql).map(|_| ())
}

fn sqlite_query(db: &PathBuf, sql: &str) -> Result<String, String> {
    run_sqlite_stdin(db, &["-json"], sql)
}

fn text_of(v: &JsonValue) -> Option<String> {
    if let JsonValue::Object(items) = v {
        // find text
        for (k, val) in items {
            if k == "text" {
                if let Some(s) = val.as_str() {
                    return Some(s.to_string());
                }
            }
        }
        // content array
        for (k, val) in items {
            if k == "content" {
                if let Some(arr) = val.as_array() {
                    let mut chunks = Vec::new();
                    for c in arr {
                        if let JsonValue::Object(ci) = c {
                            for (ck, cv) in ci {
                                if ck == "text" {
                                    if let Some(s) = cv.as_str() {
                                        chunks.push(s.to_string());
                                    }
                                }
                            }
                        }
                    }
                    if !chunks.is_empty() {
                        return Some(chunks.join("\n"));
                    }
                }
            }
        }
    }
    None
}


fn main() -> ExitCode {
    let source = env::var("OPENCODE_DB")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share/opencode/opencode.db"));
    let index = env::var("OPENCODE_SESSION_INDEX")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share/opencode/session-index.db"));

    // parse args
    let args: Vec<String> = env::args().collect();
    let mut query: Option<String> = None;
    let mut limit: i64 = 10;
    let mut rebuild = false;
    let mut stats = false;
    let mut json_out = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--limit" => {
                if i + 1 < args.len() {
                    limit = args[i + 1].parse().unwrap_or(10);
                    i += 2;
                    continue;
                }
            }
            "--rebuild" => {
                rebuild = true;
                i += 1;
                continue;
            }
            "--stats" => {
                stats = true;
                i += 1;
                continue;
            }
            "--json" => {
                json_out = true;
                i += 1;
                continue;
            }
            _ => {
                if query.is_none() {
                    query = Some(args[i].clone());
                }
                i += 1;
                continue;
            }
        }
    }

    if !source.exists() {
        eprintln!("source not found: {}", source.display());
        return ExitCode::from(1);
    }

    // connect index: ensure parent
    if let Some(parent) = index.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let schema = "CREATE VIRTUAL TABLE IF NOT EXISTS docs USING fts5(\n  text,\n  session_id UNINDEXED,\n  message_id UNINDEXED,\n  role UNINDEXED,\n  time_created UNINDEXED,\n  tokenize='trigram'\n);\nCREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);";
    if let Err(e) = sqlite_exec(&index, schema) {
        eprintln!("index schema error: {e}");
        return ExitCode::FAILURE;
    }

    // count docs
    let count_sql = "SELECT count(*) AS c FROM docs;";
    let count_text = sqlite_query(&index, count_sql).unwrap_or_default();
    let mut doc_count: i64 = 0;
    if let Ok(v) = parse_json(count_text.trim()) {
        if let Some(arr) = v.as_array() {
            if let Some(first) = arr.first() {
                if let Some(n) = first.get("c").and_then(|x| x.as_i64()) {
                    doc_count = n;
                }
            }
        }
    }

    if rebuild || doc_count == 0 {
        // rebuild
        // delete
        if let Err(e) = sqlite_exec(&index, "DELETE FROM docs;") {
            eprintln!("index clear error: {e}");
            return ExitCode::FAILURE;
        }
        let mut rows_inserted = 0i64;
        // session_message
        let sql = "SELECT session_id, id, type, time_created, data FROM session_message WHERE type IN ('user','system','synthetic');".to_string();
        let src_text = sqlite_query(&source, &sql).unwrap_or_default();
        let mut sql_batch = String::new();
        if let Ok(v) = parse_json(src_text.trim()) {
            if let Some(arr) = v.as_array() {
                for row in arr {
                    let session_id = row.get("session_id").and_then(|x| x.as_str()).unwrap_or("");
                    let id = row.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    let r#type = row.get("type").and_then(|x| x.as_str()).unwrap_or("");
                    let time_created = row.get("time_created").and_then(|x| x.as_i64()).unwrap_or(0);
                    let data = row.get("data").and_then(|x| x.as_str()).unwrap_or("");
                    let parsed = parse_json(data).ok();
                    let t = parsed.as_ref().and_then(text_of);
                    if let Some(text) = t {
                        if !text.trim().is_empty() {
                            sql_batch.push_str(&format!(
                                "INSERT INTO docs(text, session_id, message_id, role, time_created) VALUES ('{}','{}','{}','{}',{});\n",
                                escape_sql(&text),
                                escape_sql(session_id),
                                escape_sql(id),
                                escape_sql(r#type),
                                time_created
                            ));
                            rows_inserted += 1;
                        }
                    }
                }
            }
        }
        // session_part text
        let sql2 = "SELECT session_id, message_id, type, time_created, data FROM session_part WHERE type = 'text';".to_string();
        let src_text2 = sqlite_query(&source, &sql2).unwrap_or_default();
        if let Ok(v) = parse_json(src_text2.trim()) {
            if let Some(arr) = v.as_array() {
                for row in arr {
                    let session_id = row.get("session_id").and_then(|x| x.as_str()).unwrap_or("");
                    let message_id = row.get("message_id").and_then(|x| x.as_str()).unwrap_or("");
                    let time_created = row.get("time_created").and_then(|x| x.as_i64()).unwrap_or(0);
                    let data = row.get("data").and_then(|x| x.as_str()).unwrap_or("");
                    let parsed = parse_json(data).ok();
                    let t = parsed.as_ref().and_then(text_of);
                    if let Some(text) = t {
                        if !text.trim().is_empty() {
                            sql_batch.push_str(&format!(
                                "INSERT INTO docs(text, session_id, message_id, role, time_created) VALUES ('{}','{}','{}','{}',{});\n",
                                escape_sql(&text),
                                escape_sql(session_id),
                                escape_sql(message_id),
                                escape_sql("assistant"),
                                time_created
                            ));
                            rows_inserted += 1;
                        }
                    }
                }
            }
        }
        if !sql_batch.is_empty() {
            // wrap in transaction
            let full = format!("BEGIN;\n{}COMMIT;\n", sql_batch);
            if let Err(e) = sqlite_exec(&index, &full) {
                eprintln!("index insert error: {e}");
                return ExitCode::FAILURE;
            }
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = sqlite_exec(
            &index,
            &format!(
                "INSERT OR REPLACE INTO meta(key,value) VALUES('built_at','{}');",
                now
            ),
        );
        eprintln!("indexed {} documents into {}", rows_inserted, index.display());
    }

    if stats {
        // count
        let ct = sqlite_query(&index, "SELECT count(*) AS c FROM docs;").unwrap_or_default();
        let mut n = 0i64;
        if let Ok(v) = parse_json(ct.trim()) {
            if let Some(arr) = v.as_array() {
                if let Some(first) = arr.first() {
                    if let Some(x) = first.get("c").and_then(|y| y.as_i64()) {
                        n = x;
                    }
                }
            }
        }
        println!("documents: {}", n);
        println!("index: {}", index.display());
        return ExitCode::SUCCESS;
    }

    let q = match query {
        Some(q) => q,
        None => {
            // print help-ish
            eprintln!("usage: session-search.rs [query] [-n N] [--rebuild] [--stats] [--json]");
            return ExitCode::from(2);
        }
    };

    // search
    let rows_text = if q.trim().len() < 3 {
        let sql = format!(
            "SELECT session_id, role, time_created, text FROM docs WHERE text LIKE '%{}%' ORDER BY time_created DESC LIMIT {};",
            escape_sql(&q),
            limit
        );
        sqlite_query(&index, &sql).unwrap_or_default()
    } else {
        let sql = format!(
            "SELECT session_id, role, time_created, snippet(docs, 0, '[', ']', '…', 24) AS text FROM docs WHERE docs MATCH '{}' ORDER BY rank LIMIT {};",
            escape_sql(&q),
            limit
        );
        sqlite_query(&index, &sql).unwrap_or_default()
    };

    // collect session ids for titles
    let mut session_ids: Vec<String> = Vec::new();
    let mut parsed_rows: Vec<JsonValue> = Vec::new();
    if let Ok(v) = parse_json(rows_text.trim()) {
        if let Some(arr) = v.as_array() {
            for row in arr {
                parsed_rows.push(row.clone());
                if let Some(sid) = row.get("session_id").and_then(|x| x.as_str()) {
                    if !session_ids.contains(&sid.to_string()) {
                        session_ids.push(sid.to_string());
                    }
                }
            }
        }
    }

    // titles
    let mut titles: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    if !session_ids.is_empty() {
        let in_list = session_ids
            .iter()
            .map(|s| format!("'{}'", escape_sql(s)))
            .collect::<Vec<_>>()
            .join(",");
        let tsql = format!("SELECT id, title FROM session_v2 WHERE id IN ({});", in_list);
        let ttext = sqlite_query(&source, &tsql).unwrap_or_default();
        if let Ok(v) = parse_json(ttext.trim()) {
            if let Some(arr) = v.as_array() {
                for row in arr {
                    let id = row.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    let title = row.get("title").and_then(|x| x.as_str()).unwrap_or("");
                    titles.insert(id.to_string(), title.to_string());
                }
            }
        }
    }

    // print results below

    if json_out {
        // Build JSON array manually
        let mut json = String::from("[");
        let mut first = true;
        for row in &parsed_rows {
            let sid = row.get("session_id").and_then(|x| x.as_str()).unwrap_or("");
            let role = row.get("role").and_then(|x| x.as_str()).unwrap_or("");
            let time_ms = row.get("time_created").and_then(|x| x.as_i64()).unwrap_or(0);
            let snippet = row.get("text").and_then(|x| x.as_str()).unwrap_or("");
            let title = titles.get(sid).cloned().unwrap_or_default();
            let time_str = Command::new("date")
                .args(["-d", &format!("@{}", time_ms / 1000), "+%Y-%m-%d %H:%M"])
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if !first {
                json.push(',');
            }
            first = false;
            json.push_str(&format!(
                "{{\"session_id\":\"{}\",\"title\":\"{}\",\"role\":\"{}\",\"time\":\"{}\",\"snippet\":\"{}\"}}",
                escape_json(sid),
                escape_json(&title),
                escape_json(role),
                escape_json(&time_str),
                escape_json(snippet)
            ));
        }
        json.push(']');
        println!("{}", json);
    } else {
        for (i, row) in parsed_rows.iter().enumerate() {
            let sid = row.get("session_id").and_then(|x| x.as_str()).unwrap_or("");
            let role = row.get("role").and_then(|x| x.as_str()).unwrap_or("");
            let time_ms = row.get("time_created").and_then(|x| x.as_i64()).unwrap_or(0);
            let snippet = row.get("text").and_then(|x| x.as_str()).unwrap_or("");
            let title = titles.get(sid).cloned().unwrap_or_default();
            let time_str = Command::new("date")
                .args(["-d", &format!("@{}", time_ms / 1000), "+%Y-%m-%d %H:%M"])
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            println!("{}. {} [{}] {}", i + 1, time_str, role, title);
            println!("   {}", snippet.replace('\n', " "));
            println!("   session: {}", sid);
        }
    }

    ExitCode::SUCCESS
}

fn escape_json(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}
