#!/usr/bin/env rust-script
//! Mount low-frequency MCP servers as a read-only filesystem (openai/mcpfs).
//!
//! The mount stays in the foreground; run it under systemd or a terminal session.
//! Tools are Bash scripts under <mount>/tools. Read the schema with `head`, then run.
//!
//! Usage:
//!   mcpfs-mount.rs          # mount at ~/.local/share/mcpfs/mnt
//!   mcpfs-mount.rs --umount # unmount
//!
//! The memory MCP bearer token is read from ~/.dsh/cordis.patch.yml at runtime and
//! is never printed. No secret is copied into this script or a new file.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    env::var_os(name).map(PathBuf::from).unwrap_or(default)
}

/// systemd user units start with a minimal PATH; npx/node live under ~/.local/bin.
fn child_path() -> String {
    let home = home().display().to_string();
    let inherited = env::var("PATH").unwrap_or_default();
    format!("{home}/.local/bin:{home}/.npm-global/bin:/usr/local/bin:/usr/bin:/bin:{inherited}")
}

fn is_mounted(mp: &Path) -> bool {
    Command::new("mountpoint")
        .arg("-q")
        .arg(mp)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Pull the memory bearer token out of the DSH config without echoing it.

/// fnox(age) に移行済みの MEMORY_TOKEN を取得する（値は出力しない）。
fn fnox_memory_token() -> Option<String> {
    let fnox = home().join(".local/share/mise/shims/fnox");
    let output = Command::new(fnox)
        .args(["get", "MEMORY_TOKEN"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!token.is_empty()).then_some(token)
}

fn memory_token(config: &str) -> Option<String> {
    let lines: Vec<&str> = config.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if !line.contains("serverName: memory") {
            continue;
        }
        let end = (idx + 8).min(lines.len());
        for candidate in &lines[idx..end] {
            let Some(pos) = candidate.find("Bearer ") else {
                continue;
            };
            let token: String = candidate[pos + "Bearer ".len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                .collect();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }
    None
}

fn remote_reachable(url: &str) -> bool {
    let out = Command::new("curl")
        .args(["-sS", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "4", url])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => {
            let code = String::from_utf8_lossy(&o.stdout).trim().to_string();
            !code.is_empty() && code != "000"
        }
        Err(_) => false,
    }
}

fn main() -> ExitCode {
    let mp = env_path("MCPFS_MOUNT", home().join(".local/share/mcpfs/mnt"));
    let bin = home().join(".local/share/mcpfs/bin/mcpfs-fusefs");
    let config = env_path("DSH_CONFIG", home().join(".dsh/cordis.patch.yml"));
    let firefox = env_path("FIREFOX_BIN", home().join("downloads/firefox/firefox"));

    if env::args().nth(1).as_deref() == Some("--umount") {
        if is_mounted(&mp) {
            let status = Command::new("fusermount3")
                .args(["-u", "--"])
                .arg(&mp)
                .status();
            match status {
                Ok(s) if s.success() => println!("unmounted: {}", mp.display()),
                _ => {
                    eprintln!("failed to unmount: {}", mp.display());
                    return ExitCode::FAILURE;
                }
            }
        } else {
            println!("not mounted: {}", mp.display());
        }
        return ExitCode::SUCCESS;
    }

    if !is_executable(&bin) {
        eprintln!("mcpfs-fusefs not found at {}", bin.display());
        return ExitCode::from(2);
    }
    if is_mounted(&mp) {
        eprintln!("already mounted: {}", mp.display());
        return ExitCode::SUCCESS;
    }

    let mem_token = env::var("MCPFS_MEM_TOKEN")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            fs::read_to_string(&config)
                .ok()
                .and_then(|text| memory_token(&text))
        })
        .or_else(fnox_memory_token)
        .unwrap_or_default();

    let _ = fs::create_dir_all(&mp);

    let mut mounted_names: Vec<String> = vec!["firefox".into(), "playwright".into()];
    let mut servers: Vec<String> = vec![
        "--server".into(),
        "firefox".into(),
        "stdio://".into(),
        "--command".into(),
        "npx".into(),
        "-y".into(),
        "@mozilla/firefox-mcp@latest".into(),
        "--headless".into(),
        "--viewport".into(),
        "1280x720".into(),
        "--firefox-path".into(),
        firefox.display().to_string(),
        "--profile-path".into(),
        home()
            .join("document/deepseek-harness/default-workspace/.firefox-mcp-profile")
            .display()
            .to_string(),
        "--server".into(),
        "playwright".into(),
        "stdio://".into(),
        "--command".into(),
        "npx".into(),
        "-y".into(),
        "@playwright/mcp@latest".into(),
        "--browser".into(),
        "chromium".into(),
        "--headless".into(),
    ];

    if remote_reachable("https://mcp.exa.ai/mcp") {
        servers.extend(["--server".into(), "exa".into(), "https://mcp.exa.ai/mcp".into()]);
        mounted_names.push("exa".into());
    } else {
        eprintln!("warning: exa endpoint unreachable; skipping exa");
    }

    if !mem_token.is_empty() {
        if remote_reachable("https://memory-mcp.example.invalid/mcp") {
            servers.extend([
                "--server".into(),
                "memory".into(),
                "https://memory-mcp.example.invalid/mcp".into(),
                "--bearer-token-env".into(),
                "MCPFS_MEM_TOKEN".into(),
            ]);
            mounted_names.push("memory".into());
        } else {
            eprintln!("warning: memory endpoint unreachable; skipping memory");
        }
    } else {
        eprintln!(
            "warning: memory token not found in {}; skipping memory",
            config.display()
        );
    }

    println!("mounting: {} -> {}", mounted_names.join(" "), mp.display());
    let err = Command::new(&bin)
        .arg("mount")
        .arg(&mp)
        .args(&servers)
        .env("PATH", child_path())
        .env("MCPFS_MEM_TOKEN", &mem_token)
        .exec();
    eprintln!("mcpfs-mount: failed to exec {}: {err}", bin.display());
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::memory_token;

    #[test]
    fn extracts_the_first_bearer_token_after_the_memory_server() {
        let config = "\
servers:
  - serverName: memory
    transport: http
    url: https://memory-mcp.example/mcp
    headers:
      Authorization: Bearer abc.def-123_XYZ
  - serverName: other
    headers:
      Authorization: Bearer other-token
";
        assert_eq!(memory_token(config).as_deref(), Some("abc.def-123_XYZ"));
    }

    #[test]
    fn returns_none_without_a_memory_server() {
        let config = "servers:\n  - serverName: other\n    headers:\n      Authorization: Bearer x\n";
        assert_eq!(memory_token(config), None);
    }
}
