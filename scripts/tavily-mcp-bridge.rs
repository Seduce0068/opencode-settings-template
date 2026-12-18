#!/usr/bin/env rust-script
//! One-shot Tavily search CLI (the MCP bridge entry).
//!
//! Rust port of `~/.local/bin/tavily-mcp-bridge.py`: prints the Tavily search
//! response as compact JSON, or an error object when the key is missing.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! [dependencies]
//! serde_json = "1"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use serde_json::{Value, json};
use std::env;
use std::io::Write;
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    let Some(api_key) = env::var("TAVILY_API_KEY").ok().filter(|k| !k.is_empty()) else {
        println!("{}", json!({"error": "TAVILY_API_KEY not set"}));
        return ExitCode::FAILURE;
    };
    let query = env::args().skip(1).collect::<Vec<_>>().join(" ");
    let payload = json!({
        "api_key": api_key,
        "query": query,
        "search_depth": "advanced",
    });

    // The API key travels in the request body on stdin, never in argv.
    let mut child = match Command::new("curl")
        .args([
            "-sS",
            "--fail",
            "--max-time",
            "60",
            "-X",
            "POST",
            "https://api.tavily.com/search",
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("tavily-mcp-bridge: failed to run curl: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let Ok(output) = child.wait_with_output() else {
        return ExitCode::FAILURE;
    };
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        println!(
            "{}",
            json!({"error": format!("curl failed ({}): {}", output.status, detail.trim())})
        );
        return ExitCode::FAILURE;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    match serde_json::from_str::<Value>(&raw) {
        Ok(value) => println!("{value}"),
        Err(_) => println!("{}", raw.trim()),
    }
    ExitCode::SUCCESS
}
