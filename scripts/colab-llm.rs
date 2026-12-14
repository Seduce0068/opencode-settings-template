#!/usr/bin/env rust-script
//! Manage a local-only Ollama LLM server running on a Google Colab GPU VM.
//!
//! Provisions a paid Colab GPU session via `colab --auth=adc`, starts Ollama
//! bound strictly to `127.0.0.1:11434` inside the VM, and exposes it locally
//! on `127.0.0.1:11435` either via official `colab ssh --proxy-mode` (when
//! permitted) or via an automatic local-only `colab exec` HTTP bridge.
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
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_SESSION: &str = "colab-llm";
const DEFAULT_GPU: &str = "T4";
const DEFAULT_MODEL: &str = "qwen2.5-coder:7b";
const DEFAULT_LOCAL_PORT: u16 = 11435;
const REMOTE_OLLAMA_PORT: u16 = 11434;
const DEFAULT_IDLE_STOP_MIN: u64 = 30;
const DEFAULT_CHAT_TIMEOUT_SECS: u64 = 180;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 32 * 1024 * 1024;
const ALLOWED_GPUS: &[&str] = &["T4", "L4", "G4", "A100", "H100"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportMode {
    Auto,
    Ssh,
    Exec,
}

impl TransportMode {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "auto" => Ok(Self::Auto),
            "ssh" => Ok(Self::Ssh),
            "exec" => Ok(Self::Exec),
            other => Err(format!(
                "invalid --transport `{other}` (expected: auto, ssh, exec)"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ssh => "ssh",
            Self::Exec => "exec",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StartArgs {
    gpu: String,
    model: String,
    port: u16,
    session: String,
    idle_stop_min: u64,
    transport: TransportMode,
    dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatusArgs {
    port: Option<u16>,
    session: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatArgs {
    model: Option<String>,
    port: Option<u16>,
    timeout_secs: u64,
    read_stdin: bool,
    dry_run: bool,
    prompt_parts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StopArgs {
    session: Option<String>,
    dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WatchdogArgs {
    session: String,
    idle_stop_min: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BridgeArgs {
    session: String,
    port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Help,
    Start(StartArgs),
    Ensure(StartArgs),
    Status(StatusArgs),
    Chat(ChatArgs),
    Stop(StopArgs),
    Watchdog(WatchdogArgs),
    Bridge(BridgeArgs),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LlmState {
    session: String,
    gpu: String,
    model: String,
    local_port: u16,
    transport: String,
    tunnel_pid: Option<u32>,
    watchdog_pid: Option<u32>,
    last_used_epoch: u64,
    idle_stop_min: u64,
}

impl LlmState {
    fn serialize(&self) -> String {
        let tun = self.tunnel_pid.map_or_else(String::new, |p| p.to_string());
        let wd = self
            .watchdog_pid
            .map_or_else(String::new, |p| p.to_string());
        format!(
            "SESSION={}\nGPU={}\nMODEL={}\nLOCAL_PORT={}\nTRANSPORT={}\nTUNNEL_PID={tun}\nWATCHDOG_PID={wd}\nLAST_USED_EPOCH={}\nIDLE_STOP_MIN={}\n",
            self.session,
            self.gpu,
            self.model,
            self.local_port,
            self.transport,
            self.last_used_epoch,
            self.idle_stop_min
        )
    }

    fn parse(raw: &str) -> Result<Self, String> {
        let mut map = BTreeMap::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        let session = map
            .get("SESSION")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_SESSION.to_string());
        let gpu = map
            .get("GPU")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_GPU.to_string());
        let model = map
            .get("MODEL")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let local_port = map
            .get("LOCAL_PORT")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_LOCAL_PORT);
        let transport = map
            .get("TRANSPORT")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| "ssh".to_string());
        let tunnel_pid = map
            .get("TUNNEL_PID")
            .or_else(|| map.get("SSH_PID"))
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u32>().ok());
        let watchdog_pid = map
            .get("WATCHDOG_PID")
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u32>().ok());
        let last_used_epoch = map
            .get("LAST_USED_EPOCH")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let idle_stop_min = map
            .get("IDLE_STOP_MIN")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(DEFAULT_IDLE_STOP_MIN);
        Ok(Self {
            session,
            gpu,
            model,
            local_port,
            transport,
            tunnel_pid,
            watchdog_pid,
            last_used_epoch,
            idle_stop_min,
        })
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn b64_val(b: u8) -> Result<u32, String> {
    match b {
        b'A'..=b'Z' => Ok(u32::from(b - b'A')),
        b'a'..=b'z' => Ok(u32::from(b - b'a') + 26),
        b'0'..=b'9' => Ok(u32::from(b - b'0') + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        other => Err(format!("invalid base64 byte 0x{other:02x}")),
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(format!("invalid base64 length {}", clean.len()));
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (idx, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = (idx + 1) * 4 == clean.len();
        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("invalid base64 padding position".to_string());
        }
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err("invalid base64 padding".to_string());
            }
            let n = (v0 << 18) | (v1 << 12);
            out.push(((n >> 16) & 0xff) as u8);
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err("invalid base64 padding".to_string());
            }
            let v2 = b64_val(chunk[2])?;
            let n = (v0 << 18) | (v1 << 12) | (v2 << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        } else {
            let v2 = b64_val(chunk[2])?;
            let v3 = b64_val(chunk[3])?;
            let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            Self::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn index(&self, idx: usize) -> Option<&JsonVal> {
        match self {
            Self::Arr(items) => items.get(idx),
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

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_all(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let val = self.parse_value()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("trailing data at byte {}", self.pos));
        }
        Ok(val)
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| "unexpected end of JSON".to_string())?;
        match b {
            b'n' => {
                if self.src[self.pos..].starts_with("null") {
                    self.pos += 4;
                    Ok(JsonVal::Null)
                } else {
                    Err(format!("invalid literal at byte {}", self.pos))
                }
            }
            b't' => {
                if self.src[self.pos..].starts_with("true") {
                    self.pos += 4;
                    Ok(JsonVal::Bool(true))
                } else {
                    Err(format!("invalid literal at byte {}", self.pos))
                }
            }
            b'f' => {
                if self.src[self.pos..].starts_with("false") {
                    self.pos += 5;
                    Ok(JsonVal::Bool(false))
                } else {
                    Err(format!("invalid literal at byte {}", self.pos))
                }
            }
            b'"' => Ok(JsonVal::Str(self.parse_string()?)),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(format!("unexpected byte `{}` at {}", b as char, self.pos)),
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated unicode escape".to_string());
        }
        let hex = &self.src[self.pos..self.pos + 4];
        let val =
            u16::from_str_radix(hex, 16).map_err(|_| format!("invalid unicode escape `{hex}`"))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, String> {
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
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| "unterminated escape".to_string())?;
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
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos) != Some(&b'\\')
                                || self.bytes.get(self.pos + 1) != Some(&b'u')
                            {
                                return Err("missing low surrogate".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low surrogate".to_string());
                            }
                            let cp = 0x10000
                                + (u32::from(code - 0xD800) << 10)
                                + u32::from(low - 0xDC00);
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "invalid unicode code point".to_string())?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err("unpaired low surrogate".to_string());
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| "invalid unicode scalar".to_string())?;
                            out.push(ch);
                        }
                    }
                    other => return Err(format!("invalid escape `\\{}`", other as char)),
                }
                continue;
            }
            if b < 0x20 {
                return Err("unescaped control character in JSON string".to_string());
            }
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| "unexpected EOF in string".to_string())?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err("invalid number".to_string());
        }
        Ok(JsonVal::Num(self.src[start..self.pos].to_string()))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("expected ':' at byte {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
            }
        }
    }
}

