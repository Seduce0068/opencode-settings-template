#!/usr/bin/env rust-script
//! High-intelligence routing wrapper around the Antigravity CLI (`agy`).
//!
//! Routes tasks by role profile (`plan`, `design`, `review`, `security`, `judge`)
//! to the appropriate Gemini / Claude model, enforces JSON Schema output for
//! automated gating, and supports `--batch` NDJSON streaming over `stream-json`.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::io::{self, BufRead, Read, Write};
use std::process::{Command, Stdio};

const DEFAULT_JUDGE_SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"#,
    r#""verdict":{"type":"string","enum":["approve","revise","escalate_to_human"]},"#,
    r#""confidence":{"type":"string","enum":["high","medium","low"]},"#,
    r#""rationale":{"type":"string"},"#,
    r#""findings":{"type":"array","items":{"type":"string"}},"#,
    r#""next_actions":{"type":"array","items":{"type":"string"}},"#,
    r#""human_reason":{"type":"string"}"#,
    r#"},"required":["verdict","confidence","rationale","findings","next_actions","human_reason"],"#,
    r#""additionalProperties":false}"#
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Plan,
    Design,
    Review,
    Security,
    Judge,
}

impl Profile {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "plan" => Ok(Self::Plan),
            "design" => Ok(Self::Design),
            "review" => Ok(Self::Review),
            "security" => Ok(Self::Security),
            "judge" => Ok(Self::Judge),
            other => Err(format!(
                "unknown profile `{other}` (expected: plan, design, review, security, judge)"
            )),
        }
    }

    fn default_model(self) -> &'static str {
        match self {
            Self::Plan | Self::Design => "gemini-4-neon-high",
            Self::Review | Self::Judge => "claude-sonnet-5-5-high",
            Self::Security => "claude-opus-5-5-high",
        }
    }

    fn default_effort(self) -> &'static str {
        "high"
    }

    fn default_schema(self) -> Option<&'static str> {
        match self {
            Self::Judge => Some(DEFAULT_JUDGE_SCHEMA),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn write_json(&self, out: &mut String, indent: usize, pretty: bool) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Num(n) => out.push_str(n),
            Self::Str(s) => write_json_str(s, out),
            Self::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        push_indent(out, indent + 2);
                    }
                    v.write_json(out, indent + 2, pretty);
                }
                if pretty {
                    out.push('\n');
                    push_indent(out, indent);
                }
                out.push(']');
            }
            Self::Obj(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        push_indent(out, indent + 2);
                    }
                    write_json_str(k, out);
                    out.push(':');
                    if pretty {
                        out.push(' ');
                    }
                    v.write_json(out, indent + 2, pretty);
                }
                if pretty {
                    out.push('\n');
                    push_indent(out, indent);
                }
                out.push('}');
            }
        }
    }

    fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            Self::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
}

fn push_indent(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push(' ');
    }
}

fn write_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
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

    fn parse_full(input: &'a str) -> Result<JsonVal, String> {
        let mut p = Self::new(input);
        p.skip_ws();
        let val = p.parse_val()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes at offset {}", p.pos));
        }
        Ok(val)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, expected: u8) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(format!(
                "expected '{}' at {}, got '{}'",
                expected as char, self.pos, b as char
            )),
            None => Err(format!("expected '{}' at EOF", expected as char)),
        }
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_lit(b"null", JsonVal::Null),
            Some(b't') => self.parse_lit(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.parse_lit(b"false", JsonVal::Bool(false)),
            Some(b'"') => self.parse_str().map(JsonVal::Str),
            Some(b'[') => self.parse_arr(),
            Some(b'{') => self.parse_obj(),
            Some(b'-' | b'0'..=b'9') => self.parse_num(),
            Some(b) => Err(format!("unexpected byte '{}' at {}", b as char, self.pos)),
            None => Err("unexpected EOF".to_string()),
        }
    }

    fn parse_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.peek().ok_or("unterminated escape")?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let cp = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&cp) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err("missing low surrogate".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low surrogate".to_string());
                            }
                            let combined =
                                0x10000 + (((cp as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            let ch = char::from_u32(combined).ok_or("invalid unicode scalar")?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(cp as u32).ok_or("invalid unicode scalar")?;
                            out.push(ch);
                        }
                    }
                    other => return Err(format!("invalid escape '\\{}'", other as char)),
                }
            } else if b < 0x20 {
                return Err(format!("unescaped control byte at {}", self.pos));
            } else {
                let s = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| "invalid utf-8 in json string")?;
                let ch = s.chars().next().ok_or("unexpected EOF")?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("incomplete \\uXXXX escape".to_string());
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid hex escape")?;
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| format!("invalid hex `{s}`"))
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number utf-8")?;
        Ok(JsonVal::Num(s.to_string()))
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.expect(b'[')?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.expect(b'{')?;
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let k = self.parse_str()?;
            self.skip_ws();
            self.expect(b':')?;
            let v = self.parse_val()?;
            entries.push((k, v));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

