#!/usr/bin/env rust-script
//! Generate one image through the DeepAI API and save it locally.
//! NOTE: the API needs DeepAI Pro; the free tier is GUI-only. Use deepai-relay.rs
//! for the free meat-prompt-proxy workflow.
//!
//! Usage: deepai-image.rs "<prompt>" [output.jpg]
//! Requires a DeepAI Pro API key in ~/.config/opencode/deepai.key.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! [dependencies]
//! serde_json = "1"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use serde_json::Value;
use std::env;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn main() -> ExitCode {
    let key_file = env::var("DEEPAI_KEY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config/opencode/deepai.key"));
    let args: Vec<String> = env::args().skip(1).collect();
    let prompt = args.first().cloned().unwrap_or_default();
    let output = args.get(1).cloned().unwrap_or_else(|| {
        let stamp = Command::new("date")
            .arg("+%Y%m%d-%H%M%S")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        home()
            .join("Pictures/deepai")
            .join(format!("{stamp}.jpg"))
            .display()
            .to_string()
    });
    if prompt.is_empty() {
        eprintln!("usage: deepai-image.rs \"<prompt>\" [output.jpg]");
        return ExitCode::from(2);
    }
    let key = fs::read_to_string(&key_file)
        .map(|k| k.trim_matches(|c| c == '\r' || c == '\n').to_string())
        .unwrap_or_default();
    if key.is_empty() {
        eprintln!("deepai-image: missing key file: {}", key_file.display());
        return ExitCode::from(2);
    }

    let dir = env::temp_dir();
    let unique = format!("deepai-image-{}", std::process::id());
    let header = dir.join(format!("{unique}.header"));
    let response_path = dir.join(format!("{unique}.json"));
    let write_header = || -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
        }
        let mut file = opts.open(&header)?;
        file.write_all(format!("api-key: {key}\n").as_bytes())
    };
    if let Err(err) = write_header() {
        eprintln!("deepai-image: cannot write header file: {err}");
        return ExitCode::FAILURE;
    }

    let output_curl = Command::new("curl")
        .args([
            "-sS",
            "-o",
            &response_path.display().to_string(),
            "-w",
            "%{http_code}",
            "--max-time",
            "120",
            "-X",
            "POST",
            "https://api.deepai.org/api/text2img",
            "-H",
            &format!("@{}", header.display()),
            "-F",
            &format!("text={prompt}"),
        ])
        .output();
    let _ = fs::remove_file(&header);
    let status = match output_curl {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(err) => {
            eprintln!("deepai-image: failed to run curl: {err}");
            let _ = fs::remove_file(&response_path);
            return ExitCode::FAILURE;
        }
    };
    let raw = fs::read(&response_path).unwrap_or_default();
    let _ = fs::remove_file(&response_path);
    if status != "200" {
        let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let message = body["status"].as_str().or(body["err"].as_str()).unwrap_or("unknown error");
        eprintln!("deepai-image: HTTP {status}: {message}");
        if status == "402" {
            eprintln!("deepai-image: the API needs DeepAI Pro. Free models are only in the DeepAI Code GUI.");
        }
        return ExitCode::FAILURE;
    }
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let Some(url) = body["output_url"].as_str().filter(|u| !u.is_empty()) else {
        eprintln!("deepai-image: response has no output_url");
        return ExitCode::FAILURE;
    };
    if let Some(parent) = PathBuf::from(&output).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let dl = Command::new("curl")
        .args(["-sS", "-L", "--max-time", "120", "-o", &output, url])
        .stdout(Stdio::null())
        .status();
    match dl {
        Ok(s) if s.success() => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("deepai-image: failed to download the image");
            ExitCode::FAILURE
        }
    }
}