fn push_json_str(out: &mut String, s: &str) {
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

fn build_chat_payload(model: &str, prompt: &str) -> String {
    let mut out = String::with_capacity(prompt.len() + model.len() + 64);
    out.push_str("{\"model\":");
    push_json_str(&mut out, model);
    out.push_str(",\"messages\":[{\"role\":\"user\",\"content\":");
    push_json_str(&mut out, prompt);
    out.push_str("}],\"stream\":false}");
    out
}

fn extract_chat_content(raw_json: &str) -> Result<String, String> {
    let val = JsonParser::new(raw_json).parse_all()?;
    if let Some(err_msg) = val
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonVal::as_str)
    {
        return Err(format!("server error: {err_msg}"));
    }
    let content = val
        .get("choices")
        .and_then(|c| c.index(0))
        .and_then(|c0| c0.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(JsonVal::as_str)
        .ok_or_else(|| "missing choices[0].message.content in response".to_string())?;
    Ok(content.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HttpRequest {
    method: String,
    target: String,
    body: Vec<u8>,
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len() {
        if i + 4 <= buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, 4));
        }
        if i + 2 <= buf.len() && &buf[i..i + 2] == b"\n\n" {
            return Some((i, 2));
        }
    }
    None
}

fn read_line_crlf<R: Read>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    pos: &mut usize,
) -> Result<String, String> {
    loop {
        if let Some(rel) = buf[*pos..].iter().position(|&b| b == b'\n') {
            let line_end = *pos + rel;
            let mut slice = &buf[*pos..line_end];
            if slice.ends_with(b"\r") {
                slice = &slice[..slice.len() - 1];
            }
            let s = String::from_utf8_lossy(slice).into_owned();
            *pos = line_end + 1;
            return Ok(s);
        }
        if buf.len() - *pos > MAX_HTTP_HEADER_BYTES {
            return Err("chunk line too large".to_string());
        }
        let mut tmp = [0u8; 1024];
        let n = reader
            .read(&mut tmp)
            .map_err(|e| format!("failed reading HTTP stream: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while reading chunked body".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn read_exact_buffered<R: Read>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    pos: &mut usize,
    len: usize,
) -> Result<Vec<u8>, String> {
    while buf.len() - *pos < len {
        let mut tmp = [0u8; 4096];
        let n = reader
            .read(&mut tmp)
            .map_err(|e| format!("failed reading HTTP body: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF before HTTP body completed".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let out = buf[*pos..*pos + len].to_vec();
    *pos += len;
    Ok(out)
}

fn read_chunked_body<R: Read>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    pos: &mut usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let size_line = read_line_crlf(reader, buf, pos)?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size `{size_line}`"))?;
        if chunk_len == 0 {
            loop {
                let trailer = read_line_crlf(reader, buf, pos)?;
                if trailer.is_empty() {
                    break;
                }
            }
            return Ok(out);
        }
        if out.len().saturating_add(chunk_len) > MAX_HTTP_BODY_BYTES {
            return Err("HTTP chunked body exceeds limit".to_string());
        }
        let data = read_exact_buffered(reader, buf, pos, chunk_len)?;
        out.extend_from_slice(&data);
        let after = read_line_crlf(reader, buf, pos)?;
        if !after.is_empty() {
            return Err("malformed chunk terminator".to_string());
        }
    }
}

fn read_http_request_with_continue<R: Read, W: Write>(
    reader: &mut R,
    writer: Option<&mut W>,
) -> Result<HttpRequest, String> {
    let mut buf = Vec::new();
    let header_split;
    loop {
        if let Some(found) = find_header_end(&buf) {
            header_split = found;
            break;
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err("HTTP header too large".to_string());
        }
        let mut tmp = [0u8; 2048];
        let n = reader
            .read(&mut tmp)
            .map_err(|e| format!("failed reading HTTP request: {e}"))?;
        if n == 0 {
            return Err("empty HTTP request".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    let (hdr_end, sep_len) = header_split;
    let header_str = String::from_utf8_lossy(&buf[..hdr_end]);
    let mut lines = header_str.lines();
    let req_line = lines
        .next()
        .ok_or_else(|| "missing HTTP request line".to_string())?
        .trim();
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP method".to_string())?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| "missing HTTP target".to_string())?
        .to_string();

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut expects_continue = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                let parsed: usize = val
                    .parse()
                    .map_err(|_| format!("invalid Content-Length `{val}`"))?;
                if parsed > MAX_HTTP_BODY_BYTES {
                    return Err("Content-Length exceeds limit".to_string());
                }
                content_length = Some(parsed);
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if key == "expect" && val.to_ascii_lowercase().contains("100-continue") {
                expects_continue = true;
            }
        }
    }

    if expects_continue && let Some(w) = writer {
        let _ = w.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = w.flush();
    }

    let mut pos = hdr_end + sep_len;
    let body = if is_chunked {
        read_chunked_body(reader, &mut buf, &mut pos)?
    } else if let Some(len) = content_length {
        read_exact_buffered(reader, &mut buf, &mut pos, len)?
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method,
        target,
        body,
    })
}

#[cfg(test)]
fn read_http_request<R: Read>(reader: &mut R) -> Result<HttpRequest, String> {
    read_http_request_with_continue::<R, io::Sink>(reader, None)
}

fn parse_colab_resp_marker(stdout: &str) -> Result<(u16, String, Vec<u8>), String> {
    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("__COLAB_LLM_RESP__ ") {
            let mut parts = rest.split_whitespace();
            let st_str = parts
                .next()
                .ok_or_else(|| "missing status in marker".to_string())?;
            let ct_b64 = parts
                .next()
                .ok_or_else(|| "missing content-type in marker".to_string())?;
            let body_b64 = parts.next().unwrap_or("");
            let status: u16 = st_str
                .parse()
                .map_err(|_| format!("invalid marker status `{st_str}`"))?;
            let ct_bytes = base64_decode(ct_b64)?;
            let ct = String::from_utf8_lossy(&ct_bytes).into_owned();
            let body = base64_decode(body_b64)?;
            return Ok((status, ct, body));
        }
    }
    Err("missing __COLAB_LLM_RESP__ marker in colab exec output".to_string())
}

fn is_token_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-')
}

fn count_matching_bytes(slice: &[u8], pred: impl Fn(u8) -> bool) -> usize {
    slice.iter().take_while(|&&b| pred(b)).count()
}

fn has_prefixed_secret(
    text: &str,
    prefix_a: &str,
    prefix_b: &str,
    min_body_len: usize,
    exact_body_len: Option<usize>,
    body_pred: impl Fn(u8) -> bool,
) -> bool {
    let bytes = text.as_bytes();
    let a = prefix_a.as_bytes();
    let b = prefix_b.as_bytes();
    let total_prefix_len = a.len() + b.len();
    if bytes.len() < total_prefix_len + min_body_len {
        return false;
    }

    let mut i = 0;
    while i + total_prefix_len <= bytes.len() {
        if is_token_boundary(bytes, i)
            && &bytes[i..i + a.len()] == a
            && &bytes[i + a.len()..i + total_prefix_len] == b
        {
            let rest = &bytes[i + total_prefix_len..];
            let body_len = count_matching_bytes(rest, &body_pred);
            if let Some(exact) = exact_body_len {
                let after = i + total_prefix_len + body_len;
                let end_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
                if body_len == exact && end_ok {
                    return true;
                }
            } else if body_len >= min_body_len {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_placeholder_secret_val(val: &str) -> bool {
    if val.len() < 8 || val.starts_with('<') || val.starts_with('$') {
        return true;
    }
    let lower = val.to_ascii_lowercase();
    if lower.contains("your_")
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("changeme")
        || lower.contains("redacted")
        || lower.contains("dummy")
    {
        return true;
    }
    val.bytes().all(|b| b == b'x' || b == b'X' || b == b'*')
}

fn has_env_secret_assignment(text: &str) -> bool {
    let var_prefixes = [
        ("RADEON_", "API_KEY="),
        ("LOGFARE_", "API_KEY="),
        ("NVIDIA_", "API_KEY="),
        ("OPENCODE_", "CONSOLE_TOKEN="),
        ("GEMINI_", "API_KEY="),
    ];
    let bytes = text.as_bytes();
    for (p1, p2) in var_prefixes {
        let p1b = p1.as_bytes();
        let p2b = p2.as_bytes();
        let plen = p1b.len() + p2b.len();
        let mut i = 0;
        while i + plen <= bytes.len() {
            let boundary_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
            if boundary_ok
                && &bytes[i..i + p1b.len()] == p1b
                && &bytes[i + p1b.len()..i + plen] == p2b
            {
                let rest = &text[i + plen..];
                let raw_tok = rest.split_whitespace().next().unwrap_or("");
                let trimmed = raw_tok.trim_matches(|c| c == '"' || c == '\'');
                if !is_placeholder_secret_val(trimmed) {
                    return true;
                }
            }
            i += 1;
        }
    }
    false
}

fn scan_for_secrets(prompt: &str) -> Option<&'static str> {
    if prompt.is_empty() {
        return None;
    }
    let is_tok = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let is_alnum_underscore = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let is_alnum_dash = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    let is_upper_alnum = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit();

    if prompt.contains("-----BEGIN ") && prompt.contains("PRIVATE KEY-----") {
        return Some("PEM private key");
    }
    if has_prefixed_secret(prompt, "sk-", "proj-", 20, None, is_tok)
        || has_prefixed_secret(prompt, "sk-", "ant-", 20, None, is_tok)
        || has_prefixed_secret(prompt, "s", "k-", 20, None, is_tok)
    {
        return Some("API secret key (sk-*)");
    }
    if has_prefixed_secret(prompt, "AI", "za", 30, None, is_tok) {
        return Some("Google API key");
    }
    if has_prefixed_secret(prompt, "gh", "p_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "gh", "o_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "gh", "u_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "gh", "s_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "github_", "pat_", 20, None, is_alnum_underscore)
    {
        return Some("GitHub token");
    }
    if has_prefixed_secret(prompt, "AK", "IA", 16, Some(16), is_upper_alnum) {
        return Some("AWS access key");
    }
    if has_prefixed_secret(prompt, "xox", "b-", 16, None, is_alnum_dash)
        || has_prefixed_secret(prompt, "xox", "p-", 16, None, is_alnum_dash)
        || has_prefixed_secret(prompt, "xap", "p-", 16, None, is_alnum_dash)
    {
        return Some("Slack token");
    }
    if has_prefixed_secret(prompt, "nv", "api-", 20, None, is_tok) {
        return Some("NVIDIA API key");
    }
    if has_env_secret_assignment(prompt) {
        return Some("provider key environment assignment");
    }
    None
}

fn print_help() {
    println!(
        "\
colab-llm - Host and query a local-only Ollama LLM on a Google Colab GPU VM

USAGE:
  colab-llm start [OPTIONS]    Provision GPU VM, start Ollama on 127.0.0.1, open local endpoint
  colab-llm ensure [OPTIONS]  start と同じだが、エンドポイントが応答中なら何もしない（冪等）
  colab-llm status [OPTIONS]   Show local bridge/tunnel state, endpoint health, and Colab usage
  colab-llm chat [OPTIONS]     Send a prompt to the local endpoint (prints answer)
  colab-llm stop [OPTIONS]     Kill local tunnel/bridge/watchdog and stop the Colab VM

START OPTIONS:
  --gpu <type>            T4 | L4 | G4 | A100 | H100 (default: {DEFAULT_GPU})
  --model <name>          Ollama model tag to pull (default: {DEFAULT_MODEL})
  --port <u16>            Local endpoint port on 127.0.0.1 (default: {DEFAULT_LOCAL_PORT})
  --session <name>        Colab session name (default: {DEFAULT_SESSION})
  --transport <mode>      auto | ssh | exec (default: auto)
  --idle-stop-min <min>   Auto-stop VM after N idle minutes; 0 disables (default: {DEFAULT_IDLE_STOP_MIN})
  --dry-run               Print plan without allocating a VM or opening a tunnel

CHAT OPTIONS:
  --model <name>          Model name (default: active state model or {DEFAULT_MODEL})
  --port <u16>            Local endpoint port (default: active state port or {DEFAULT_LOCAL_PORT})
  --timeout <sec>         HTTP timeout in seconds (default: {DEFAULT_CHAT_TIMEOUT_SECS})
  --stdin                 Read prompt from stdin
  --dry-run               Print request target without sending"
    );
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (arg, None),
    }
}

fn next_flag_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut impl Iterator<Item = String>,
) -> Result<String, String> {
    let val = match inline {
        Some(v) => v.to_string(),
        None => iter
            .next()
            .ok_or_else(|| format!("{flag} requires a value"))?,
    };
    if val.is_empty() {
        return Err(format!("{flag} requires a non-empty value"));
    }
    Ok(val)
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let p: u16 = raw
        .parse()
        .map_err(|_| format!("invalid --port `{raw}` (expected 1..=65535)"))?;
    if p == 0 {
        return Err("--port must be >= 1".to_string());
    }
    Ok(p)
}

fn parse_args<I>(args: I) -> Result<Action, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let Some(sub) = iter.next() else {
        return Ok(Action::Help);
    };
    if sub == "-h" || sub == "--help" {
        return Ok(Action::Help);
    }

    match sub.as_str() {
        "start" | "ensure" => {
            let mut out = StartArgs {
                gpu: DEFAULT_GPU.to_string(),
                model: DEFAULT_MODEL.to_string(),
                port: DEFAULT_LOCAL_PORT,
                session: DEFAULT_SESSION.to_string(),
                idle_stop_min: DEFAULT_IDLE_STOP_MIN,
                transport: TransportMode::Auto,
                dry_run: false,
            };
            while let Some(arg) = iter.next() {
                if arg == "-h" || arg == "--help" {
                    return Ok(Action::Help);
                }
                if arg == "--dry-run" {
                    out.dry_run = true;
                    continue;
                }
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "--gpu" => {
                        let val = next_flag_value(flag, inline, &mut iter)?.to_ascii_uppercase();
                        if !ALLOWED_GPUS.contains(&val.as_str()) {
                            return Err(format!(
                                "invalid --gpu `{val}` (allowed: {})",
                                ALLOWED_GPUS.join(", ")
                            ));
                        }
                        out.gpu = val;
                    }
                    "--model" => out.model = next_flag_value(flag, inline, &mut iter)?,
                    "--port" => out.port = parse_port(&next_flag_value(flag, inline, &mut iter)?)?,
                    "--session" => out.session = next_flag_value(flag, inline, &mut iter)?,
                    "--transport" => {
                        let val = next_flag_value(flag, inline, &mut iter)?;
                        out.transport = TransportMode::parse(&val)?;
                    }
                    "--idle-stop-min" => {
                        let val = next_flag_value(flag, inline, &mut iter)?;
                        out.idle_stop_min = val.parse().map_err(|_| {
                            format!("invalid --idle-stop-min `{val}` (expected integer >= 0)")
                        })?;
                    }
                    _ => return Err(format!("unknown option `{arg}` for `{sub}`")),
                }
            }
            if sub == "ensure" {
                Ok(Action::Ensure(out))
            } else {
                Ok(Action::Start(out))
            }
        }
        "status" => {
            let mut out = StatusArgs {
                port: None,
                session: None,
            };
            while let Some(arg) = iter.next() {
                if arg == "-h" || arg == "--help" {
                    return Ok(Action::Help);
                }
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "--port" => {
                        out.port = Some(parse_port(&next_flag_value(flag, inline, &mut iter)?)?)
                    }
                    "--session" => out.session = Some(next_flag_value(flag, inline, &mut iter)?),
                    _ => return Err(format!("unknown option `{arg}` for `status`")),
                }
            }
            Ok(Action::Status(out))
        }
        "chat" => {
            let mut out = ChatArgs {
                model: None,
                port: None,
                timeout_secs: DEFAULT_CHAT_TIMEOUT_SECS,
                read_stdin: false,
                dry_run: false,
                prompt_parts: Vec::new(),
            };
            let mut positional_only = false;
            while let Some(arg) = iter.next() {
                if positional_only {
                    out.prompt_parts.push(arg);
                    continue;
                }
                if arg == "--" {
                    positional_only = true;
                    continue;
                }
                if arg == "-h" || arg == "--help" {
                    return Ok(Action::Help);
                }
                if arg == "--stdin" {
                    out.read_stdin = true;
                    continue;
                }
                if arg == "--dry-run" {
                    out.dry_run = true;
                    continue;
                }
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "--model" => out.model = Some(next_flag_value(flag, inline, &mut iter)?),
                    "--port" => {
                        out.port = Some(parse_port(&next_flag_value(flag, inline, &mut iter)?)?)
                    }
                    "--timeout" => {
                        let val = next_flag_value(flag, inline, &mut iter)?;
                        let secs: u64 = val
                            .parse()
                            .map_err(|_| format!("invalid --timeout `{val}`"))?;
                        if secs == 0 {
                            return Err("--timeout must be > 0".to_string());
                        }
                        out.timeout_secs = secs;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `chat`"));
                    }
                    _ => out.prompt_parts.push(arg),
                }
            }
            Ok(Action::Chat(out))
        }
        "stop" => {
            let mut out = StopArgs {
                session: None,
                dry_run: false,
            };
            while let Some(arg) = iter.next() {
                if arg == "-h" || arg == "--help" {
                    return Ok(Action::Help);
                }
                if arg == "--dry-run" {
                    out.dry_run = true;
                    continue;
                }
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "--session" => out.session = Some(next_flag_value(flag, inline, &mut iter)?),
                    _ => return Err(format!("unknown option `{arg}` for `stop`")),
                }
            }
            Ok(Action::Stop(out))
        }
        "_watchdog" => {
            let mut session = DEFAULT_SESSION.to_string();
            let mut idle_stop_min = DEFAULT_IDLE_STOP_MIN;
            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "--session" => session = next_flag_value(flag, inline, &mut iter)?,
                    "--idle-stop-min" => {
                        let val = next_flag_value(flag, inline, &mut iter)?;
                        idle_stop_min = val
                            .parse()
                            .map_err(|_| format!("invalid --idle-stop-min `{val}`"))?;
                    }
                    _ => return Err(format!("unknown option `{arg}` for `_watchdog`")),
                }
            }
            Ok(Action::Watchdog(WatchdogArgs {
                session,
                idle_stop_min,
            }))
        }
        "_bridge" => {
            let mut session = DEFAULT_SESSION.to_string();
            let mut port = DEFAULT_LOCAL_PORT;
            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "--session" => session = next_flag_value(flag, inline, &mut iter)?,
                    "--port" => port = parse_port(&next_flag_value(flag, inline, &mut iter)?)?,
                    _ => return Err(format!("unknown option `{arg}` for `_bridge`")),
                }
            }
            Ok(Action::Bridge(BridgeArgs { session, port }))
        }
        other => Err(format!(
            "unknown subcommand `{other}` (expected: start, status, chat, stop)"
        )),
    }
}