struct Config {
    profile: Profile,
    model: Option<String>,
    effort: Option<String>,
    mode: String,
    timeout: Option<String>,
    schema: Option<String>,
    output_format: Option<String>,
    raw: bool,
    batch: bool,
    read_stdin: bool,
    dry_run: bool,
    prompt_parts: Vec<String>,
}

fn print_help() {
    println!(
        "\
agy-judge — Antigravity high-intelligence task & decision router

USAGE:
  agy-judge [OPTIONS] [PROMPT...]
  echo \"prompt\" | agy-judge [OPTIONS] --stdin
  printf \"p1\\np2\\n\" | agy-judge [OPTIONS] --batch

OPTIONS:
  --profile <name>        plan | design | review | security | judge (default: judge)
                          - plan/design : gemini-4-neon-high  (architecture / decomposition)
                          - review      : claude-sonnet-5-5-high (diff / test audit)
                          - security    : claude-opus-5-5-high   (deep security / root cause)
                          - judge       : claude-sonnet-5-5-high + enforced verdict JSON schema
  --model <id>            Override model ID
  --effort <level>        low | medium | high | xhigh | max (default: high)
  --mode <mode>           plan | accept-edits | auto (default: plan)
  --timeout <dur>         e.g. 90s, 3m (maps to agy --print-timeout)
  --schema <json|path>    Enforce custom JSON schema (sets --output-format json)
  --output-format <fmt>   text | json | stream-json
  --raw                   Print raw agy output without extracting structured_output
  --batch                 Read 1 prompt per line from stdin and run over stream-json
  --stdin                 Read entire prompt from stdin
  --dry-run               Print the underlying agy command (and sample NDJSON) and exit
  -h, --help              Show this help"
    );
}

