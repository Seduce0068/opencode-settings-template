#!/usr/bin/env rust-script
//! Set AMD Radeon Cloud and Logfare API keys without echoing them.
//! Writes:
//!   ~/.config/opencode/secrets/radeon.key   (opencode)
//!   ~/.config/opencode/secrets/logfare.key  (opencode)
//!   ~/.config/opencode/dsh.env              (DSH web)
//!   ~/.dsh/.env                             (DSH headless/agentrouter)
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn set_mode(path: &Path, mode: u32) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(mode);
        let _ = fs::set_permissions(path, perms);
    }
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

fn upsert_env(file: &Path, name: &str, value: &str) {
    if !file.exists() {
        let _ = fs::File::create(file);
    }
    set_mode(file, 0o600);
    let text = fs::read_to_string(file).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    for line in text.lines() {
        let plain = format!("{name}=");
        let commented = format!("# {name}=");
        if line.starts_with(&plain) || line.starts_with(&commented) {
            if !replaced {
                out.push(format!("{name}={value}"));
                replaced = true;
            }
            continue;
        }
        out.push(line.to_string());
    }
    if !replaced {
        out.push(format!("{name}={value}"));
    }
    let joined = out.join("\n");
    let _ = fs::write(file, format!("{}\n", joined.trim_end_matches('\n')));
    set_mode(file, 0o600);
}

fn main() {
    let opencode = home().join(".config/opencode");
    let secrets = opencode.join("secrets");
    let dsh_env = opencode.join("dsh.env");
    let dsh_dotenv = home().join(".dsh/.env");

    let _ = fs::create_dir_all(&secrets);
    set_mode(&secrets, 0o700);

    println!("AMD Radeon Cloud (key starts with rc-). Leave empty to skip.");
    if let Some(key) = read_secret("  RADEON_API_KEY: ") {
        let path = secrets.join("radeon.key");
        let _ = fs::write(&path, &key);
        set_mode(&path, 0o600);
        upsert_env(&dsh_env, "RADEON_API_KEY", &key);
        upsert_env(&dsh_dotenv, "RADEON_API_KEY", &key);
        println!("  wrote radeon.key and RADEON_API_KEY");
    }

    println!("Logfare (https://logfare.ai). Leave empty to skip.");
    if let Some(key) = read_secret("  LOGFARE_API_KEY: ") {
        let path = secrets.join("logfare.key");
        let _ = fs::write(&path, &key);
        set_mode(&path, 0o600);
        upsert_env(&dsh_env, "LOGFARE_API_KEY", &key);
        upsert_env(&dsh_dotenv, "LOGFARE_API_KEY", &key);
        println!("  wrote logfare.key and LOGFARE_API_KEY");
    }

    println!("Done. Verify with: ~/.config/opencode/scripts/check-providers.sh");
}