fn home_dir() -> Result<PathBuf, String> {
    let raw = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    Ok(PathBuf::from(raw))
}

fn state_dir() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".local/share/colab-llm"))
}

fn state_file_path() -> Result<PathBuf, String> {
    Ok(state_dir()?.join("state.env"))
}

fn tunnel_log_path() -> Result<PathBuf, String> {
    Ok(state_dir()?.join("tunnel.log"))
}

fn ssh_priv_key_path() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".ssh/colab_llm_ed25519"))
}

fn ssh_pub_key_path() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".ssh/colab_llm_ed25519.pub"))
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read_state() -> Option<LlmState> {
    let path = state_file_path().ok()?;
    let raw = fs::read_to_string(path).ok()?;
    LlmState::parse(&raw).ok()
}

fn write_state(state: &LlmState) -> Result<(), String> {
    let dir = state_dir()?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed creating state dir {}: {e}", dir.display()))?;
    let path = state_file_path()?;
    let tmp = dir.join(format!("state.env.tmp.{}", std::process::id()));
    fs::write(&tmp, state.serialize())
        .map_err(|e| format!("failed writing temp state {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path)
        .map_err(|e| format!("failed replacing state {}: {e}", path.display()))?;
    Ok(())
}

fn touch_last_used() {
    if let Some(mut st) = read_state() {
        st.last_used_epoch = now_epoch();
        let _ = write_state(&st);
    }
}

fn is_pid_alive(pid: u32) -> bool {
    let stat_path = PathBuf::from(format!("/proc/{pid}/stat"));
    match fs::read_to_string(stat_path) {
        Ok(contents) => {
            if let Some(rparen) = contents.rfind(')') {
                let state_char = contents[rparen + 1..].trim_start().chars().next();
                !matches!(state_char, Some('Z'))
            } else {
                true
            }
        }
        Err(_) => false,
    }
}

fn kill_pid_if_alive(pid: u32) {
    if is_pid_alive(pid) {
        let _ = Command::new("kill")
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@+".contains(&b))
    {
        return s.to_string();
    }
    let escaped = s.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

fn ensure_ssh_key() -> Result<(PathBuf, PathBuf), String> {
    let priv_key = ssh_priv_key_path()?;
    let pub_key = ssh_pub_key_path()?;
    if priv_key.exists() && pub_key.exists() {
        return Ok((priv_key, pub_key));
    }
    if let Some(parent) = priv_key.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    }
    let out = Command::new("ssh-keygen")
        .args([
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "colab-llm-local-tunnel",
            "-f",
        ])
        .arg(&priv_key)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run ssh-keygen: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok((priv_key, pub_key))
}

fn run_colab_adc(
    args: &[&str],
    stdin_data: Option<&[u8]>,
) -> Result<(i32, String, String), String> {
    let mut cmd = Command::new("colab");
    cmd.arg("--auth=adc")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn colab: {e}"))?;
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(data);
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for colab: {e}"))?;
    Ok((
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn session_exists(sessions_stdout: &str, session: &str) -> bool {
    sessions_stdout.lines().any(|line| {
        line.split(|c: char| c.is_whitespace() || c == '|' || c == ',' || c == ':')
            .any(|tok| tok == session)
    })
}

fn curl_local_models_ok(port: u16, max_time_secs: u64) -> bool {
    let url = format!("http://127.0.0.1:{port}/v1/models");
    let max_str = max_time_secs.to_string();
    Command::new("curl")
        .args(["-sf", "--max-time", &max_str, &url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn build_remote_setup_script(model: &str) -> String {
    let q_model = shell_quote(model);
    format!(
        r#"set -euo pipefail
export TARGET_MODEL={q_model}
if ! command -v ollama >/dev/null 2>&1; then
  if ! command -v zstd >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then
    apt-get update -qq && apt-get install -y -qq zstd >/dev/null
  fi
  curl -fsSL https://ollama.com/install.sh | sh
fi
if ! curl -sf --max-time 2 http://127.0.0.1:{REMOTE_OLLAMA_PORT}/api/tags >/dev/null 2>&1; then
  nohup env OLLAMA_HOST=127.0.0.1:{REMOTE_OLLAMA_PORT} OLLAMA_KEEP_ALIVE=30m ollama serve >/tmp/ollama.log 2>&1 </dev/null &
  ok=0
  for _ in $(seq 1 30); do
    if curl -sf --max-time 2 http://127.0.0.1:{REMOTE_OLLAMA_PORT}/api/tags >/dev/null 2>&1; then
      ok=1
      break
    fi
    sleep 1
  done
  if [ "$ok" -ne 1 ]; then
    echo "ollama serve failed to start; tail of /tmp/ollama.log:" >&2
    tail -n 30 /tmp/ollama.log >&2 || true
    exit 1
  fi
fi
ollama pull "$TARGET_MODEL"
echo "Warming up $TARGET_MODEL..."
python3 -c 'import json,os,urllib.request; b=json.dumps({{"model":os.environ["TARGET_MODEL"],"messages":[{{"role":"user","content":"hi"}}],"stream":False,"options":{{"num_predict":1}}}}).encode(); req=urllib.request.Request("http://127.0.0.1:{REMOTE_OLLAMA_PORT}/v1/chat/completions", data=b, headers={{"Content-Type":"application/json"}}); print("WARMUP_HTTP:", urllib.request.urlopen(req, timeout=180).status)'
if command -v nvidia-smi >/dev/null 2>&1; then
  echo "GPU: $(nvidia-smi --query-gpu=name,memory.total --format=csv,noheader | head -n 1)"
fi
ollama list
"#
    )
}

fn build_remote_exec_python_setup(setup_bash: &str) -> String {
    let b64 = base64_encode(setup_bash.as_bytes());
    format!(
        r#"def _colab_llm_setup():
    import base64, subprocess
    script = base64.b64decode("{b64}").decode("utf-8")
    p = subprocess.Popen(
        ["bash", "-s"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    assert p.stdin is not None and p.stdout is not None
    p.stdin.write(script)
    p.stdin.close()
    for line in p.stdout:
        print(line, end="", flush=True)
    rc = p.wait()
    if rc != 0:
        raise SystemExit(rc)
_colab_llm_setup()
del _colab_llm_setup
"#
    )
}

fn build_remote_http_call_python(method: &str, path: &str, body_b64: &str) -> String {
    let clean_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    format!(
        r#"def _colab_llm_call():
    import base64, urllib.request, urllib.error
    method = {method:?}
    url = "http://127.0.0.1:{REMOTE_OLLAMA_PORT}" + {clean_path:?}
    raw_body = base64.b64decode("{body_b64}")
    headers = {{"Content-Type": "application/json"}} if raw_body else {{}}
    req = urllib.request.Request(
        url,
        data=(raw_body if method == "POST" else None),
        headers=headers,
        method=method,
    )
    try:
        with urllib.request.urlopen(req, timeout=160) as resp:
            st = resp.status
            ct = resp.headers.get("Content-Type", "application/json")
            data = resp.read()
    except urllib.error.HTTPError as e:
        st = e.code
        ct = e.headers.get("Content-Type", "application/json") if e.headers else "application/json"
        data = e.read()
    ct_b64 = base64.b64encode(ct.encode("utf-8", "replace")).decode("ascii")
    resp_b64 = base64.b64encode(data).decode("ascii")
    print("__COLAB_LLM_RESP__ " + str(st) + " " + ct_b64 + " " + resp_b64, flush=True)
_colab_llm_call()
del _colab_llm_call
"#
    )
}

fn build_proxy_command(session: &str, pub_key: &Path) -> String {
    format!(
        "colab --auth=adc ssh --proxy-mode -s {} -i {}",
        shell_quote(session),
        shell_quote(&pub_key.to_string_lossy())
    )
}

fn open_tunnel_log() -> Result<(fs::File, fs::File), String> {
    let dir = state_dir()?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed creating state dir {}: {e}", dir.display()))?;
    let log_path = tunnel_log_path()?;
    let log_stdout = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
        .map_err(|e| format!("failed opening {}: {e}", log_path.display()))?;
    let log_stderr = log_stdout
        .try_clone()
        .map_err(|e| format!("failed cloning log handle: {e}"))?;
    Ok((log_stdout, log_stderr))
}

fn spawn_ssh_tunnel(
    session: &str,
    remote_user: &str,
    local_port: u16,
    priv_key: &Path,
    pub_key: &Path,
) -> Result<Child, String> {
    let (log_stdout, log_stderr) = open_tunnel_log()?;
    let forward_spec = format!("127.0.0.1:{local_port}:127.0.0.1:{REMOTE_OLLAMA_PORT}");
    let proxy_opt = format!("ProxyCommand={}", build_proxy_command(session, pub_key));
    let dest = format!("{remote_user}@colab-llm");

    Command::new("ssh")
        .args([
            "-N",
            "-L",
            &forward_spec,
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
        ])
        .arg(priv_key)
        .args(["-o", &proxy_opt, &dest])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_stdout))
        .stderr(Stdio::from(log_stderr))
        .spawn()
        .map_err(|e| format!("failed spawning ssh tunnel: {e}"))
}

fn self_executable() -> PathBuf {
    if let Ok(home) = home_dir() {
        let link = home.join(".local/bin/colab-llm");
        if link.exists() {
            return link;
        }
    }
    env::current_exe().unwrap_or_else(|_| PathBuf::from("colab-llm"))
}

fn spawn_exec_bridge(session: &str, port: u16) -> Result<Child, String> {
    let (log_stdout, log_stderr) = open_tunnel_log()?;
    let exe = self_executable();
    Command::new(exe)
        .args(["_bridge", "--session", session, "--port", &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_stdout))
        .stderr(Stdio::from(log_stderr))
        .spawn()
        .map_err(|e| format!("failed spawning exec bridge: {e}"))
}

fn spawn_watchdog(session: &str, idle_stop_min: u64) -> Option<u32> {
    if idle_stop_min == 0 {
        return None;
    }
    let exe = self_executable();
    Command::new(exe)
        .args([
            "_watchdog",
            "--session",
            session,
            "--idle-stop-min",
            &idle_stop_min.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
        .map(|c| c.id())
}

fn wait_for_local_endpoint(
    child: &mut Child,
    port: u16,
    wait_secs: u64,
    curl_max_secs: u64,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(wait_secs);
    while Instant::now() < deadline {
        if curl_local_models_ok(port, curl_max_secs) {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                let log_txt = fs::read_to_string(tunnel_log_path()?).unwrap_or_default();
                return Err(format!(
                    "local tunnel/bridge exited early ({st}): {}",
                    log_txt.trim()
                ));
            }
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed checking local tunnel/bridge: {e}"));
            }
        }
        thread::sleep(Duration::from_millis(500));
    }

    let _ = child.kill();
    let _ = child.wait();
    let log_txt = fs::read_to_string(tunnel_log_path()?).unwrap_or_default();
    Err(format!(
        "local endpoint http://127.0.0.1:{port}/v1/models did not become ready within {wait_secs}s: {}",
        log_txt.trim()
    ))
}

/// Idempotent start: no-op when the local endpoint already answers.
fn cmd_ensure(args: StartArgs) -> Result<i32, String> {
    let url = format!("http://127.0.0.1:{}/v1/models", args.port);
    let healthy = Command::new("curl")
        .args(["-sfS", "--max-time", "4", &url])
        .stdin(Stdio::null())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if healthy {
        println!("colab-llm: already running ({url})");
        return Ok(0);
    }
    println!("colab-llm: endpoint down, starting session `{}`...", args.session);
    cmd_start(args)
}

fn cmd_start(args: StartArgs) -> Result<i32, String> {
    if args.dry_run {
        let priv_key = ssh_priv_key_path()?;
        let pub_key = ssh_pub_key_path()?;
        println!("session: {}", args.session);
        println!("gpu: {}", args.gpu);
        println!("model: {}", args.model);
        println!("transport: {}", args.transport.as_str());
        println!("endpoint: http://127.0.0.1:{}/v1", args.port);
        println!("idle_stop_min: {}", args.idle_stop_min);
        println!("ssh_key: {}", priv_key.display());
        println!(
            "proxy_command: {}",
            build_proxy_command(&args.session, &pub_key)
        );
        return Ok(0);
    }

    let (priv_key, pub_key) = ensure_ssh_key()?;
    let pub_str = pub_key.to_string_lossy().into_owned();

    let (sess_rc, sess_out, sess_err) = run_colab_adc(&["sessions"], None)?;
    if sess_rc != 0 {
        return Err(format!(
            "colab sessions failed (exit {sess_rc}): {}",
            sess_err.trim()
        ));
    }
    if !session_exists(&sess_out, &args.session) {
        println!(
            "[colab-llm] provisioning session `{}` (gpu={})...",
            args.session, args.gpu
        );
        let (new_rc, new_out, new_err) =
            run_colab_adc(&["new", "-s", &args.session, "--gpu", &args.gpu], None)?;
        if new_rc != 0 {
            return Err(format!(
                "colab new failed (exit {new_rc}): {}\n{}",
                new_err.trim(),
                new_out.trim()
            ));
        }
    } else {
        println!("[colab-llm] reusing existing session `{}`", args.session);
    }

    let mut chosen_transport = "exec";
    let mut remote_user = "root".to_string();
    if args.transport != TransportMode::Exec {
        let (who_rc, who_out, who_err) = run_colab_adc(
            &["ssh", "-s", &args.session, "-i", &pub_str, "--", "whoami"],
            None,
        )?;
        if who_rc == 0 {
            chosen_transport = "ssh";
            let trimmed = who_out.trim();
            if !trimmed.is_empty() {
                remote_user = trimmed.to_string();
            }
        } else if args.transport == TransportMode::Ssh {
            return Err(format!(
                "colab ssh whoami failed (exit {who_rc}): {}",
                who_err.trim()
            ));
        } else {
            eprintln!(
                "[colab-llm] ssh unavailable (exit {who_rc}); falling back to colab exec bridge"
            );
        }
    }

    println!(
        "[colab-llm] installing/starting Ollama and pulling `{}` on `{}` (transport={})...",
        args.model, args.session, chosen_transport
    );
    let setup_script = build_remote_setup_script(&args.model);
    if chosen_transport == "ssh" {
        let (setup_rc, setup_out, setup_err) = run_colab_adc(
            &[
                "ssh",
                "-s",
                &args.session,
                "-i",
                &pub_str,
                "--",
                "bash",
                "-s",
            ],
            Some(setup_script.as_bytes()),
        )?;
        if !setup_out.trim().is_empty() {
            print!("{setup_out}");
        }
        if setup_rc != 0 {
            return Err(format!(
                "remote setup failed via ssh (exit {setup_rc}): {}",
                setup_err.trim()
            ));
        }
    } else {
        let py_setup = build_remote_exec_python_setup(&setup_script);
        let (setup_rc, setup_out, setup_err) = run_colab_adc(
            &["exec", "-s", &args.session, "--timeout", "600"],
            Some(py_setup.as_bytes()),
        )?;
        if !setup_out.trim().is_empty() {
            print!("{setup_out}");
        }
        if setup_rc != 0 {
            return Err(format!(
                "remote setup failed via colab exec (exit {setup_rc}): {}",
                setup_err.trim()
            ));
        }
    }

    if let Some(prev) = read_state() {
        if let Some(pid) = prev.watchdog_pid {
            kill_pid_if_alive(pid);
        }
        if let Some(pid) = prev.tunnel_pid {
            kill_pid_if_alive(pid);
        }
    }

    let mut tunnel = if chosen_transport == "ssh" {
        spawn_ssh_tunnel(&args.session, &remote_user, args.port, &priv_key, &pub_key)?
    } else {
        spawn_exec_bridge(&args.session, args.port)?
    };
    let tunnel_pid = tunnel.id();
    let (wait_secs, curl_max_secs) = if chosen_transport == "ssh" {
        (20, 4)
    } else {
        (30, 12)
    };
    wait_for_local_endpoint(&mut tunnel, args.port, wait_secs, curl_max_secs)?;

    let initial_state = LlmState {
        session: args.session.clone(),
        gpu: args.gpu.clone(),
        model: args.model.clone(),
        local_port: args.port,
        transport: chosen_transport.to_string(),
        tunnel_pid: Some(tunnel_pid),
        watchdog_pid: None,
        last_used_epoch: now_epoch(),
        idle_stop_min: args.idle_stop_min,
    };
    write_state(&initial_state)?;

    if let Some(wd_pid) = spawn_watchdog(&args.session, args.idle_stop_min) {
        let mut with_wd = initial_state;
        with_wd.watchdog_pid = Some(wd_pid);
        write_state(&with_wd)?;
    }

    println!("endpoint: http://127.0.0.1:{}/v1", args.port);
    println!("transport: {chosen_transport}");
    println!("model: {}", args.model);
    println!("session: {}", args.session);
    println!("idle_stop_min: {}", args.idle_stop_min);
    println!("stop_cmd: colab-llm stop --session {}", args.session);
    Ok(0)
}

fn write_http_response(
    stream: &mut impl Write,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn http_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "Response",
    }
}

fn handle_bridge_request(session: &str, req: &HttpRequest) -> (u16, String, Vec<u8>) {
    let route_path = req.target.split('?').next().unwrap_or(&req.target);
    let allowed = matches!(
        (req.method.as_str(), route_path),
        ("GET", "/v1/models" | "/api/tags") | ("POST", "/v1/chat/completions")
    );
    if !allowed {
        return (
            404,
            "application/json".to_string(),
            br#"{"error":{"message":"unsupported bridge route"}}"#.to_vec(),
        );
    }

    let body_b64 = base64_encode(&req.body);
    let py_code = build_remote_http_call_python(&req.method, &req.target, &body_b64);
    match run_colab_adc(
        &["exec", "-s", session, "--timeout", "180"],
        Some(py_code.as_bytes()),
    ) {
        Ok((0, stdout, _)) => match parse_colab_resp_marker(&stdout) {
            Ok((status, ct, body)) => {
                touch_last_used();
                (status, ct, body)
            }
            Err(e) => (
                502,
                "application/json".to_string(),
                format!("{{\"error\":{{\"message\":{}}}}}", json_quote(&e)).into_bytes(),
            ),
        },
        Ok((rc, out, err)) => {
            let msg = format!("colab exec exited {rc}: {} {}", err.trim(), out.trim());
            (
                502,
                "application/json".to_string(),
                format!("{{\"error\":{{\"message\":{}}}}}", json_quote(&msg)).into_bytes(),
            )
        }
        Err(e) => (
            502,
            "application/json".to_string(),
            format!("{{\"error\":{{\"message\":{}}}}}", json_quote(&e)).into_bytes(),
        ),
    }
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_json_str(&mut out, s);
    out
}

fn cmd_bridge(args: BridgeArgs) -> Result<i32, String> {
    let addr = format!("127.0.0.1:{}", args.port);
    let listener = TcpListener::bind(&addr).map_err(|e| format!("failed binding {addr}: {e}"))?;
    eprintln!(
        "[colab-llm bridge] listening on http://{addr} for session `{}`",
        args.session
    );

    for stream_res in listener.incoming() {
        let Ok(mut stream) = stream_res else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let mut reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => continue,
        };
        match read_http_request_with_continue(&mut reader_stream, Some(&mut stream)) {
            Ok(req) => {
                let started = Instant::now();
                let (status, ct, body) = handle_bridge_request(&args.session, &req);
                eprintln!(
                    "[colab-llm bridge] {} {} -> {} ({:.2}s, {}B)",
                    req.method,
                    req.target,
                    status,
                    started.elapsed().as_secs_f64(),
                    body.len()
                );
                write_http_response(&mut stream, status, http_reason(status), &ct, &body);
            }
            Err(e) => {
                eprintln!("[colab-llm bridge] bad request: {e}");
                let body = format!("{{\"error\":{{\"message\":{}}}}}", json_quote(&e));
                write_http_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    "application/json",
                    body.as_bytes(),
                );
            }
        }
    }
    Ok(0)
}

fn cmd_status(args: StatusArgs) -> Result<i32, String> {
    let state = read_state();
    let port = args
        .port
        .or_else(|| state.as_ref().map(|s| s.local_port))
        .unwrap_or(DEFAULT_LOCAL_PORT);
    let session = args
        .session
        .or_else(|| state.as_ref().map(|s| s.session.clone()))
        .unwrap_or_else(|| DEFAULT_SESSION.to_string());

    println!("=== local state ===");
    let curl_timeout = match state {
        Some(ref s) => {
            print!("{}", s.serialize());
            let tunnel_alive = s.tunnel_pid.is_some_and(is_pid_alive);
            let wd_alive = s.watchdog_pid.is_some_and(is_pid_alive);
            println!("tunnel_alive: {tunnel_alive}");
            println!("watchdog_alive: {wd_alive}");
            if s.transport == "exec" { "25" } else { "4" }
        }
        None => {
            println!("no state file (session={session}, port={port})");
            "4"
        }
    };

    let url = format!("http://127.0.0.1:{port}/v1/models");
    let out = Command::new("curl")
        .args(["-sfS", "--max-time", curl_timeout, &url])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            println!("endpoint_health: OK ({url})");
            let body = String::from_utf8_lossy(&o.stdout);
            println!("models_json: {}", body.trim());
        }
        _ => println!("endpoint_health: DOWN ({url})"),
    }

    println!("=== colab usage ===");
    if let Ok((_, u_out, u_err)) = run_colab_adc(&["usage"], None) {
        if !u_out.trim().is_empty() {
            print!("{u_out}");
        }
        if !u_err.trim().is_empty() {
            eprint!("{u_err}");
        }
    }
    println!("=== colab sessions ===");
    if let Ok((_, s_out, s_err)) = run_colab_adc(&["sessions"], None) {
        if !s_out.trim().is_empty() {
            print!("{s_out}");
        }
        if !s_err.trim().is_empty() {
            eprint!("{s_err}");
        }
    }
    Ok(0)
}

fn resolve_chat_prompt(args: &ChatArgs) -> Result<String, String> {
    if args.read_stdin && !args.prompt_parts.is_empty() {
        return Err("cannot combine --stdin with positional prompt arguments".to_string());
    }
    if args.read_stdin {
        if args.dry_run {
            return Ok("<stdin>".to_string());
        }
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        if buf.trim().is_empty() {
            return Err("empty prompt received from stdin".to_string());
        }
        return Ok(buf);
    }
    if !args.prompt_parts.is_empty() {
        let joined = args.prompt_parts.join(" ");
        if joined.trim().is_empty() {
            return Err("prompt cannot be whitespace only".to_string());
        }
        return Ok(joined);
    }
    if args.dry_run {
        return Ok(String::new());
    }
    Err("missing prompt (pass prompt arguments or --stdin)".to_string())
}

fn cmd_chat(args: ChatArgs) -> Result<i32, String> {
    let prompt = resolve_chat_prompt(&args)?;
    if let Some(kind) = scan_for_secrets(&prompt) {
        eprintln!("colab-llm secret-guard: blocked prompt matching {kind} (never send secrets)");
        return Ok(3);
    }

    let state = read_state();
    let model = args
        .model
        .or_else(|| state.as_ref().map(|s| s.model.clone()))
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let port = args
        .port
        .or_else(|| state.as_ref().map(|s| s.local_port))
        .unwrap_or(DEFAULT_LOCAL_PORT);
    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");

    if args.dry_run {
        println!("endpoint: {url}");
        println!("model: {model}");
        println!("timeout_secs: {}", args.timeout_secs);
        return Ok(0);
    }

    let payload = build_chat_payload(&model, &prompt);
    let timeout_str = args.timeout_secs.to_string();
    let mut child = Command::new("curl")
        .args([
            "-sfS",
            "--max-time",
            &timeout_str,
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
            &url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed spawning curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload.as_bytes())
            .map_err(|e| format!("failed writing payload to curl: {e}"))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "colab-llm endpoint request failed ({url}): {}",
            err.trim()
        ));
    }

    let raw_body = String::from_utf8_lossy(&out.stdout);
    let content = extract_chat_content(&raw_body)?;
    if content.trim().is_empty() {
        return Err("empty assistant response from colab-llm".to_string());
    }

    touch_last_used();
    println!("{}", content.trim_end());
    Ok(0)
}

fn stop_session(session_arg: Option<&str>, dry_run: bool) -> Result<i32, String> {
    let state = read_state();
    let session = session_arg
        .map(ToString::to_string)
        .or_else(|| state.as_ref().map(|s| s.session.clone()))
        .unwrap_or_else(|| DEFAULT_SESSION.to_string());

    if dry_run {
        println!("stop session: {session}");
        if let Some(ref s) = state {
            println!(
                "tunnel_pid: {:?}, watchdog_pid: {:?}",
                s.tunnel_pid, s.watchdog_pid
            );
        }
        return Ok(0);
    }

    if let Some(ref s) = state {
        let my_pid = std::process::id();
        if let Some(wd) = s.watchdog_pid
            && wd != my_pid
        {
            kill_pid_if_alive(wd);
        }
        if let Some(tun) = s.tunnel_pid {
            kill_pid_if_alive(tun);
        }
    }

    let (rc, out, err) = run_colab_adc(&["stop", "-s", &session], None)?;
    if !out.trim().is_empty() {
        print!("{out}");
    }
    if !err.trim().is_empty() {
        eprint!("{err}");
    }
    if let Ok(path) = state_file_path()
        && path.exists()
    {
        let _ = fs::remove_file(path);
    }
    if rc != 0 {
        return Err(format!("colab stop -s {session} exited with {rc}"));
    }
    println!("[colab-llm] stopped session `{session}` and cleaned up local state");
    Ok(0)
}

fn cmd_watchdog(args: WatchdogArgs) -> Result<i32, String> {
    if args.idle_stop_min == 0 {
        return Ok(0);
    }
    let threshold_secs = args.idle_stop_min.saturating_mul(60);
    loop {
        thread::sleep(Duration::from_secs(60));
        let Some(state) = read_state() else {
            return Ok(0);
        };
        if state.session != args.session {
            return Ok(0);
        }
        let elapsed = now_epoch().saturating_sub(state.last_used_epoch);
        if elapsed >= threshold_secs {
            let _ = stop_session(Some(&args.session), false);
            return Ok(0);
        }
    }
}

fn run_main() -> Result<i32, String> {
    match parse_args(env::args().skip(1))? {
        Action::Help => {
            print_help();
            Ok(0)
        }
        Action::Start(a) => cmd_start(a),
        Action::Ensure(a) => cmd_ensure(a),
        Action::Status(a) => cmd_status(a),
        Action::Chat(a) => cmd_chat(a),
        Action::Stop(a) => stop_session(a.session.as_deref(), a.dry_run),
        Action::Watchdog(a) => cmd_watchdog(a),
        Action::Bridge(a) => cmd_bridge(a),
    }
}

fn main() {
    match run_main() {
        Ok(code) => std::process::exit(code),
        Err(msg) => {
            eprintln!("colab-llm error: {msg}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse_vec(args: &[&str]) -> Result<Action, String> {
        parse_args(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn cli_parses_subcommands_transport_and_rejects_invalid_values() {
        assert_eq!(parse_vec(&[]).unwrap(), Action::Help);
        match parse_vec(&[
            "start",
            "--gpu",
            "l4",
            "--port",
            "11436",
            "--transport",
            "exec",
            "--dry-run",
        ])
        .unwrap()
        {
            Action::Start(a) => {
                assert_eq!(a.gpu, "L4");
                assert_eq!(a.port, 11436);
                assert_eq!(a.transport, TransportMode::Exec);
                assert!(a.dry_run);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse_vec(&["ensure", "--dry-run"]).unwrap() {
            Action::Ensure(a) => assert!(a.dry_run),
            other => panic!("unexpected: {other:?}"),
        }
        assert!(parse_vec(&["start", "--gpu", "V100"]).is_err());
        assert!(parse_vec(&["start", "--port", "0"]).is_err());
        assert!(parse_vec(&["start", "--transport", "ngrok"]).is_err());

        match parse_vec(&["chat", "--stdin", "--timeout", "45"]).unwrap() {
            Action::Chat(c) => {
                assert!(c.read_stdin);
                assert_eq!(c.timeout_secs, 45);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn base64_roundtrips_all_padding_boundaries_and_utf8() {
        for raw in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            "日本語テスト\n12345".as_bytes(),
            &[0x00, 0xff, 0x10, 0x7f, 0x80],
        ] {
            let enc = base64_encode(raw);
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, raw);
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab=a").is_err());
    }

    #[test]
    fn http_request_parser_supports_content_length_and_chunked() {
        let req1 = b"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\ncontent-length: 13\r\n\r\n{\"ok\":true}\n!";
        let parsed1 = read_http_request(&mut Cursor::new(req1)).unwrap();
        assert_eq!(parsed1.method, "POST");
        assert_eq!(parsed1.target, "/v1/chat/completions");
        assert_eq!(parsed1.body, b"{\"ok\":true}\n!");

        let req2 = b"POST /v1/chat/completions HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let parsed2 = read_http_request(&mut Cursor::new(req2)).unwrap();
        assert_eq!(parsed2.body, b"hello world");

        let req3 = b"GET /v1/models HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let parsed3 = read_http_request(&mut Cursor::new(req3)).unwrap();
        assert_eq!(parsed3.method, "GET");
        assert!(parsed3.body.is_empty());
    }

    #[test]
    fn marker_parser_extracts_response_amid_noise() {
        let body_b64 = base64_encode(br#"{"choices":[{"message":{"content":"OK"}}]}"#);
        let ct_b64 = base64_encode(b"application/json; charset=utf-8");
        let stdout =
            format!("debug line 1\n__COLAB_LLM_RESP__ 200 {ct_b64} {body_b64}\ntrailing line\n");
        let (st, ct, body) = parse_colab_resp_marker(&stdout).unwrap();
        assert_eq!(st, 200);
        assert_eq!(ct, "application/json; charset=utf-8");
        assert_eq!(
            extract_chat_content(std::str::from_utf8(&body).unwrap()).unwrap(),
            "OK"
        );
    }

    #[test]
    fn json_payload_and_response_extraction_handle_escapes_and_utf8() {
        let payload = build_chat_payload("qwen2.5-coder:7b", "Line1\n\"Quote\"\t日本語");
        let parsed = JsonParser::new(&payload).parse_all().unwrap();
        assert_eq!(
            parsed
                .get("messages")
                .and_then(|m| m.index(0))
                .and_then(|m0| m0.get("content"))
                .and_then(JsonVal::as_str),
            Some("Line1\n\"Quote\"\t日本語")
        );

        let resp = r#"{"id":"x","choices":[{"index":0,"message":{"role":"assistant","content":"OK: \u3042\n\"done\""}}]}"#;
        assert_eq!(extract_chat_content(resp).unwrap(), "OK: あ\n\"done\"");
    }

    #[test]
    fn state_roundtrip_and_legacy_ssh_pid_compat() {
        let st = LlmState {
            session: "colab-llm".to_string(),
            gpu: "T4".to_string(),
            model: "qwen2.5-coder:7b".to_string(),
            local_port: 11435,
            transport: "exec".to_string(),
            tunnel_pid: Some(12345),
            watchdog_pid: Some(67890),
            last_used_epoch: 1796600000,
            idle_stop_min: 30,
        };
        let raw = st.serialize();
        let back = LlmState::parse(&raw).unwrap();
        assert_eq!(back, st);

        let legacy = "SESSION=colab-llm\nSSH_PID=4242\n";
        let parsed_legacy = LlmState::parse(legacy).unwrap();
        assert_eq!(parsed_legacy.tunnel_pid, Some(4242));
        assert_eq!(parsed_legacy.transport, "ssh");
    }

    #[test]
    fn secret_guard_blocks_synthetic_keys_only() {
        let gh = format!("{}{}{}", "gh", "p_", "a".repeat(36));
        assert!(scan_for_secrets(&gh).is_some());
        let gkey = format!("{}{}{}", "AI", "za", "SyAbCdEfGhIjKlMnOpQrStUvWxYz0123456");
        assert!(scan_for_secrets(&gkey).is_some());
        assert!(scan_for_secrets("Reply with exactly: COLAB_LLM_OK").is_none());
        assert!(scan_for_secrets("GEMINI_API_KEY=<redacted>").is_none());
    }
}
