#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! Report which user-side login / install steps are still pending.
//! Never prints secrets.

use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn row(item: &str, state: &str, detail: &str) {
    println!("{item:<22} {state:<10} {detail}");
}

/// fnox(age) から鍵の長さだけを取得する（値は保持・出力しない）。
fn fnox_len(name: &str) -> usize {
    let fnox = home().join(".local/share/mise/shims/fnox");
    let config = home().join(".config/fnox/config.toml");
    let Ok(output) = Command::new(fnox)
        .args(["-c", &config.to_string_lossy(), "get", name])
        .output()
    else {
        return 0;
    };
    if !output.status.success() {
        return 0;
    }
    String::from_utf8_lossy(&output.stdout).trim().len()
}

/// `command -v <program>`: PATH 上の実行可能ファイルを探す。
fn which(program: &str) -> bool {
    let path = env::var_os("PATH").unwrap_or_default();
    for directory in env::split_paths(&path) {
        let candidate = if directory.as_os_str().is_empty() {
            PathBuf::from(program)
        } else {
            directory.join(program)
        };
        if is_executable(&candidate) {
            return true;
        }
    }
    false
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        match fs::metadata(path) {
            Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111) != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false)
    }
}

fn file_contains(path: &Path, needle: &str) -> bool {
    match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).contains(needle),
        Err(_) => false,
    }
}

struct CommandResult {
    success: bool,
    output: String,
}

