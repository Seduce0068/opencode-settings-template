#!/usr/bin/env rust-script
//! One-shot task on DeepSeek Harness headless. Prints the final message.
//!
//! Rust port of `dsh-task.sh` with identical arguments, environment handling
//! and exit codes (std only; `timeout` and `dsh` are executed as child
//! processes exactly like the shell version).
//!
//! Usage:
//!   dsh-task.rs "run the tests and report failures"
//!   echo "summarize this log" | dsh-task.rs
//!
//! Environment:
//!   DSH_PROFILE          profile to boot (default: headless)
//!   DSH_PATCH            patch path or short name (subq|iceman|nvidia|hy4|amd|logfare)
//!   DSH_JSON=1           emit newline-delimited JSON events instead of the final message
//!   DSH_TIMEOUT          seconds before the task is killed (default: 300)
//!   DSH_CWD              working directory to cd into before running dsh
//!   DSH_SESSION_ID       persist/resume a specific session id (--session-id)
//!   DSH_PERMISSION_MODE  passed as --permission-mode <preset> when non-empty
//!   DSH_APPROVAL_POLICY  approval behavior: ask or never (--approval-policy)
//!   DSH_DRY_RUN=1        print resolved cwd and dsh command without executing
//!   DSH_MODEL            recorded with a warning if set (dsh headless has no --model flag)

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// Load one `NAME=value` line from an env file without sourcing the whole file.
fn load_env_key(extra: &mut Vec<(String, String)>, name: &str, file: Option<&Path>) {
    if env_nonempty(name).is_some() {
        return;
    }
    let file = file.map(Path::to_path_buf).unwrap_or_else(|| {
        env::var_os("DSH_ENV_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".dsh/.env"))
    });
    let Ok(text) = std::fs::read_to_string(&file) else {
        return;
    };
    let prefix = format!("{name}=");
    for line in text.lines() {
        if let Some(value) = line.strip_prefix(&prefix) {
            let value = value.trim_end_matches('\r');
            if !value.is_empty() {
                extra.push((name.to_string(), value.to_string()));
            }
            return;
        }
    }
}

/// fnox(age) から鍵を取得する（値は出力しない）。
fn fnox_get(name: &str) -> Option<String> {
    let fnox = home().join(".local/share/mise/shims/fnox");
    let config = home().join(".config/fnox/config.toml");
    let output = Command::new(fnox)
        .args(["-c", &config.to_string_lossy(), "get", name])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// 環境変数が既にある場合はそちらを優先し、無ければ fnox から読み込む。
fn load_fnox_key(extra: &mut Vec<(String, String)>, name: &str) {
    if env_nonempty(name).is_some() {
        return;
    }
    if let Some(value) = fnox_get(name) {
        extra.push((name.to_string(), value));
    }
}

fn resolve_dsh_patch(raw: &str) -> Result<String, ()> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if Path::new(raw).is_file() {
        return Ok(raw.to_string());
    }
    let patch_dir = home().join(".dsh/patches");
    let candidate = match raw {
        "free" | "subq" | "subq-free" => patch_dir.join("model-subq-free.yml"),
        "iceman" | "iceman-free" => patch_dir.join("model-iceman-free.yml"),
        "nvidia" | "glm" => patch_dir.join("model-nvidia.yml"),
        "hy4" | "hy4-flash" => patch_dir.join("model-hy4.yml"),
        "amd" => patch_dir.join("model-amd.yml"),
        "logfare" => patch_dir.join("model-logfare.yml"),
        other => {
            let by_model = patch_dir.join(format!("model-{other}.yml"));
            let plain = patch_dir.join(format!("{other}.yml"));
            if by_model.is_file() {
                by_model
            } else if plain.is_file() {
                plain
            } else {
                PathBuf::new()
            }
        }
    };
    if candidate.is_file() {
        return Ok(candidate.display().to_string());
    }
    eprintln!("dsh-task: unknown or missing DSH_PATCH: {raw}");
    Err(())
}

/// Shell-style `%q`: leave simple words alone, single-quote everything else.
fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@+".contains(&b))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn read_prompt(args: &[String]) -> String {
    if !args.is_empty() {
        return args.join(" ");
    }
    let mut buffer = String::new();
    let _ = io::stdin().read_to_string(&mut buffer);
    buffer
}

