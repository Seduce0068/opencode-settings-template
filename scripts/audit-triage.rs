#!/usr/bin/env rust-script
//! Triage new findings in the daily configuration audit with gemini-decision.
//!
//! Reads only the part of `config-audit.log` appended since the last run
//! (byte offset kept in a state file), extracts the `- **label**: detail`
//! findings written by the audit's `bad()` helper, asks the zero-output-token
//! Gemini Decisions API whether each one needs action, and appends a short
//! triage note. It never edits the audit log and never files issues by itself.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! [dependencies]
//! serde_json = "1"
//! ```
//!
//! Env: AUDIT_LOG, TRIAGE_STATE, TRIAGE_OUT, GEMINI_DECISION,
//!      TRIAGE_MAX_FINDINGS (default 8), TRIAGE_THRESHOLD (default 0.7).

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_MAX_FINDINGS: usize = 8;
const DEFAULT_THRESHOLD: f64 = 0.7;
const QUESTION: &str = "needs_action=この監査の指摘は、人間かAIが今すぐ対応すべき問題か？";

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    env::var_os(name).map(PathBuf::from).unwrap_or(default)
}

fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_epoch(secs)
}

/// Render epoch seconds as `YYYY-MM-DDTHH:MM:SS+09:00` without pulling in a
/// date crate (the audit runs in Asia/Tokyo).
fn format_epoch(secs: u64) -> String {
    let local = secs as i64 + 9 * 3600;
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+09:00")
}

/// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn extract_findings(chunk: &str) -> Vec<String> {
    let mut findings = Vec::new();
    for line in chunk.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("- **") else {
            continue;
        };
        let Some((label, detail)) = rest.split_once("**: ") else {
            continue;
        };
        findings.push(format!("{label}: {detail}"));
    }
    findings
}

fn classify(gemini_decision: &PathBuf, finding: &str) -> Result<f64, String> {
    let output = Command::new(gemini_decision)
        .arg("--input")
        .arg(finding)
        .arg("--noul")
        .arg(QUESTION)
        .output()
        .map_err(|e| format!("failed to run gemini-decision: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .lines()
            .next()
            .unwrap_or("gemini-decision failed")
            .to_string());
    }
    let body: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("invalid gemini-decision output: {e}"))?;
    body["answers"]["needs_action"]["noul"]
        .as_f64()
        .ok_or_else(|| "missing answers.needs_action.noul".to_string())
}

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_f64(name: &str, default: f64) -> f64 {
    env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn main() -> ExitCode {
    let home = home();
    let log_path = env_path(
        "AUDIT_LOG",
        home.join("work/repos/passkey-gateway/docs/config-audit.log"),
    );
    let state_path = env_path(
        "TRIAGE_STATE",
        home.join(".local/state/audit-triage.offset"),
    );
    let out_path = env_path("TRIAGE_OUT", home.join(".local/state/audit-triage.md"));
    let gemini = env_path("GEMINI_DECISION", home.join(".local/bin/gemini-decision"));
    let max_findings = env_usize("TRIAGE_MAX_FINDINGS", DEFAULT_MAX_FINDINGS);
    let threshold = env_f64("TRIAGE_THRESHOLD", DEFAULT_THRESHOLD);

    let Ok(text) = fs::read_to_string(&log_path) else {
        eprintln!("error: cannot read {}", log_path.display());
        return ExitCode::FAILURE;
    };
    let mut offset: usize = fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if offset > text.len() {
        offset = 0; // log rotated or truncated
    }
    while offset < text.len() && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let new_part = &text[offset..];
    let complete = new_part.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let chunk = &new_part[..complete];

    let mut findings = extract_findings(chunk);
    // The audit can print the same finding in more than one section.
    let mut seen = std::collections::BTreeSet::new();
    findings.retain(|f| seen.insert(f.clone()));
    if findings.len() > max_findings {
        // Oldest findings are historical; keep the newest ones.
        findings.drain(..findings.len() - max_findings);
    }
    if findings.is_empty() {
        let _ = fs::write(&state_path, format!("{}\n", offset + complete));
        println!("no new findings");
        return ExitCode::SUCCESS;
    }

    let mut lines = vec![format!("## {}", timestamp()), String::new()];
    let mut needs_action = 0usize;
    for finding in &findings {
        match classify(&gemini, finding) {
            Ok(score) => {
                let label = if score >= threshold {
                    "要対応"
                } else {
                    "経過観察"
                };
                if score >= threshold {
                    needs_action += 1;
                }
                lines.push(format!("- {label} ({score:.2}) {finding}"));
            }
            Err(err) => {
                lines.push(format!("- 分類失敗: {finding} ({err})"));
            }
        }
    }
    lines.push(String::new());
    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match OpenOptions::new().create(true).append(true).open(&out_path) {
        Ok(mut file) => {
            if let Err(err) = file.write_all(lines.join("\n").as_bytes()) {
                eprintln!("error: cannot write {}: {err}", out_path.display());
                return ExitCode::FAILURE;
            }
        }
        Err(err) => {
            eprintln!("error: cannot open {}: {err}", out_path.display());
            return ExitCode::FAILURE;
        }
    }
    if let Err(err) = fs::write(&state_path, format!("{}\n", offset + complete)) {
        eprintln!("error: cannot write {}: {err}", state_path.display());
        return ExitCode::FAILURE;
    }
    println!(
        "triaged {} findings ({} need action) -> {}",
        findings.len(),
        needs_action,
        out_path.display()
    );
    ExitCode::SUCCESS
}
