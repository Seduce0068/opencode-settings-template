#!/usr/bin/env rust-script
//! Set AMD Radeon Cloud and Logfare API keys without echoing them.
//! Stores both only in fnox (age, global config ~/.config/fnox/config.toml).
//! Does NOT write plaintext files such as ~/.config/opencode/secrets/*.key,
//! ~/.config/opencode/dsh.env, or ~/.dsh/.env.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn fnox_path() -> PathBuf {
    home().join(".local/share/mise/shims/fnox")
}

fn fnox_config() -> PathBuf {
    home().join(".config/fnox/config.toml")
}

/// Store one secret in fnox (age) via stdin. The value is never passed as an
/// argument and never printed.
fn store_secret(name: &str, value: &str) -> bool {
    let config = fnox_config();
    let mut child = match Command::new(fnox_path())
        .args([
            "-c",
            &config.to_string_lossy(),
            "set",
            name,
            "--global",
            "--provider",
            "age",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(value.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    child.wait().map(|status| status.success()).unwrap_or(false)
}

/// Prompt for one secret without echo. Falls back to a plain line when stdin
/// is not a terminal (piped input, as in tests).
fn read_secret(prompt: &str) -> Option<String> {
    let stdin = io::stdin();
    let tty = stdin.is_terminal();
    if tty {
        let _ = Command::new("stty").arg("-echo").status();
    }
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line).is_ok();
    if tty {
        let _ = Command::new("stty").arg("echo").status();
        println!();
    }
    if !read {
        return None;
    }
    let value = line.trim_end_matches(['\n', '\r']).to_string();
    if value.is_empty() {
        println!("  skipped (empty)");
        None
    } else {
        Some(value)
    }
}

fn main() {
    println!("AMD Radeon Cloud (key starts with rc-). Leave empty to skip.");
    if let Some(key) = read_secret("  RADEON_API_KEY: ") {
        if store_secret("RADEON_API_KEY", &key) {
            println!("  stored RADEON_API_KEY in fnox (age)");
        } else {
            println!("  FAILED to store RADEON_API_KEY in fnox");
        }
    }

    println!("Logfare (https://logfare.ai). Leave empty to skip.");
    if let Some(key) = read_secret("  LOGFARE_API_KEY: ") {
        if store_secret("LOGFARE_API_KEY", &key) {
            println!("  stored LOGFARE_API_KEY in fnox (age)");
        } else {
            println!("  FAILED to store LOGFARE_API_KEY in fnox");
        }
    }

    println!("Done. Verify with: rust-script ~/.config/opencode/scripts/check-providers.rs");
}
