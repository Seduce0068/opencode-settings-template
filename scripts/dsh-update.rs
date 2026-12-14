#!/usr/bin/env rust-script
//! Update DSH from npm and restart its services.
//!
//! Rust port of `dsh-update.sh`. Paths and the npm package are the same; the
//! `NPM_BIN` / `DSH_BIN` / `DSH_UPDATE_LOG` env vars exist only to make the
//! script testable with stubs.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::cmp::Ordering;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const PKG: &str = "@deepseek-ai/dsh";
const ALLOW_SCRIPTS: &str = "@deepseek-ai/dsh-subprocess-local,@google/genai,esbuild,koffi,node-pty,openclaw,protobufjs";

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn local_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = secs as i64 + 9 * 3600;
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+09:00",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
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

fn log_to(path: &Path, message: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{}] {message}", local_timestamp());
    }
}

fn capture(cmd: &mut Command) -> Option<String> {
    let out = cmd.stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && !text.is_empty() {
        Some(text)
    } else {
        None
    }
}

/// Compare dotted versions like `sort -V` does for the shapes npm uses:
/// numeric components compare numerically, a numeric component sorts before
/// an alphanumeric one, and everything else compares as text.
fn compare_versions(a: &str, b: &str) -> Ordering {
    let split = |v: &str| -> Vec<String> {
        v.split(['.', '-', '+'])
            .map(|part| part.to_string())
            .collect()
    };
    let (left, right) = (split(a), split(b));
    for idx in 0..left.len().max(right.len()) {
        let (Some(l), Some(r)) = (left.get(idx), right.get(idx)) else {
            return left.len().cmp(&right.len());
        };
        let num = |s: &str| s.parse::<u64>().ok();
        let ordering = match (num(l), num(r)) {
            (Some(ln), Some(rn)) => ln.cmp(&rn),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => l.cmp(r),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn main() -> ExitCode {
    let npm = env::var("NPM_BIN").unwrap_or_else(|_| "/usr/bin/npm".to_string());
    let dsh = env::var("DSH_BIN")
        .unwrap_or_else(|_| home().join(".npm-global/bin/dsh").display().to_string());
    let log_path = env::var("DSH_UPDATE_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/share/dsh-update.log"));
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    log_to(&log_path, "dsh-update start");
    let current = capture(&mut Command::new(&dsh).arg("--version")).unwrap_or_else(|| "unknown".to_string());
    let latest = capture(
        &mut Command::new(&npm).args(["view", &format!("{PKG}@latest"), "version"]),
    );
    let Some(latest) = latest else {
        log_to(&log_path, "failed to fetch latest version from npm");
        return ExitCode::FAILURE;
    };

    if current == "unknown" {
        log_to(&log_path, &format!("current version unknown; proceeding to install {latest}"));
    } else {
        let ordering = compare_versions(&current, &latest);
        if ordering != Ordering::Less || current == latest {
            log_to(
                &log_path,
                &format!("already up to date or newer: current={current} latest={latest}"),
            );
            return ExitCode::SUCCESS;
        }
        log_to(&log_path, &format!("updating {current} -> {latest}"));
    }

    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();
    let install = Command::new(&npm)
        .args(["install", "-g", &format!("--allow-scripts={ALLOW_SCRIPTS}"), &format!("{PKG}@{latest}")])
        .stdin(Stdio::null())
        .stdout(match &log_file {
            Some(f) => Stdio::from(f.try_clone().expect("log clone")),
            None => Stdio::null(),
        })
        .stderr(match &log_file {
            Some(f) => Stdio::from(f.try_clone().expect("log clone")),
            None => Stdio::null(),
        })
        .status();
    match install {
        Ok(s) if s.success() => {}
        _ => {
            log_to(&log_path, "npm install failed");
            return ExitCode::FAILURE;
        }
    }

    let helper = home()
        .join(".npm-global/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/dsh-subprocess-local");
    if helper.is_dir() {
        let _ = Command::new("node")
            .arg("scripts/ensure-spawn-helper.mjs")
            .current_dir(&helper)
            .stdin(Stdio::null())
            .stdout(match &log_file {
                Some(f) => Stdio::from(f.try_clone().expect("log clone")),
                None => Stdio::null(),
            })
            .stderr(match &log_file {
                Some(f) => Stdio::from(f.try_clone().expect("log clone")),
                None => Stdio::null(),
            })
            .status();
    }

    let new = capture(&mut Command::new(&dsh).arg("--version")).unwrap_or_else(|| "unknown".to_string());
    log_to(&log_path, &format!("updated to {new}"));

    let _ = Command::new("systemctl")
        .args(["--user", "restart", "dsh-web", "dsh-web-agentrouter", "dsh-web6"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    log_to(&log_path, "services restarted");
    log_to(&log_path, "dsh-update done");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::compare_versions;
    use std::cmp::Ordering;

    #[test]
    fn orders_dotted_versions_like_sort_v() {
        assert_eq!(compare_versions("0.2.3", "0.2.4"), Ordering::Less);
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("0.2.3-alpha.3", "0.2.3"), Ordering::Greater);
        assert_eq!(compare_versions("0.2.3-alpha.10", "0.2.3-alpha.9"), Ordering::Greater);
    }
}