/// `timeout <seconds> <program> <args...> 2>&1 || true` 相当。
fn run_timeout(seconds: u64, program: &str, args: &[&str]) -> CommandResult {
    let result = Command::new("timeout")
        .arg(seconds.to_string())
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .output();
    match result {
        Ok(output) => CommandResult {
            success: output.status.success(),
            output: format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        },
        Err(_) => CommandResult { success: false, output: String::new() },
    }
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// `sed -n 's/.*"status":"\([^"]*\)".*/\1/p'` 相当。
fn bitwarden_status(text: &str) -> String {
    let marker = "\"status\":\"";
    let mut found = Vec::new();
    for line in text.lines() {
        if let Some(start) = line.rfind(marker) {
            let rest = &line[start + marker.len()..];
            if let Some(end) = rest.find('"') {
                found.push(rest[..end].to_string());
            }
        }
    }
    found.join("\n")
}

/// `sed -n 's/.*account \([^ ]*\).*/\1/p' | head -1` 相当。
fn gh_account(text: &str) -> String {
    for line in text.lines() {
        if let Some(start) = line.rfind("account ") {
            let rest = &line[start + "account ".len()..];
            return rest.split(' ').next().unwrap_or("").to_string();
        }
    }
    String::new()
}

fn main() {
    let home = home();

    println!("item                   state      detail");
    println!("---------------------- ---------- ----------------------------------------");

    // zcode (the setup-pending marker is not removed by every login path; trust the stored token)
    let zcode_credentials = home.join(".zcode/v2/credentials.json");
    if zcode_credentials.is_file() && file_contains(&zcode_credentials, "\"oauth:zai:access_token\"") {
        row("zcode", "ok", "authenticated (Z.AI)");
    } else if home.join(".zcode/cli/setup-pending").is_file() {
        row("zcode", "PENDING", "run: zcode login zai");
    } else {
        row("zcode", "ok?", "check: zcode doctor");
    }

    // qoder
    let qout = run_timeout(15, "qodercli", &["auth", "status"]);
    if qout.output.contains("Not logged in") {
        row("qodercli", "PENDING", "run: qodercli  then /login");
    } else {
        row("qodercli", "ok", "authenticated");
    }
    if command_succeeds("dpkg", &["-s", "qoder"]) || is_executable(&PathBuf::from("/opt/Qoder/qoder")) {
        row("qoder desktop", "ok", "installed");
    } else {
        row("qoder desktop", "PENDING", "sudo apt install ~/downloads/Qoder-linux-amd64.deb");
    }

    // Hugging Face
    if which("hf") {
        let hout = run_timeout(15, "hf", &["auth", "whoami"]);
        if hout.output.lines().any(|line| line.starts_with("user=")) {
            row("huggingface", "ok", "authenticated (OAuth)");
        } else {
            row("huggingface", "PENDING", "run: hf auth login");
        }
    } else {
        row("huggingface", "PENDING", "install huggingface_hub (hf)");
    }

    // DeepAI Code (GUI login cannot be checked from CLI)
    if is_executable(&home.join("Applications/DeepAI-Code-0.3.56-x86_64.AppImage")) {
        row("DeepAI Code", "GUI", "login + free models; API needs Pro (2026-12-05)");
    } else {
        row("DeepAI Code", "MISSING", "download AppImage to ~/Applications");
    }

    // AMD / Logfare keys (fnox)
    for (name, env_name) in [("amd", "RADEON_API_KEY"), ("logfare", "LOGFARE_API_KEY")] {
        let size = fnox_len(env_name);
        if size > 0 {
            row(&format!("{name} key"), "ok", &format!("{size} bytes (fnox)"));
        } else {
            row(
                &format!("{name} key"),
                "PENDING",
                "run: ~/.config/opencode/scripts/set-provider-keys.rs",
            );
        }
    }

    // wrangler
    let wout = run_timeout(20, "wrangler", &["whoami"]);
    if wout.output.contains("not authenticated") {
        row("wrangler", "PENDING", "run: wrangler login");
    } else {
        row("wrangler", "ok", "authenticated");
    }

    // bitwarden
    if which("bw") {
        let bout = run_timeout(10, "bw", &["status"]);
        let status = bitwarden_status(&bout.output);
        match status.as_str() {
            "unlocked" => row("bitwarden", "ok", "unlocked (this shell)"),
            "locked" => row("bitwarden", "SESSION", "unlocked elsewhere? export BW_SESSION in this shell"),
            "unauthenticated" | "" => row("bitwarden", "PENDING", "run: bw login  (then bw unlock)"),
            other => row("bitwarden", "PENDING", other),
        }
    } else {
        row("bitwarden", "MISSING", "install bw");
    }

    // npm publish auth
    if run_timeout(15, "npm", &["whoami"]).success {
        row("npm", "ok", "logged in");
    } else {
        row("npm", "PENDING", "run: npm login (publish only)");
    }

    // GitHub CLI account
    let expected_gh_account =
        std::env::var("EXPECTED_GH_ACCOUNT").unwrap_or_else(|_| "Seduce0068".to_string());
    let ghout = run_timeout(15, "gh", &["auth", "status"]);
    let gh_user = gh_account(&ghout.output);
    if !gh_user.is_empty() {
        if gh_user == expected_gh_account {
            row("gh", "ok", &format!("account: {gh_user}"));
        } else {
            row(
                "gh",
                "WARN",
                &format!(
                    "account: {gh_user} (expected {expected_gh_account}; renamed account? run: gh auth login)"
                ),
            );
        }
    } else {
        row("gh", "PENDING", "run: gh auth login");
    }

    // Antigravity
    let aout = run_timeout(15, "agy", &["usage"]);
    if aout.output.contains("Limit Remaining") {
        row("antigravity", "ok", "agy authenticated");
    } else {
        row("antigravity", "PENDING", "open the app and sign in");
    }

    // Colab CLI (ADC avoids the browser flow)
    if run_timeout(30, "colab", &["--auth=adc", "sessions"]).success {
        row("colab", "ok", "ADC authenticated");
    } else {
        row("colab", "PENDING", "run: colab sessions (OAuth) or gcloud ADC");
    }

    // Google Cloud
    let gout = run_timeout(15, "gcloud", &["auth", "list", "--format=value(account)"]);
    if gout.output.lines().any(|line| !line.is_empty()) {
        row("gcloud", "ok", "account present");
    } else {
        row("gcloud", "PENDING", "run: gcloud auth login");
    }
}
