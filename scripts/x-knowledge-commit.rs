#!/usr/bin/env rust-script
#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_default())
}

fn log(msg: &str) {
    println!("[{}] {}", chrono_now(), msg);
}

fn chrono_now() -> String {
    Command::new("date")
        .arg("-Is")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn main() -> ExitCode {
    let repo = env::var("X_KNOWLEDGE_REPO")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("muse-hub"));

    if let Err(err) = env::set_current_dir(&repo) {
        log(&format!("repo missing: {}", repo.display()));
        let _ = err;
        return ExitCode::from(1);
    }

    // git status --porcelain -- x-knowledge
    let status_out = Command::new("git")
        .args(["status", "--porcelain", "--", "x-knowledge"])
        .output()
        .ok();
    let porcelain = status_out
        .as_ref()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    if porcelain.trim().is_empty() {
        log("x-knowledge: no changes");
        return ExitCode::SUCCESS;
    }

    // git add
    let _ = Command::new("git")
        .args(["add", "--", "x-knowledge"])
        .status();

    let leaks_out = std::env::temp_dir().join(format!("xkc-leaks-{}.txt", std::process::id()));
    let _ = fs::remove_file(&leaks_out);

    // betterleaks
    let file = fs::File::create(&leaks_out).ok();
    let file2 = file.as_ref().and_then(|f| f.try_clone().ok());
    let mut cmd = Command::new("betterleaks");
    cmd.args(["git", "--staged", "--no-banner", "--redact", "."]);
    if let Some(f) = file {
        cmd.stdout(std::process::Stdio::from(f));
    }
    if let Some(f) = file2 {
        cmd.stderr(std::process::Stdio::from(f));
    }
    let leaks_status = cmd.status();
    let leaks_ok = leaks_status.map(|s| s.success()).unwrap_or(false);

    if !leaks_ok {
        log("x-knowledge: betterleaks reported leaks; refusing to commit");
        // tail -5
        if let Ok(content) = fs::read_to_string(&leaks_out) {
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(5);
            for line in &lines[start..] {
                println!("{}", line);
            }
        }
        let _ = fs::remove_file(&leaks_out);
        let _ = Command::new("git")
            .args(["reset", "-q", "--", "x-knowledge"])
            .status();
        return ExitCode::from(1);
    }
    let _ = fs::remove_file(&leaks_out);

    let date_str = Command::new("date")
        .arg("+%Y-%m-%d")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let msg = format!("chore(x-knowledge): ingest X links ({})", date_str);

    let commit_status = Command::new("git")
        .args(["commit", "-q", "-m", &msg, "--", "x-knowledge"])
        .status();
    if !commit_status.map(|s| s.success()).unwrap_or(false) {
        log("x-knowledge: commit failed");
        return ExitCode::from(1);
    }

    // push
    let push_status = Command::new("git")
        .args(["push", "-q"])
        .status();
    if push_status.map(|s| s.success()).unwrap_or(false) {
        log("x-knowledge: pushed");
        return ExitCode::SUCCESS;
    }

    log("x-knowledge: push failed; retrying after rebase");
    let pull_status = Command::new("git")
        .args(["pull", "-q", "--rebase", "--autostash"])
        .status();
    let push2 = if pull_status.map(|s| s.success()).unwrap_or(false) {
        Some(Command::new("git").args(["push", "-q"]).status())
    } else {
        None
    };
    let push2 = push2.and_then(|r| r.ok());
    if push2.map(|s| s.success()).unwrap_or(false) {
        log("x-knowledge: pushed after rebase");
        return ExitCode::SUCCESS;
    }
    log("x-knowledge: push failed");
    ExitCode::from(1)
}
