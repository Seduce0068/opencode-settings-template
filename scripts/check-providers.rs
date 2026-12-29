#!/usr/bin/env rust-script
//! Probe configured providers. Prints HTTP status only; never prints keys.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn get_env(name: &str) -> Option<String> {
    let opencode = home().join(".config/opencode");
    let files = [
        opencode.join("dsh.env"),
        home().join(".dsh/.env"),
        opencode.join(".env"),
    ];
    for file in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let prefix = format!("{name}=");
        for line in text.lines() {
            if let Some(value) = line.strip_prefix(&prefix) {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// fnox(age) から鍵を取得する（値は出力しない）。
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

/// GET/POST with headers kept in a 0600 curl config (never argv); returns the HTTP code.
fn probe(url: &str, extra_headers: &[String], body: Option<&str>) -> String {
    let header_path = env::temp_dir().join(format!("check-providers-{}.hdr", std::process::id()));
    let mut config = format!("url = \"{}\"\n", url);
    for header in extra_headers {
        config.push_str(&format!(
            "header = \"{}\"\n",
            header.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    let write = || -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
        }
        let mut file = opts.open(&header_path)?;
        file.write_all(config.as_bytes())
    };
    if write().is_err() {
        return "000".to_string();
    }
    let null_sink = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = Command::new("curl");
    cmd.args(["-q", "-s", "-o", null_sink, "-w", "%{http_code}", "--max-time", "25", "-K"])
        .arg(&header_path);
    if let Some(body) = body {
        cmd.args(["-X", "POST", "-H", "Content-Type: application/json", "--data-binary", "@-"]);
        cmd.stdin(Stdio::piped());
        if let Ok(mut child) = cmd.stdout(Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(body.as_bytes());
            }
            let out = child.wait_with_output();
            let _ = fs::remove_file(&header_path);
            return out
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|_| "000".to_string());
        }
    } else if let Ok(out) = cmd.output() {
        let _ = fs::remove_file(&header_path);
        return String::from_utf8_lossy(&out.stdout).trim().to_string();
    }
    let _ = fs::remove_file(&header_path);
    "000".to_string()
}

fn main() {
    println!("provider            check                         status");
    let mut amd_hint = String::new();
    let mut logfare_hint = String::new();

    let gemini = fnox_get("GEMINI_API_KEY").or_else(|| get_env("GEMINI_API_KEY"));
    match gemini {
        Some(key) => {
            let code = probe(
                "https://generativelanguage.googleapis.com/v1beta/models",
                &[format!("x-goog-api-key: {key}")],
                None,
            );
            println!("{:<19} {:<29} {}", "google", "models", code);
        }
        None => println!("{:<19} {:<29} {}", "google", "models", "no key"),
    }

    let nvidia = get_env("NVIDIA_API_KEY");
    match nvidia {
        Some(key) => {
            let code = probe(
                "https://integrate.api.nvidia.com/v1/models",
                &[format!("Authorization: Bearer {key}")],
                None,
            );
            println!("{:<19} {:<29} {}", "nvidia", "models", code);
        }
        None => println!("{:<19} {:<29} {}", "nvidia", "models", "no key"),
    }

    let amd = fnox_get("RADEON_API_KEY").or_else(|| get_env("RADEON_API_KEY"));
    match amd {
        Some(key) => {
            let code = probe(
                "https://api.tokenlab.amd.com/v1/chat/completions",
                &[format!("Authorization: Bearer {key}")],
                Some(r#"{"model":"DeepSeek-V4.1-Flash","messages":[{"role":"user","content":"ping"}],"max_tokens":1}"#),
            );
            println!("{:<19} {:<29} {}", "amd", "chat.completions", code);
            if code == "000" {
                amd_hint = "endpoint timed out; check the network or proxy".to_string();
            }
        }
        None => println!("{:<19} {:<29} {}", "amd", "chat.completions", "no key"),
    }

    let logfare = fnox_get("LOGFARE_API_KEY").or_else(|| get_env("LOGFARE_API_KEY"));
    match logfare {
        Some(key) => {
            let code = probe(
                "https://logfare.ai/v1/chat/completions",
                &[format!("Authorization: Bearer {key}")],
                Some(r#"{"model":"logfare/auto","messages":[{"role":"user","content":"ping"}],"max_tokens":1}"#),
            );
            println!("{:<19} {:<29} {}", "logfare", "chat.completions", code);
            if code == "401" {
                logfare_hint = "key may be valid: /v1/models accepts it; chat needs Discord linking or /migrate".to_string();
            }
        }
        None => println!("{:<19} {:<29} {}", "logfare", "chat.completions", "no key"),
    }

    if !amd_hint.is_empty() {
        println!("amd: {amd_hint}");
    }
    if !logfare_hint.is_empty() {
        println!("logfare: {logfare_hint}");
    }
    println!();
    println!("200/201 = reachable, 401/403 = key rejected, 404 = endpoint/model mismatch, 000 = network/timeout");
}
