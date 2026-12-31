#!/usr/bin/env rust-script
//! PreToolUse adapter for DSH: route `bash` calls through the Lean policy hook.
//!
//! DSH's Claude-style hook payload is translated into the payload that
//! `agy-policy-hook` understands, its decision is translated back into
//! `hookSpecificOutput.permissionDecision`, and any error fails closed by emitting an `ask` decision for shell calls
//! (a broken adapter must never silently allow shell commands).
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! [dependencies]
//! serde_json = "1"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use serde_json::{Value, json};
use std::env;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn home() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "pwsh" | "powershell"
    )
}

/// DSH payload -> Antigravity policy-hook payload (None when not a shell call).
fn to_policy_request(payload: &Value) -> Option<Value> {
    let tool = payload.get("tool_name")?.as_str()?;
    if !is_shell_tool(tool) {
        return None;
    }
    let command = payload.get("tool_input")?.get("command")?.as_str()?;
    if command.trim().is_empty() {
        return None;
    }
    let cwd = payload.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
    Some(json!({
        "toolCall": { "name": "run_command", "args": { "CommandLine": command } },
        "cwd": cwd,
    }))
}

/// policy-hook decision -> Claude-style hook output (None ONLY when explicitly "allow").
/// Any unknown or missing decision fails closed with "ask".
fn to_hook_output(decision: &Value) -> Option<Value> {
    let (permission, default_reason) = match decision.get("decision").and_then(|v| v.as_str()) {
        Some("allow") => return None,
        Some("force_ask") => ("ask", "blocked by policy-guard"),
        Some("deny") => ("deny", "blocked by policy-guard"),
        _ => ("ask", "policy hook: unrecognized checker decision"),
    };
    let reason = decision
        .get("reason")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_reason);
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": permission,
            "permissionDecisionReason": reason,
        }
    }))
}

fn emit_ask(reason: &str) {
    println!(
        "{}",
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "ask",
                "permissionDecisionReason": reason,
            }
        })
    );
}

fn main() {
    let policy_hook = env::var("POLICY_HOOK_BIN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let name = format!("agy-policy-hook{}", env::consts::EXE_SUFFIX);
            home().join(".local/bin").join(name)
        });

    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        emit_ask("policy hook: failed to read hook input");
        return;
    }
    let Ok(payload) = serde_json::from_str::<Value>(&input) else {
        emit_ask("policy hook: invalid hook input");
        return;
    };
    let Some(request) = to_policy_request(&payload) else {
        let tool = payload
            .get("tool_name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if is_shell_tool(tool) {
            emit_ask("policy hook: malformed shell call");
        }
        return;
    };
    let Ok(mut child) = Command::new(&policy_hook)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        emit_ask("policy hook: failed to start policy checker");
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request.to_string().as_bytes());
    }
    let Ok(output) = child.wait_with_output() else {
        emit_ask("policy hook: policy checker failed");
        return;
    };
    if !output.status.success() {
        emit_ask("policy hook: policy checker exited with error");
        return;
    }
    let Ok(decision) = serde_json::from_slice::<Value>(&output.stdout) else {
        emit_ask("policy hook: invalid checker response");
        return;
    };
    if let Some(hook_output) = to_hook_output(&decision) {
        println!("{hook_output}");
    }
}

#[cfg(test)]
mod tests {
    use super::{is_shell_tool, to_hook_output, to_policy_request};
    use serde_json::json;

    #[test]
    fn maps_shell_calls_only() {
        let bash = json!({"tool_name":"bash","tool_input":{"command":"ls -la"},"cwd":"/tmp"});
        let req = to_policy_request(&bash).expect("bash maps");
        assert_eq!(req["toolCall"]["args"]["CommandLine"], "ls -la");
        assert_eq!(req["cwd"], "/tmp");

        let shell = json!({"tool_name":"shell","tool_input":{"command":"ls -la"},"cwd":"/tmp"});
        assert!(to_policy_request(&shell).is_some());

        let read = json!({"tool_name":"read","tool_input":{"file_path":"/tmp/x"}});
        assert!(to_policy_request(&read).is_none());
        let empty = json!({"tool_name":"bash","tool_input":{"command":"  "}});
        assert!(to_policy_request(&empty).is_none());
    }

    #[test]
    fn maps_decisions_fail_closed() {
        assert!(to_hook_output(&json!({"decision":"allow"})).is_none());
        let ask =
            to_hook_output(&json!({"decision":"force_ask","reason":"needs approval"})).unwrap();
        assert_eq!(ask["hookSpecificOutput"]["permissionDecision"], "ask");
        assert_eq!(
            ask["hookSpecificOutput"]["permissionDecisionReason"],
            "needs approval"
        );
        let deny = to_hook_output(&json!({"decision":"deny"})).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            deny["hookSpecificOutput"]["permissionDecisionReason"],
            "blocked by policy-guard"
        );
        // Unknown or missing decisions must fail closed with "ask", never silently allow.
        let unknown = to_hook_output(&json!({"decision":"unexpected"})).unwrap();
        assert_eq!(unknown["hookSpecificOutput"]["permissionDecision"], "ask");
        let missing = to_hook_output(&json!({"error":"boom"})).unwrap();
        assert_eq!(missing["hookSpecificOutput"]["permissionDecision"], "ask");
    }

    #[test]
    fn shell_tool_names_match_case_insensitively() {
        for name in [
            "bash",
            "Bash",
            "shell",
            "Shell",
            "pwsh",
            "Pwsh",
            "powershell",
            "PowerShell",
            "POWERSHELL",
        ] {
            assert!(is_shell_tool(name), "{name}");
        }
        for name in ["edit", "Read", "python", ""] {
            assert!(!is_shell_tool(name), "{name}");
        }
    }

    #[test]
    fn to_policy_request_accepts_pwsh_payload() {
        let payload = json!({
            "tool_name": "pwsh",
            "tool_input": { "command": "Get-ChildItem" },
            "cwd": "C:/repo"
        });
        let req = to_policy_request(&payload).expect("pwsh should be inspected");
        assert_eq!(req["toolCall"]["name"], "run_command");
        assert_eq!(req["toolCall"]["args"]["CommandLine"], "Get-ChildItem");
        assert_eq!(req["cwd"], "C:/repo");
    }

    #[test]
    fn to_policy_request_accepts_powershell_case_variants() {
        for name in ["powershell", "PowerShell", "PWSH"] {
            let payload = json!({
                "tool_name": name,
                "tool_input": { "command": "Write-Host hi" },
                "cwd": ""
            });
            assert!(to_policy_request(&payload).is_some(), "{name}");
        }
    }

    #[test]
    fn to_policy_request_ignores_non_shell_tools() {
        let payload = json!({"tool_name":"Read","tool_input":{"filePath":"x"}});
        assert!(to_policy_request(&payload).is_none());
    }

    #[test]
    fn malformed_shell_payload_returns_none_but_is_shell() {
        let payload = json!({"tool_name":"pwsh","tool_input":{}});
        assert!(to_policy_request(&payload).is_none());
        assert!(is_shell_tool(payload["tool_name"].as_str().unwrap()));
    }
}
