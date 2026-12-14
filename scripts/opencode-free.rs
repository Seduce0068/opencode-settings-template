#!/usr/bin/env rust-script
#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let config_home = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = env::var("HOME").unwrap_or_default();
            PathBuf::from(home).join(".config")
        });
    let profile = config_home.join("opencode/profiles/free.json");

    let content = match fs::read_to_string(&profile) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: profile not found: {} ({err})", profile.display());
            return ExitCode::from(1);
        }
    };

    let rest: Vec<String> = env::args().skip(1).collect();
    let mut cmd = Command::new("opencode");
    cmd.arg("--standalone");
    cmd.args(&rest);
    cmd.env("OPENCODE_CONFIG_CONTENT", content);

    match cmd.status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(err) => {
            eprintln!("error: failed to exec opencode: {err}");
            ExitCode::FAILURE
        }
    }
}
