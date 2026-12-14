#!/usr/bin/env rust-script
//! PreToolUse adapter for DSH: route `bash` calls through the Lean policy hook.
//!
//! DSH's Claude-style hook payload is translated into the payload that
//! `agy-policy-hook` understands, its decision is translated back into
//! `hookSpecificOutput.permissionDecision`, and any error fails open (exit 0)
//! so a broken adapter can never wedge every shell command.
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
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// DSH payload -> Antigravity policy-hook payload (None when not a shell call).
fn to_policy_request(payload: &Value) -> Option<Value> {
    let tool = payload.get("tool_name")?.as_str()?;
    if tool != "bash" && tool != "Bash" {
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

/// policy-hook decision -> Claude-style hook output (None means allow).
fn to_hook_output(decision: &Value) -> Option<Value> {
    let reason = decision
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("blocked by policy-guard");
    let permission = match decision.get("decision").and_then(|v| v.as_str()) {
        Some("force_ask") => "ask",
        Some("deny") => "deny",
        _ => return None,
    };
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": permission,
            "permissionDecisionReason": reason,
        }
    }))
}

fn main() {
    let policy_hook = env::var("POLICY_HOOK_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/bin/agy-policy-hook"));

    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Ok(payload) = serde_json::from_str::<Value>(&input) else {
        return;
    };
    let Some(request) = to_policy_request(&payload) else {
        return;
    };
    let Ok(mut child) = Command::new(&policy_hook)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request.to_string().as_bytes());
    }
    let Ok(output) = child.wait_with_output() else {
        return;
    };
    let Ok(decision) = serde_json::from_slice::<Value>(&output.stdout) else {
        return;
    };
    if let Some(hook_output) = to_hook_output(&decision) {
        println!("{hook_output}");
    }
}

#[cfg(test)]
mod tests {
    use super::{to_hook_output, to_policy_request};
    use serde_json::json;

    #[test]
    fn maps_shell_calls_only() {
        let bash = json!({"tool_name":"bash","tool_input":{"command":"ls -la"},"cwd":"/tmp"});
        let req = to_policy_request(&bash).expect("bash maps");
        assert_eq!(req["toolCall"]["args"]["CommandLine"], "ls -la");
        assert_eq!(req["cwd"], "/tmp");

        let read = json!({"tool_name":"read","tool_input":{"file_path":"/tmp/x"}});
        assert!(to_policy_request(&read).is_none());
        let empty = json!({"tool_name":"bash","tool_input":{"command":"  "}});
        assert!(to_policy_request(&empty).is_none());
    }

    #[test]
    fn maps_decisions() {
        assert!(to_hook_output(&json!({"decision":"allow"})).is_none());
        let ask = to_hook_output(&json!({"decision":"force_ask","reason":"needs approval"})).unwrap();
        assert_eq!(ask["hookSpecificOutput"]["permissionDecision"], "ask");
        assert_eq!(ask["hookSpecificOutput"]["permissionDecisionReason"], "needs approval");
        let deny = to_hook_output(&json!({"decision":"deny"})).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            deny["hookSpecificOutput"]["permissionDecisionReason"],
            "blocked by policy-guard"
        );
    }
}