fn parse_args() -> Result<Option<Config>, String> {
    let mut args = env::args().skip(1);
    let mut cfg = Config {
        profile: Profile::Judge,
        model: None,
        effort: None,
        mode: "plan".to_string(),
        timeout: None,
        schema: None,
        output_format: None,
        raw: false,
        batch: false,
        read_stdin: false,
        dry_run: false,
        prompt_parts: Vec::new(),
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "--profile" => {
                let v = args.next().ok_or("--profile requires a value")?;
                cfg.profile = Profile::parse(&v)?;
            }
            "--model" => {
                cfg.model = Some(args.next().ok_or("--model requires a value")?);
            }
            "--effort" => {
                let v = args.next().ok_or("--effort requires a value")?;
                if !matches!(v.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                    return Err(format!("invalid --effort `{v}`"));
                }
                cfg.effort = Some(v);
            }
            "--mode" => {
                let v = args.next().ok_or("--mode requires a value")?;
                if !matches!(v.as_str(), "plan" | "accept-edits" | "auto") {
                    return Err(format!("invalid --mode `{v}`"));
                }
                cfg.mode = v;
            }
            "--timeout" => {
                cfg.timeout = Some(args.next().ok_or("--timeout requires a value")?);
            }
            "--schema" => {
                cfg.schema = Some(args.next().ok_or("--schema requires a value")?);
            }
            "--output-format" => {
                let v = args.next().ok_or("--output-format requires a value")?;
                if !matches!(v.as_str(), "text" | "json" | "stream-json") {
                    return Err(format!("invalid --output-format `{v}`"));
                }
                cfg.output_format = Some(v);
            }
            "--raw" => cfg.raw = true,
            "--batch" => cfg.batch = true,
            "--stdin" => cfg.read_stdin = true,
            "--dry-run" => cfg.dry_run = true,
            "--" => {
                cfg.prompt_parts.extend(args);
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` (use --help)"));
            }
            pos => cfg.prompt_parts.push(pos.to_string()),
        }
    }
    Ok(Some(cfg))
}

fn build_ndjson_line(prompt: &str) -> String {
    let mut out = String::with_capacity(prompt.len() + 64);
    out.push_str(r#"{"event":"user","message":{"role":"user","content":[{"type":"text","text":"#);
    write_json_str(prompt, &mut out);
    out.push_str("}]}}");
    out
}

fn render_command(bin: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(shell_quote(bin));
    for a in args {
        parts.push(shell_quote(a));
    }
    parts.join(" ")
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':'))
    {
        s.to_string()
    } else {
        let escaped = s.replace('\'', "'\"'\"'");
        format!("'{escaped}'")
    }
}

fn format_structured_json(stdout_raw: &str) -> Result<String, String> {
    let trimmed = stdout_raw.trim();
    if trimmed.is_empty() {
        return Err("empty stdout from agy".to_string());
    }
    let val = JsonParser::parse_full(trimmed)
        .map_err(|e| format!("failed to parse agy json output ({e}): {trimmed}"))?;
    if let Some(status) = val.get("status").and_then(JsonVal::as_str)
        && status != "SUCCESS"
    {
        let err = val
            .get("error")
            .and_then(JsonVal::as_str)
            .unwrap_or("unknown agy error");
        return Err(format!("agy returned status={status}: {err}"));
    }
    if let Some(so) = val.get("structured_output") {
        let mut pretty = String::new();
        so.write_json(&mut pretty, 0, true);
        pretty.push('\n');
        return Ok(pretty);
    }
    if let Some(resp) = val.get("response").and_then(JsonVal::as_str) {
        return Ok(format!("{}\n", resp.trim_end()));
    }
    Ok(format!("{trimmed}\n"))
}

fn run_main() -> Result<i32, String> {
    let Some(cfg) = parse_args()? else {
        return Ok(0);
    };

    let model = cfg
        .model
        .as_deref()
        .unwrap_or_else(|| cfg.profile.default_model());
    let effort = cfg
        .effort
        .as_deref()
        .unwrap_or_else(|| cfg.profile.default_effort());
    let schema = cfg
        .schema
        .as_deref()
        .or_else(|| cfg.profile.default_schema());

    let out_fmt = if cfg.batch {
        "stream-json".to_string()
    } else if let Some(ref f) = cfg.output_format {
        if schema.is_some() && f == "text" {
            return Err("--schema / judge profile requires --output-format json or stream-json".into());
        }
        f.clone()
    } else if schema.is_some() {
        "json".to_string()
    } else {
        "text".to_string()
    };

    let mut args = vec![
        "--mode".to_string(),
        cfg.mode.clone(),
        "--model".to_string(),
        model.to_string(),
        "--effort".to_string(),
        effort.to_string(),
        "--output-format".to_string(),
        out_fmt.clone(),
    ];

    if let Some(sc) = schema {
        args.push("--json-schema".to_string());
        args.push(sc.to_string());
    }
    if let Some(ref to) = cfg.timeout {
        args.push("--print-timeout".to_string());
        args.push(to.clone());
    }
    // Note: agy emits `warning: --mode plan has no effect while slash command expansion is disabled.`
    // Only pass --disable-slash-commands outside plan mode so plan mode remains strictly read-only.
    if cfg.mode != "plan" {
        args.push("--disable-slash-commands".to_string());
    }

    if cfg.batch {
        args.push("--input-format".to_string());
        args.push("stream-json".to_string());

        let mut lines = Vec::new();
        if cfg.dry_run {
            lines.push("<stdin line 1>".to_string());
        } else {
            let stdin = io::stdin();
            for line_res in stdin.lock().lines() {
                let line = line_res.map_err(|e| format!("failed reading stdin: {e}"))?;
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
            }
            if lines.is_empty() {
                return Err("--batch received no non-empty lines on stdin".to_string());
            }
        }

        let ndjson_payload: String = lines
            .iter()
            .map(|l| build_ndjson_line(l))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";

        if cfg.dry_run {
            println!("{}", render_command("agy", &args));
            println!("STDIN_NDJSON={}", ndjson_payload.trim_end());
            return Ok(0);
        }

        let mut child = Command::new("agy")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("failed to spawn agy: {e}"))?;

        if let Some(mut stdin_pipe) = child.stdin.take() {
            stdin_pipe
                .write_all(ndjson_payload.as_bytes())
                .map_err(|e| format!("failed writing stdin to agy: {e}"))?;
        }
        let status = child
            .wait()
            .map_err(|e| format!("failed waiting on agy: {e}"))?;
        return Ok(status.code().unwrap_or(1));
    }

    let prompt = if cfg.read_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        let trimmed = buf.trim().to_string();
        if trimmed.is_empty() {
            return Err("empty prompt from stdin".to_string());
        }
        trimmed
    } else if !cfg.prompt_parts.is_empty() {
        cfg.prompt_parts.join(" ")
    } else {
        return Err("missing prompt (pass prompt args, --stdin, or --batch)".to_string());
    };

    args.push("-p".to_string());
    args.push(prompt);

    if cfg.dry_run {
        println!("{}", render_command("agy", &args));
        return Ok(0);
    }

    let output = Command::new("agy")
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("failed to execute agy: {e}"))?;

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        if !stdout_str.is_empty() {
            print!("{stdout_str}");
        }
        return Ok(output.status.code().unwrap_or(1));
    }

    if !cfg.raw && schema.is_some() && out_fmt == "json" {
        match format_structured_json(&stdout_str) {
            Ok(extracted) => print!("{extracted}"),
            Err(e) => {
                eprintln!("agy-judge warning: {e}");
                print!("{stdout_str}");
                return Ok(1);
            }
        }
    } else {
        print!("{stdout_str}");
    }

    Ok(0)
}

fn main() {
    match run_main() {
        Ok(code) => std::process::exit(code),
        Err(msg) => {
            eprintln!("agy-judge error: {msg}");
            std::process::exit(2);
        }
    }
}
