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
use std::process::{Command, ExitCode, ExitStatus, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const VERIFY_PATTERN: [&str; 5] = [
    "did not activate",
    "incompatible with dsh",
    "pending (waiting",
    "failed to import",
    "syntaxerror",
];

const MAX_SNIPPET_LINES: usize = 15;
const MAX_SNIPPET_CHARS: usize = 1500;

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
    let line = format!("[{}] {message}", local_stamp(false));
    eprintln!("{line}");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => {
                if matches!(chars.peek(), Some('[')) {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
            }
            '\r' => {
                if matches!(chars.peek(), Some('\n')) {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn bounded_tail_snippet(text: &str, max_lines: usize, max_chars: usize) -> String {
    if max_lines == 0 || max_chars == 0 {
        return String::new();
    }
    let sanitized = sanitize_text(text);
    let lines: Vec<&str> = sanitized
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = lines.len().saturating_sub(max_lines);
    let tail = lines[start..].join("\n");
    let count = tail.chars().count();
    if count <= max_chars {
        return tail;
    }
    if max_chars > 3 {
        let keep = max_chars - 3;
        let suffix: String = tail.chars().skip(count - keep).collect();
        format!("...{suffix}")
    } else {
        tail.chars().skip(count - max_chars).collect()
    }
}

fn format_exit_status(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => format!("terminated ({status})"),
    }
}

fn format_output_snippet(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.into_owned(),
        (true, false) => stderr.into_owned(),
        (false, false) => format!("stdout:\n{stdout}\nstderr:\n{stderr}"),
    };
    bounded_tail_snippet(&combined, MAX_SNIPPET_LINES, MAX_SNIPPET_CHARS)
}

fn match_verify_pattern(stderr_text: &str) -> Option<&'static str> {
    let lower = stderr_text.to_lowercase();
    VERIFY_PATTERN
        .iter()
        .copied()
        .find(|pattern| lower.contains(pattern))
}

fn copy(from: &Path, to: &Path, log_file: &Path) -> bool {
    if let Err(err) = fs::copy(from, to) {
        log_to(
            log_file,
            &format!("copy {} -> {} failed: {err}", from.display(), to.display()),
        );
        false
    } else {
        true
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::read(a), fs::read(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn run_logged(cmd: &mut Command, label: &str, log_file: &Path) -> bool {
    match cmd.stdin(Stdio::null()).output() {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            let status_desc = format_exit_status(output.status);
            let snippet = format_output_snippet(&output);
            if snippet.is_empty() {
                log_to(
                    log_file,
                    &format!("{label} failed ({status_desc}; no output)"),
                );
            } else {
                log_to(
                    log_file,
                    &format!("{label} failed ({status_desc}); output tail:\n{snippet}"),
                );
            }
            false
        }
        Err(err) => {
            log_to(log_file, &format!("{label} failed to spawn: {err}"));
            false
        }
    }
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
    let Some(home_dir) = home() else {
        eprintln!("HOME is not set or empty");
        return ExitCode::FAILURE;
    };
    let profile = env_non_empty("PROFILE").unwrap_or_else(|| "web".to_string());
    let profile_dir = env_non_empty("PROFILE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(format!(".dsh/profiles/{profile}")));
    let log_file = env_non_empty("LOG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".local/share/dsh-plugin-update.log"));
    let backup_root = env_non_empty("BACKUP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".local/share/dsh-plugin-update-backups"));
    let dsh_bin = env_non_empty("DSH_BIN")
        .unwrap_or_else(|| home_dir.join(".npm-global/bin/dsh").display().to_string());
    let router_unit =
        env_non_empty("ROUTER_UNIT").unwrap_or_else(|| "dsh-web-agentrouter".to_string());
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
        log_to(
            &log_file,
            &format!("cannot create backup dir {}: {err}", backup_dir.display()),
        );
        return ExitCode::FAILURE;
    }

    let pkg = profile_dir.join("package.json");
    let lock = profile_dir.join("pnpm-lock.yaml");

    let rollback = || {
        copy(&backup_dir.join("package.json"), &pkg, &log_file);
        copy(&backup_dir.join("pnpm-lock.yaml"), &lock, &log_file);
        let mut cmd = Command::new("pnpm");
        cmd.args(["install", "--frozen-lockfile"])
            .current_dir(&profile_dir);
        let _ = run_logged(
            &mut cmd,
            "rollback (pnpm install --frozen-lockfile)",
            &log_file,
        );
    };

    log_to(&log_file, &format!("plugin update start (profile={profile})"));
    if !copy(&pkg, &backup_dir.join("package.json"), &log_file)
        || !copy(&lock, &backup_dir.join("pnpm-lock.yaml"), &log_file)
    {
        log_to(
            &log_file,
            "failed to back up package.json or pnpm-lock.yaml; aborting",
        );
        return ExitCode::FAILURE;
    }

    let mut update_cmd = Command::new("pnpm");
    update_cmd
        .args(["update", "--latest"])
        .current_dir(&profile_dir);
    if !run_logged(&mut update_cmd, "pnpm update --latest", &log_file) {
        log_to(&log_file, "pnpm update failed; rolling back");
        rollback();
        return ExitCode::FAILURE;
    }

    // 非互換な最新版を引くプラグインを一時的に更新前バージョンへ戻すためのピン留めリスト。
    // dsh-remote は v2.0.0 で DSH 0.3.0-rc.3 に対応したためピン留めを解除済み。
    const PINNED_PLUGINS: &[&str] = &[];
    for name in PINNED_PLUGINS {
        let backup_version = version_of(&backup_dir.join("package.json"), name);
        let current_version = version_of(&pkg, name);
        if let (Some(want), Some(have)) = (backup_version, current_version) {
            if want != have {
                let spec = format!("{name}@{want}");
                let mut pin_cmd = Command::new("pnpm");
                pin_cmd
                    .args(["add", "--save-exact", &spec])
                    .current_dir(&profile_dir);
                let pinned = run_logged(
                    &mut pin_cmd,
                    &format!("pnpm add --save-exact {spec}"),
                    &log_file,
                );
                log_to(
                    &log_file,
                    &format!("pin {name}={want} (latest was {have}) pinned={pinned}"),
                );
                if !pinned {
                    log_to(
                        &log_file,
                        &format!("failed to pin {name}={want}; rolling back"),
                    );
                    rollback();
                    return ExitCode::FAILURE;
                }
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
    let dump_status = {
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
            .env("DSH_HOME", home_dir.join(".dsh"))
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .status()
    };
    match dump_status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            let status_desc = format_exit_status(status);
            let raw_stderr = fs::read_to_string(&verify_err).unwrap_or_default();
            let snippet = bounded_tail_snippet(&raw_stderr, MAX_SNIPPET_LINES, MAX_SNIPPET_CHARS);
            if snippet.is_empty() {
                log_to(
                    &log_file,
                    &format!(
                        "dump-config failed ({status_desc}, backup_dir={}; no stderr output); rolling back",
                        backup_dir.display()
                    ),
                );
            } else {
                log_to(
                    &log_file,
                    &format!(
                        "dump-config failed ({status_desc}, backup_dir={}); dump-config.stderr tail:\n{snippet}\nrolling back",
                        backup_dir.display()
                    ),
                );
            }
            rollback();
            return ExitCode::FAILURE;
        }
        Err(err) => {
            log_to(
                &log_file,
                &format!(
                    "dump-config failed to spawn ({dsh_bin}, backup_dir={}): {err}; rolling back",
                    backup_dir.display()
                ),
            );
            rollback();
            return ExitCode::FAILURE;
        }
    }

    let raw_stderr = fs::read_to_string(&verify_err).unwrap_or_default();
    if let Some(matched) = match_verify_pattern(&raw_stderr) {
        let snippet = bounded_tail_snippet(&raw_stderr, MAX_SNIPPET_LINES, MAX_SNIPPET_CHARS);
        if snippet.is_empty() {
            log_to(
                &log_file,
                &format!(
                    "verification failed (matched pattern={matched:?}, backup_dir={}); rolling back",
                    backup_dir.display()
                ),
            );
        } else {
            log_to(
                &log_file,
                &format!(
                    "verification failed (matched pattern={matched:?}, backup_dir={}); dump-config.stderr tail:\n{snippet}\nrolling back",
                    backup_dir.display()
                ),
            );
        }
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
        let mut restart_cmd = Command::new("systemd-run");
        restart_cmd.args([
            "--user",
            &format!("--on-active={restart_delay_sec}s"),
            &format!("--unit={restart_unit}"),
            "/usr/bin/systemctl",
            "--user",
            "restart",
            &router_unit,
        ]);
        let scheduled = run_logged(&mut restart_cmd, "systemd-run", &log_file);
        if scheduled {
            log_to(
                &log_file,
                &format!(
                    "update verified; restart scheduled as {restart_unit} (+{restart_delay_sec}s)"
                ),
            );
        } else {
            log_to(
                &log_file,
                "update verified but restart scheduling failed; manual restart required",
            );
        }
    }

    log_to(&log_file, "plugin update done");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_tail_snippet_handles_empty_and_whitespace() {
        assert_eq!(bounded_tail_snippet("", 15, 1500), "");
        assert_eq!(bounded_tail_snippet("   \n\r\n\t  \n", 15, 1500), "");
        assert_eq!(bounded_tail_snippet("hello", 0, 1500), "");
        assert_eq!(bounded_tail_snippet("hello", 15, 0), "");
    }

    #[test]
    fn bounded_tail_snippet_keeps_last_n_lines() {
        let input = (1..=20)
            .map(|i| format!("line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let got = bounded_tail_snippet(&input, 5, 1500);
        assert_eq!(got, "line-16\nline-17\nline-18\nline-19\nline-20");
    }

    #[test]
    fn bounded_tail_snippet_truncates_utf8_safely_by_char_limit() {
        let input = "あいうえおかきくけこさしすせそ";
        let got = bounded_tail_snippet(input, 15, 8);
        assert_eq!(got.chars().count(), 8);
        assert_eq!(got, "...さしすせそ");

        let tiny = bounded_tail_snippet(input, 15, 3);
        assert_eq!(tiny, "すせそ");
    }

    #[test]
    fn bounded_tail_snippet_sanitizes_ansi_and_control_chars() {
        let input = "\x1b[31mERR_PNPM_FETCH_404\x1b[0m\r\nprogress 50%\rprogress 100%\x07\x00\n";
        let got = bounded_tail_snippet(input, 15, 1500);
        assert_eq!(got, "ERR_PNPM_FETCH_404\nprogress 50%\nprogress 100%");
    }

    #[test]
    fn match_verify_pattern_matches_case_insensitively() {
        assert_eq!(
            match_verify_pattern("WARN Plugin foo DID NOT ACTIVATE"),
            Some("did not activate")
        );
        assert_eq!(
            match_verify_pattern("plugin bar is Incompatible with DSH 0.3"),
            Some("incompatible with dsh")
        );
        assert_eq!(
            match_verify_pattern("plugin baz Pending (waiting for peer)"),
            Some("pending (waiting")
        );
        assert_eq!(
            match_verify_pattern("ERROR: Failed to Import ./index.js"),
            Some("failed to import")
        );
        assert_eq!(
            match_verify_pattern("SyntaxError: Unexpected token '}'"),
            Some("syntaxerror")
        );
        assert_eq!(
            match_verify_pattern("all plugins loaded cleanly\nready"),
            None
        );
    }

    #[test]
    fn log_to_appends_timestamped_line() {
        let path = env::temp_dir().join(format!(
            "dsh-plugin-update-test-{}.log",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        log_to(&path, "observability test line");
        let content = fs::read_to_string(&path).expect("log file should be written");
        let _ = fs::remove_file(&path);
        assert!(content.contains("observability test line"));
        assert!(content.starts_with('['));
        assert!(content.contains("+09:00] observability test line"));
    }
}
