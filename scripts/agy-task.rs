#!/usr/bin/env rust-script
//! One-shot task on Antigravity's CLI (agy). Prints the final text (or JSON when schema is set).
//! Defaults to plan mode (no edits).
//!
//! Optional env vars:
//!   AGY_MODE=plan|accept-edits|auto   (default: plan)
//!   AGY_MODEL=<model-id>
//!   AGY_EFFORT=low|medium|high|xhigh|max
//!   AGY_JSON_SCHEMA=<json-or-path>    (forces --output-format json unless AGY_OUTPUT_FORMAT is json/stream-json)
//!   AGY_OUTPUT_FORMAT=text|json|stream-json (default: text, or json when AGY_JSON_SCHEMA is set)
//!   AGY_DISABLE_SLASH=0|1             (default: 0 in plan mode, 1 otherwise)
//!   AGY_TIMEOUT=<duration>            (e.g. 90s)
//!
//! Usage: agy-task.rs "review the diff in this repo"
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::Command;

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

fn main() {
    let prompt: Vec<String> = env::args().skip(1).collect();
    if prompt.is_empty() {
        eprintln!("usage: agy-task.rs <prompt...>");
        std::process::exit(2);
    }
    let mode = env_nonempty("AGY_MODE").unwrap_or_else(|| "plan".to_string());
    let out_fmt = env_nonempty("AGY_OUTPUT_FORMAT").unwrap_or_else(|| {
        if env_nonempty("AGY_JSON_SCHEMA").is_some() {
            "json".to_string()
        } else {
            "text".to_string()
        }
    });

    let mut args: Vec<String> = vec!["--mode".into(), mode.clone(), "--output-format".into(), out_fmt];
    if let Some(model) = env_nonempty("AGY_MODEL") {
        args.push("--model".into());
        args.push(model);
    }
    if let Some(effort) = env_nonempty("AGY_EFFORT") {
        args.push("--effort".into());
        args.push(effort);
    }
    if let Some(schema) = env_nonempty("AGY_JSON_SCHEMA") {
        args.push("--json-schema".into());
        args.push(schema);
    }
    if let Some(timeout) = env_nonempty("AGY_TIMEOUT") {
        args.push("--print-timeout".into());
        args.push(timeout);
    }
    let disable_slash = env_nonempty("AGY_DISABLE_SLASH").unwrap_or_else(|| {
        if mode == "plan" { "0".to_string() } else { "1".to_string() }
    });
    if disable_slash == "1" {
        args.push("--disable-slash-commands".into());
    }
    args.push("-p".into());
    args.push(prompt.join(" "));

    #[cfg(unix)]
    {
        let err = Command::new("agy").args(&args).exec();
        eprintln!("agy-task: failed to exec agy: {err}");
        std::process::exit(127);
    }
    #[cfg(not(unix))]
    {
        match Command::new("agy").args(&args).status() {
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(err) => {
                eprintln!("agy-task: failed to run agy: {err}");
                std::process::exit(127);
            }
        }
    }
}
