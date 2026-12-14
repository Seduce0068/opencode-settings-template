#!/usr/bin/env rust-script
#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let script = env::args().next().unwrap_or_default();
    let mut src = PathBuf::from(&script);
    if src.is_file() {
        if let Some(parent) = src.parent() {
            src = parent.to_path_buf();
        }
    }
    if !src.join("Cargo.toml").is_file() {
        if let Ok(home) = env::var("HOME") {
            let fallback = PathBuf::from(home).join(".config/opencode/scripts/mcp-relay");
            if fallback.join("Cargo.toml").is_file() {
                src = fallback;
            }
        }
    }

    if let Err(err) = env::set_current_dir(&src) {
        eprintln!("install: cannot cd to {}: {err}", src.display());
        return ExitCode::FAILURE;
    }

    let status = match Command::new("cargo").args(["build", "--release"]).status() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("install: failed to run cargo: {err}");
            return ExitCode::FAILURE;
        }
    };
    if !status.success() {
        return ExitCode::from(status.code().unwrap_or(1) as u8);
    }

    let home = match env::var("HOME") {
        Ok(h) => PathBuf::from(h),
        Err(_) => {
            eprintln!("install: HOME not set");
            return ExitCode::FAILURE;
        }
    };
    let bin_dir = home.join(".local/bin");
    if let Err(err) = std::fs::create_dir_all(&bin_dir) {
        eprintln!("install: cannot create {}: {err}", bin_dir.display());
        return ExitCode::FAILURE;
    }
    let src_bin = src.join("target/release/mcp-relay");
    let dst = bin_dir.join("mcp-relay");
    if let Err(err) = std::fs::copy(&src_bin, &dst) {
        eprintln!("install: cannot copy {} to {}: {err}", src_bin.display(), dst.display());
        return ExitCode::FAILURE;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&dst) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(&dst, perms);
        }
    }
    println!("installed: {}", dst.display());
    ExitCode::SUCCESS
}
