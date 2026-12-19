#!/usr/bin/env rust-script
//! Update DSH from npm, run optional fail-closed `patch-gate` checks, and
//! schedule a delayed service restart.
//!
//! Rust port of `dsh-update.sh`. Env overrides:
//! - `NPM_BIN` / `DSH_BIN` / `DSH_UPDATE_LOG` (testing / custom paths)
//! - `PATCH_GATE_BIN` (default `~/.cargo/bin/patch-gate`)
//! - `PATCH_GATE_MANIFESTS` (optional `:`-separated manifest paths; when set,
//!   runs `<PATCH_GATE_BIN> check --manifest <path>` for each manifest and
//!   aborts before service restart on any failure)
//! - `DSH_RESTART_DELAY_SEC` (default `120`; `0` skips restart reservation)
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
const DEFAULT_RESTART_DELAY_SEC: u64 = 120;

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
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
        format!(
            "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
            rem / 3600,
            (rem % 3600) / 60,
            rem % 60
        )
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

fn capture(cmd: &mut Command) -> Option<String> {
    let out = cmd.stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && !text.is_empty() {
        Some(text)
    } else {
        None
    }
}

fn compare_dot_identifiers(left: &str, right: &str) -> Ordering {
    let lparts: Vec<&str> = left.split('.').collect();
    let rparts: Vec<&str> = right.split('.').collect();
    for idx in 0..lparts.len().max(rparts.len()) {
        let (Some(l), Some(r)) = (lparts.get(idx), rparts.get(idx)) else {
            return lparts.len().cmp(&rparts.len());
        };
        let ordering = match (l.parse::<u64>().ok(), r.parse::<u64>().ok()) {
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

fn split_semver(v: &str) -> (&str, Option<&str>) {
    let without_build = v.split_once('+').map(|(head, _)| head).unwrap_or(v);
    match without_build.split_once('-') {
        Some((core, pre)) if !pre.is_empty() => (core, Some(pre)),
        _ => (without_build, None),
    }
}

/// Compare npm/SemVer 2.0.0 version strings.
///
/// Build metadata (`+...`) is ignored. When core versions match, a stable
/// release sorts greater than a prerelease (e.g. `0.3.0-rc.2 < 0.3.0`).
fn compare_versions(a: &str, b: &str) -> Ordering {
    let (lcore, lpre) = split_semver(a.trim());
    let (rcore, rpre) = split_semver(b.trim());

    let core_ord = compare_dot_identifiers(lcore, rcore);
    if core_ord != Ordering::Equal {
        return core_ord;
    }

    match (lpre, rpre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(lp), Some(rp)) => compare_dot_identifiers(lp, rp),
    }
}

fn parse_restart_delay(raw: Option<&str>) -> u64 {
    match raw {
        Some(value) => match value.trim().parse::<u64>() {
            Ok(delay) => delay,
            Err(_) => {
                eprintln!(
                    "invalid DSH_RESTART_DELAY_SEC={value:?}; falling back to {DEFAULT_RESTART_DELAY_SEC}"
                );
                DEFAULT_RESTART_DELAY_SEC
            }
        },
        None => DEFAULT_RESTART_DELAY_SEC,
    }
}

fn parse_manifest_list(raw: Option<&str>) -> Vec<PathBuf> {
    raw.unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn run_patch_gate_manifests(
    patch_gate_bin: &str,
    manifests: &[PathBuf],
    log_path: &Path,
    log_file: &Option<fs::File>,
) -> bool {
    for manifest in manifests {
        log_to(
            log_path,
            &format!("patch-gate check start: {}", manifest.display()),
        );
        let status = Command::new(patch_gate_bin)
            .args(["check", "--manifest"])
            .arg(manifest)
            .stdin(Stdio::null())
            .stdout(match log_file {
                Some(f) => Stdio::from(f.try_clone().expect("log clone")),
                None => Stdio::null(),
            })
            .stderr(match log_file {
                Some(f) => Stdio::from(f.try_clone().expect("log clone")),
                None => Stdio::null(),
            })
            .status();
        match status {
            Ok(s) if s.success() => {
                log_to(
                    log_path,
                    &format!("patch-gate check PASS: {}", manifest.display()),
                );
            }
            Ok(s) => {
                log_to(
                    log_path,
                    &format!(
                        "patch-gate check FAILED (exit={:?}): {}; aborting before service restart",
                        s.code(),
                        manifest.display()
                    ),
                );
                return false;
            }
            Err(err) => {
                log_to(
                    log_path,
                    &format!(
                        "failed to invoke patch-gate ({patch_gate_bin}) for {}: {err}; aborting before service restart",
                        manifest.display()
                    ),
                );
                return false;
            }
        }
    }
    true
}

fn main() -> ExitCode {
    let Some(home_dir) = home() else {
        eprintln!("HOME is not set or empty");
        return ExitCode::FAILURE;
    };
    let npm = env_non_empty("NPM_BIN").unwrap_or_else(|| "/usr/bin/npm".to_string());
    let dsh = env_non_empty("DSH_BIN")
        .unwrap_or_else(|| home_dir.join(".npm-global/bin/dsh").display().to_string());
    let log_path = env_non_empty("DSH_UPDATE_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".local/share/dsh-update.log"));
    let patch_gate_bin = env_non_empty("PATCH_GATE_BIN")
        .unwrap_or_else(|| home_dir.join(".cargo/bin/patch-gate").display().to_string());
    let manifests = parse_manifest_list(env::var("PATCH_GATE_MANIFESTS").ok().as_deref());
    let restart_delay_sec = parse_restart_delay(env::var("DSH_RESTART_DELAY_SEC").ok().as_deref());

    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    log_to(&log_path, "dsh-update start");
    let current =
        capture(&mut Command::new(&dsh).arg("--version")).unwrap_or_else(|| "unknown".to_string());
    let latest = capture(&mut Command::new(&npm).args(["view", &format!("{PKG}@latest"), "version"]));
    let Some(latest) = latest else {
        log_to(&log_path, "failed to fetch latest version from npm");
        return ExitCode::FAILURE;
    };

    if current == "unknown" {
        log_to(
            &log_path,
            &format!("current version unknown; proceeding to install {latest}"),
        );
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
        .args([
            "install",
            "-g",
            &format!("--allow-scripts={ALLOW_SCRIPTS}"),
            &format!("{PKG}@{latest}"),
        ])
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

    let helper = home_dir.join(
        ".npm-global/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/dsh-subprocess-local",
    );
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

    let new =
        capture(&mut Command::new(&dsh).arg("--version")).unwrap_or_else(|| "unknown".to_string());
    log_to(&log_path, &format!("updated to {new}"));

    if !manifests.is_empty()
        && !run_patch_gate_manifests(&patch_gate_bin, &manifests, &log_path, &log_file)
    {
        return ExitCode::FAILURE;
    }

    if restart_delay_sec == 0 {
        log_to(
            &log_path,
            "update verified; restart skipped (DSH_RESTART_DELAY_SEC=0); manual restart required",
        );
    } else {
        let stamp = local_stamp(true);
        let restart_unit = format!("dsh-update-restart-{stamp}");
        let scheduled = Command::new("systemd-run")
            .args([
                "--user",
                &format!("--on-active={restart_delay_sec}s"),
                &format!("--unit={restart_unit}"),
                "/usr/bin/systemctl",
                "--user",
                "restart",
                "dsh-web",
                "dsh-web-agentrouter",
                "dsh-web6",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if scheduled {
            log_to(
                &log_path,
                &format!(
                    "update verified; restart scheduled as {restart_unit} (+{restart_delay_sec}s)"
                ),
            );
        } else {
            log_to(
                &log_path,
                "update verified but restart scheduling failed; manual restart required",
            );
        }
    }

    log_to(&log_path, "dsh-update done");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::{compare_versions, parse_manifest_list, parse_restart_delay};
    use std::cmp::Ordering;
    use std::path::PathBuf;

    #[test]
    fn orders_semver_versions_with_prerelease_precedence() {
        assert_eq!(compare_versions("0.2.3", "0.2.4"), Ordering::Less);
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("0.2.3-alpha.3", "0.2.3"), Ordering::Less);
        assert_eq!(compare_versions("0.3.0-rc.2", "0.3.0"), Ordering::Less);
        assert_eq!(compare_versions("0.3.0", "0.3.0-rc.2"), Ordering::Greater);
        assert_eq!(
            compare_versions("0.2.3-alpha.10", "0.2.3-alpha.9"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.3.0-alpha.1", "0.3.0-beta.1"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("0.3.0-rc.2+build.1", "0.3.0-rc.2+build.2"),
            Ordering::Equal
        );
    }

    #[test]
    fn parses_restart_delay_and_manifest_list() {
        assert_eq!(parse_restart_delay(None), 120);
        assert_eq!(parse_restart_delay(Some("0")), 0);
        assert_eq!(parse_restart_delay(Some("45")), 45);
        assert_eq!(parse_restart_delay(Some("invalid")), 120);

        assert_eq!(parse_manifest_list(None), Vec::<PathBuf>::new());
        assert_eq!(
            parse_manifest_list(Some(" /a.toml : : /b.toml ")),
            vec![PathBuf::from("/a.toml"), PathBuf::from("/b.toml")]
        );
    }
}
