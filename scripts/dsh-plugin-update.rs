#!/usr/bin/env rust-script
//! Update the DSH web profile's plugins with pnpm and verify the result.
//!
//! Rust port of `dsh-plugin-update.sh`: backs up package.json and the lockfile,
//! runs `pnpm update --latest`, verifies the profile still loads via
//! `dsh --dump-config`, and rolls back on any failure. On success it schedules
//! a router restart with systemd-run (ROUTER_RESTART_DELAY_SEC, default 120;
//! 0 disables). Paths can be overridden with PROFILE_DIR / LOG_FILE /
//! BACKUP_ROOT / DSH_BIN / ROUTER_UNIT for testing.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const VERIFY_PATTERN: [&str; 5] = [
    "did not activate",
    "incompatible with dsh",
    "pending (waiting",
    "failed to import",
    "syntaxerror",
];

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn local_stamp(compact: bool) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = secs as i64 + 9 * 3600;
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if compact {
        format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", rem / 3600, (rem % 3600) / 60, rem % 60)
    } else {
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+09:00",
            rem / 3600,
            (rem % 3600) / 60,
            rem % 60
        )
    }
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
        let _ = writeln!(file, "[{}] {message}", local_stamp(false));
    }
}

fn copy(from: &Path, to: &Path) {
    if let Err(err) = fs::copy(from, to) {
        eprintln!("copy {} -> {} failed: {err}", from.display(), to.display());
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::read(a), fs::read(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn run_status(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}


fn version_of(path: &Path, name: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let key = format!("\"{name}\":");
    let index = text.find(&key)?;
    let after = &text[index + key.len()..];
    let start = after.find('"')? + 1;
    let end = after[start..].find('"')? + start;
    let version = after[start..end].trim_start_matches(['^', '~', '=']);
    if version.is_empty() {
        None
    } else {
        Some(version.to_string())
    }
}

fn main() -> ExitCode {
    let profile = env::var("PROFILE").unwrap_or_else(|_| "web".to_string());
    let profile_dir = env::var("PROFILE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(format!(".dsh/profiles/{profile}")));
    let log_file = env::var("LOG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/share/dsh-plugin-update.log"));
    let backup_root = env::var("BACKUP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/share/dsh-plugin-update-backups"));
    let dsh_bin = env::var("DSH_BIN")
        .unwrap_or_else(|_| home().join(".npm-global/bin/dsh").display().to_string());
    let router_unit =
        env::var("ROUTER_UNIT").unwrap_or_else(|_| "dsh-web-agentrouter".to_string());
    let restart_delay_sec = match env::var("ROUTER_RESTART_DELAY_SEC") {
        Ok(value) => match value.trim().parse::<u64>() {
            Ok(delay) => delay,
            Err(_) => {
                eprintln!("invalid ROUTER_RESTART_DELAY_SEC={value:?}; falling back to 120");
                120
            }
        },
        Err(_) => 120,
    };
    let stamp = local_stamp(true);
    let backup_dir = backup_root.join(&stamp);

    if let Some(parent) = log_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(err) = fs::create_dir_all(&backup_dir) {
        eprintln!("cannot create backup dir {}: {err}", backup_dir.display());
        return ExitCode::FAILURE;
    }

    let pkg = profile_dir.join("package.json");
    let lock = profile_dir.join("pnpm-lock.yaml");

    let rollback = || {
        copy(&backup_dir.join("package.json"), &pkg);
        copy(&backup_dir.join("pnpm-lock.yaml"), &lock);
        let mut cmd = Command::new("pnpm");
        cmd.args(["install", "--frozen-lockfile"])
            .current_dir(&profile_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = run_status(&mut cmd);
    };

    log_to(&log_file, &format!("plugin update start (profile={profile})"));
    copy(&pkg, &backup_dir.join("package.json"));
    copy(&lock, &backup_dir.join("pnpm-lock.yaml"));

    let pnpm_update = Command::new("pnpm")
        .arg("update")
        .arg("--latest")
        .current_dir(&profile_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !pnpm_update {
        log_to(&log_file, "pnpm update failed; rolling back");
        rollback();
        return ExitCode::FAILURE;
    }

    // dsh-remote は dsh 0.2.3-alpha.3 と非互換な最新版 (1.6.8) を引くため、
    // 更新前の互換バージョンへ戻してから検証する。
    const PINNED_PLUGINS: &[&str] = &["dsh-remote"];
    for name in PINNED_PLUGINS {
        let backup_version = version_of(&backup_dir.join("package.json"), name);
        let current_version = version_of(&pkg, name);
        if let (Some(want), Some(have)) = (backup_version, current_version) {
            if want != have {
                let spec = format!("{name}@{want}");
                let pinned = Command::new("pnpm")
                    .args(["add", "--save-exact", &spec])
                    .current_dir(&profile_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                log_to(
                    &log_file,
                    &format!("pin {name}={want} (latest was {have}) pinned={pinned}"),
                );
            }
        }
    }

    if same_file(&backup_dir.join("package.json"), &pkg)
        && same_file(&backup_dir.join("pnpm-lock.yaml"), &lock)
    {
        log_to(&log_file, "already up to date");
        return ExitCode::SUCCESS;
    }

    let verify_err = backup_dir.join("dump-config.stderr");
    let dump_ok = {
        let stderr = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&verify_err)
            .map(Stdio::from)
            .unwrap_or(Stdio::null());
        let stdout = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(backup_dir.join("dump-config.yml"))
            .map(Stdio::from)
            .unwrap_or(Stdio::null());
        Command::new(&dsh_bin)
            .args(["--profile", &profile, "--dump-config"])
            .env("DSH_HOME", home().join(".dsh"))
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    if !dump_ok {
        log_to(&log_file, "dump-config failed; rolling back");
        rollback();
        return ExitCode::FAILURE;
    }

    let stderr_text = fs::read_to_string(&verify_err)
        .unwrap_or_default()
        .to_lowercase();
    if VERIFY_PATTERN
        .iter()
        .any(|pattern| stderr_text.contains(pattern))
    {
        log_to(&log_file, "verification failed; rolling back");
        rollback();
        return ExitCode::FAILURE;
    }

    if restart_delay_sec == 0 {
        log_to(
            &log_file,
            "update verified; restart skipped (ROUTER_RESTART_DELAY_SEC=0); manual restart required",
        );
    } else {
        let restart_unit = format!("dsh-plugin-update-restart-{stamp}");
        let scheduled = Command::new("systemd-run")
            .args([
                "--user",
                &format!("--on-active={restart_delay_sec}s"),
                &format!("--unit={restart_unit}"),
                "/usr/bin/systemctl",
                "--user",
                "restart",
                &router_unit,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if scheduled {
            log_to(
                &log_file,
                &format!("update verified; restart scheduled as {restart_unit} (+{restart_delay_sec}s)"),
            );
        } else {
            log_to(&log_file, "update verified but restart scheduling failed; manual restart required");
        }
    }

    log_to(&log_file, "plugin update done");
    ExitCode::SUCCESS
}
