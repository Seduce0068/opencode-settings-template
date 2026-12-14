#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! restic で設定・会話アーカイブ・パスキー関連バックアップを Google Drive へ
//! 暗号化バックアップする（R2 版 backup-r2.rs の二次保管）。
//! 値は fnox から注入される。秘密値は標準出力に出さない。

use std::env;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

const REPO: &str = "rclone:gdrive:dsh-backup";

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

/// `export PATH="$HOME/.local/share/mise/shims:$HOME/.local/bin:$PATH"`
fn search_path() -> String {
    let home = home();
    let current = env::var("PATH").unwrap_or_default();
    format!("{}/.local/share/mise/shims:{}/.local/bin:{current}", home.display(), home.display())
}

fn targets() -> Vec<PathBuf> {
    let home = home();
    [
        ".dsh/cordis.patch.yml",
        ".dsh/profiles",
        ".dsh/.credentials.yaml",
        ".dsh/.env",
        ".dsh/plugins",
        ".dsh-agentrouter",
        ".config/opencode/dsh.env",
        ".config/opencode/opencode.jsonc",
        ".config/opencode/agents",
        "userscripts",
        ".agents/AGENTS.md",
        ".agents/references",
        "antigravity-history",
        "document/deepseek-harness/default-workspace/passkey-gateway/backup",
    ]
    .iter()
    .map(|relative| home.join(relative))
    .collect()
}

/// 3.1GB の一度きりの統合前アーカイブは毎回の転送に載せない（必要時に手動で）。
const EXCLUDES: [&str; 14] = [
    "--exclude",
    "dsh-home-consolidation-*",
    "--exclude",
    "node_modules",
    "--exclude",
    "cache",
    "--exclude",
    "attachments",
    "--exclude",
    "sessions",
    "--exclude",
    "storages",
    "--exclude",
    "speech-to-text",
];

/// bash の `@Q` 相当（単一引用符クォート）。
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn tail(text: &str, count: usize) {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let start = lines.len().saturating_sub(count);
    for line in &lines[start..] {
        println!("{line}");
    }
}

/// `fnox exec -- sh -c "<command>" 2>&1 | tail -N`。
/// 2>&1 はシェル側で行い、tail は Rust 側で行う（順序を保つため）。
fn run_tailed(command: &str, count: usize, path: &str) -> i32 {
    let merged = format!("fnox exec -- sh -c {} 2>&1", shell_quote(command));
    let result = Command::new("sh")
        .arg("-c")
        .arg(&merged)
        .env("PATH", path)
        .env("RCLONE_TPSLIMIT", env::var("RCLONE_TPSLIMIT").unwrap_or_else(|_| "8".to_string()))
        .env(
            "RCLONE_TPSLIMIT_BURST",
            env::var("RCLONE_TPSLIMIT_BURST").unwrap_or_else(|_| "16".to_string()),
        )
        .env(
            "RCLONE_DRIVE_CHUNK_SIZE",
            env::var("RCLONE_DRIVE_CHUNK_SIZE").unwrap_or_else(|_| "32M".to_string()),
        )
        .output();
    match result {
        Ok(output) => {
            tail(&String::from_utf8_lossy(&output.stdout), count);
            output.status.code().unwrap_or(1)
        }
        Err(error) => {
            eprintln!("backup-gdrive: failed to run sh: {error}");
            1
        }
    }
}

/// `date +%u`（月曜=1 … 日曜=7）。失敗時は空文字相当。
fn weekday() -> String {
    Command::new("date")
        .arg("+%u")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default()
}

fn main() -> ExitCode {
    let existing: Vec<PathBuf> = targets().into_iter().filter(|path| path.exists()).collect();
    if existing.is_empty() {
        eprintln!("backup-gdrive: no targets exist");
        return ExitCode::from(1);
    }

    let path = search_path();
    let quoted: Vec<String> = existing
        .iter()
        .map(|item| shell_quote(&item.to_string_lossy()))
        .collect();
    let backup = format!(
        "restic -r '{REPO}' backup {} {}",
        EXCLUDES.join(" "),
        quoted.join(" ")
    );
    run_tailed(&backup, 4, &path);

    // 保持ポリシー: 直近 7 日 + 週次 4 件 + 月次 3 件
    run_tailed(
        &format!("restic -r '{REPO}' forget --keep-daily 7 --keep-weekly 4 --keep-monthly 3 --prune"),
        3,
        &path,
    );

    // リポジトリの整合性確認（データ検証は週 1 回 5% のみ）
    let status = if weekday() == "7" {
        run_tailed(&format!("restic -r '{REPO}' check --read-data-subset=5%"), 2, &path)
    } else {
        run_tailed(&format!("restic -r '{REPO}' check"), 2, &path)
    };
    ExitCode::from(status.clamp(0, 255) as u8)
}
