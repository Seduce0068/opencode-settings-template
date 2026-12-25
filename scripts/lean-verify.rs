#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! Lean 4 formal verification for policy-guard (run from a systemd timer).
//! Rebuilds the prover and re-checks that no `sorryAx` / custom axioms slipped in.

use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn now_iso() -> String {
    if let Ok(output) = Command::new("date").arg("-Is").output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    }
    utc_now_iso()
}

fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (year, month, day).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month as u32, day as u32)
}

/// コマンドを実行し、stdout/stderr をログへ追記して終了コードを返す。
/// シェルと同じく、起動失敗は 127、シグナル終了は 128+signal とする。
fn run_logged(program: &Path, args: &[&str], log: &File) -> i32 {
    let stdout = log.try_clone().map(Stdio::from).unwrap_or_else(|_| Stdio::inherit());
    let stderr = log.try_clone().map(Stdio::from).unwrap_or_else(|_| Stdio::inherit());
    match Command::new(program).args(args).stdout(stdout).stderr(stderr).status() {
        Ok(status) => status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        Err(_) => 127,
    }
}

fn resolve_repo(env_value: Option<OsString>, home: &Path) -> PathBuf {
    env_value
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("work/repos/policy-guard"))
}

fn main() -> ExitCode {
    let home = home();
    let repo = resolve_repo(env::var_os("POLICY_GUARD_REPO"), &home);
    let log = env::var_os("LEAN_VERIFY_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share/lean-verify.log"));
    let lake = home.join(".elan/bin/lake");

    if let Some(parent) = log.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let mut handle = match OpenOptions::new().create(true).append(true).open(&log) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("cannot open {}: {error}", log.display());
            return ExitCode::from(1);
        }
    };

    let _ = writeln!(handle, "[{}] start", now_iso());

    if env::set_current_dir(&repo).is_err() {
        let _ = writeln!(handle, "repo missing: {}", repo.display());
        let _ = handle.flush();
        return ExitCode::from(1);
    }

    // "$lake" build --wfail && "$lake" env lean CheckAxioms.lean
    let build = run_logged(&lake, &["build", "--wfail"], &handle);
    let rc = if build == 0 {
        run_logged(&lake, &["env", "lean", "CheckAxioms.lean"], &handle)
    } else {
        build
    };

    let _ = writeln!(handle, "[{}] exit={rc}", now_iso());
    let _ = handle.flush();
    ExitCode::from((rc.rem_euclid(256)) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_repo_uses_default_when_unset_or_empty() {
        let home = Path::new("/home/tester");
        assert_eq!(
            resolve_repo(None, home),
            PathBuf::from("/home/tester/work/repos/policy-guard")
        );
        assert_eq!(
            resolve_repo(Some(OsString::from("")), home),
            PathBuf::from("/home/tester/work/repos/policy-guard")
        );
    }

    #[test]
    fn resolve_repo_respects_env_override() {
        let home = Path::new("/home/tester");
        assert_eq!(
            resolve_repo(Some(OsString::from("/custom/policy-guard")), home),
            PathBuf::from("/custom/policy-guard")
        );
    }
}