fn run() -> i32 {
    let profile = env_nonempty("DSH_PROFILE").unwrap_or_else(|| "headless".to_string());
    let timeout_s = env_nonempty("DSH_TIMEOUT").unwrap_or_else(|| "300".to_string());

    let mut extra_env: Vec<(String, String)> = Vec::new();
    load_env_key(&mut extra_env, "RADEON_API_KEY", None);
    load_fnox_key(&mut extra_env, "RADEON_API_KEY");
    load_env_key(&mut extra_env, "LOGFARE_API_KEY", None);
    load_fnox_key(&mut extra_env, "LOGFARE_API_KEY");
    load_env_key(&mut extra_env, "NVIDIA_API_KEY", None);
    load_env_key(&mut extra_env, "ZAI_API_KEY", None);
    load_env_key(&mut extra_env, "OPENCODE_CONSOLE_TOKEN", None);
    load_fnox_key(&mut extra_env, "OPENCODE_CONSOLE_TOKEN");

    let args_in: Vec<String> = env::args().skip(1).collect();
    let prompt = read_prompt(&args_in);
    if prompt.trim().is_empty() {
        eprintln!("usage: dsh-task.sh <prompt...>  (or pipe the prompt on stdin)");
        return 2;
    }

    let mut args: Vec<String> = vec!["--profile".to_string(), profile.clone()];
    if let Some(raw) = env_nonempty("DSH_PATCH") {
        match resolve_dsh_patch(&raw) {
            Ok(patch_file) => {
                args.push("--patch".to_string());
                args.push(patch_file);
            }
            Err(()) => return 2,
        }
    }
    if env_nonempty("DSH_JSON").as_deref() == Some("1") {
        args.push("--json".to_string());
    }
    if let Some(session) = env_nonempty("DSH_SESSION_ID") {
        args.push("--session-id".to_string());
        args.push(session);
    }
    if let Some(mode) = env_nonempty("DSH_PERMISSION_MODE") {
        args.push("--permission-mode".to_string());
        args.push(mode);
    }
    if let Some(policy) = env_nonempty("DSH_APPROVAL_POLICY") {
        match policy.as_str() {
            "ask" | "never" => {
                args.push("--approval-policy".to_string());
                args.push(policy);
            }
            other => {
                eprintln!(
                    "dsh-task: invalid DSH_APPROVAL_POLICY='{other}' (expected: ask or never)"
                );
                return 2;
            }
        }
    }
    if let Some(model) = env_nonempty("DSH_MODEL") {
        eprintln!(
            "dsh-task: warning: DSH_MODEL='{model}' is unsupported by dsh --profile {profile} \
             and will be ignored (use DSH_PATCH=subq|iceman|nvidia|hy4|amd|logfare instead)"
        );
    }
    if let Some(cwd) = env_nonempty("DSH_CWD") {
        let path = PathBuf::from(&cwd);
        if !path.is_dir() {
            eprintln!("dsh-task: DSH_CWD does not exist or is not a directory: {cwd}");
            return 2;
        }
        if env::set_current_dir(&path).is_err() {
            eprintln!("dsh-task: cannot cd into DSH_CWD: {cwd}");
            return 2;
        }
    }

    if env_nonempty("DSH_DRY_RUN").as_deref() == Some("1") {
        let cwd = env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let mut line = String::from("cmd: dsh");
        for arg in &args {
            line.push(' ');
            line.push_str(&shell_quote(arg));
        }
        println!("cwd: {cwd}");
        println!("{line} -  # prompt via stdin ({} bytes)", prompt.len());
        return 0;
    }

    // Prefer IPv6 on dual-stack endpoints (e.g., opencode.ai) so IPv4 transport
    // stalls do not hang Node.js clients; IPv4-only hosts still fall back to A records.
    let node_options = env_nonempty("NODE_OPTIONS").unwrap_or_default();
    if !node_options.contains("--dns-result-order=") {
        let value = if node_options.is_empty() {
            "--dns-result-order=ipv6first".to_string()
        } else {
            format!("{node_options} --dns-result-order=ipv6first")
        };
        extra_env.push(("NODE_OPTIONS".to_string(), value));
    }

    let mut child = match Command::new("timeout")
        .arg(&timeout_s)
        .arg("dsh")
        .args(&args)
        .arg("-")
        .envs(extra_env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("dsh-task: failed to execute dsh: {err}");
            return 127;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
    }
    let rc = match child.wait() {
        Ok(status) => status.code().unwrap_or_else(|| {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                128 + status.signal().unwrap_or(0)
            }
            #[cfg(not(unix))]
            {
                1
            }
        }),
        Err(err) => {
            eprintln!("dsh-task: failed to wait for dsh: {err}");
            1
        }
    };
    if rc == 124 {
        eprintln!("dsh-task: timed out after {timeout_s}s (profile={profile})");
    }
    rc
}

fn main() -> ExitCode {
    ExitCode::from((run() & 0xff) as u8)
}
