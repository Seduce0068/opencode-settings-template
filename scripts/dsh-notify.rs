#!/usr/bin/env rust-script
//! DSH 監視の通知。ntfy へ 1 通送る。失敗しても呼び出し元を落とさない。
//!
//! 元の `dsh-notify.sh` と同じ引数・環境変数・クールダウン挙動を持ち、
//! HTTP 送信だけを `curl` サブプロセスで行う（Rust 標準のみ）。
//!
//! 使い方: dsh-notify [--dry-run] [title] [priority] [body]
//! 環境: DSH_NOTIFY_ENV（既定 ~/.config/dsh-notify.env）、DSH_NOTIFY_COOLDOWN（既定 1800 秒）

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim().trim_matches('\'').trim_matches('"');
        vars.insert(key.to_string(), value.to_string());
    }
    vars
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn hash_hex(value: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let dry = args.first().map(|a| a == "--dry-run").unwrap_or(false);
    if dry {
        args.remove(0);
    }
    let title = args
        .first()
        .cloned()
        .unwrap_or_else(|| "DSH notification".to_string());
    let priority = args.get(1).cloned().unwrap_or_else(|| "default".to_string());
    let body = args.get(2).cloned().unwrap_or_default();

    let env_file = env::var("DSH_NOTIFY_ENV")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config/dsh-notify.env"));
    let Ok(text) = fs::read_to_string(&env_file) else {
        eprintln!("notify: env missing ({})", env_file.display());
        return;
    };
    let vars = parse_env(&text);
    let url = vars.get("NTFY_URL").cloned().unwrap_or_default();
    let topic = vars.get("NTFY_TOPIC").cloned().unwrap_or_default();
    if url.is_empty() || topic.is_empty() {
        eprintln!("notify: not configured");
        return;
    }

    if dry {
        println!(
            "dry-run: POST {}/<topic> title={} priority={} body={}",
            url,
            shell_quote(&title),
            priority,
            shell_quote(&body)
        );
        return;
    }

    // 同一タイトルの連続通知を抑制（既定 30 分）。
    let cache = env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".cache"))
        .join("dsh-notify");
    let _ = fs::create_dir_all(&cache);
    let cool_file = cache.join(hash_hex(&title));
    let cool_secs: u64 = env::var("DSH_NOTIFY_COOLDOWN")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1800);
    if let Ok(meta) = fs::metadata(&cool_file) {
        if let Ok(modified) = meta.modified() {
            let last = modified
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if now.saturating_sub(last) < cool_secs {
                eprintln!("notify: suppressed by cooldown ({cool_secs}s)");
                return;
            }
        }
    }

    let output = Command::new("curl")
        .args([
            "-q",
            "--noproxy",
            "*",
            "-sS",
            "--retry",
            "2",
            "--max-time",
            "8",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
        ])
        .arg("-H")
        .arg(format!("Title: {title}"))
        .arg("-H")
        .arg(format!("Priority: {priority}"))
        .arg("-H")
        .arg("Tags: warning")
        .arg("-d")
        .arg(&body)
        .arg(format!("{url}/{topic}"))
        .output();

    match output {
        Ok(out) if String::from_utf8_lossy(&out.stdout).starts_with('2') => {
            let _ = fs::write(&cool_file, b"");
        }
        Ok(_) => {
            eprintln!("notify: send failed rc=1 (cooldown not updated)");
        }
        Err(err) => {
            eprintln!("notify: send failed rc=1 ({err}) (cooldown not updated)");
        }
    }
}
