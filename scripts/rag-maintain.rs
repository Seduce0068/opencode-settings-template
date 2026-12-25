#!/usr/bin/env rust-script
#![forbid(unsafe_code)]

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn create_unique_report_file(dir: &Path) -> std::io::Result<(PathBuf, fs::File)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    for attempt in 0u32..64 {
        let path = dir.join(format!("rag-maintain-{pid}-{nanos}-{attempt}.json"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "could not allocate unique report file",
    ))
}

fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_default())
}

fn date_is() -> String {
    Command::new("date")
        .arg("-Is")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn main() -> ExitCode {
    let home = home();
    let rag_dir = env::var("RAG_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("document/deepseek-harness/default-workspace/rag_poc"));
    let log = env::var("RAG_LOG")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share/rag-maintain.log"));
    let ragcore = env::var("RAGCORE_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/bin/ragcore"));

    // Build extra env overrides (mirrors shell export logic).
    let mut extra: Vec<(String, String)> = Vec::new();

    let has_key = env::var("OPENCODE_API_KEY")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !has_key {
        let env_file = home.join(".dsh/.env");
        if let Ok(content) = fs::read_to_string(&env_file) {
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("OPENCODE_CONSOLE_TOKEN=") {
                    if !rest.is_empty() {
                        extra.push(("OPENCODE_API_KEY".to_string(), rest.to_string()));
                    }
                    break;
                }
            }
        }
    }

    let api_key_present = has_key || extra.iter().any(|(k, _)| k == "OPENCODE_API_KEY");
    if api_key_present {
        let cloud_defaults = [
            ("RAG_CLOUD_ENABLED", "1"),
            ("RAG_CLOUD_BASE_URL", "https://opencode.ai/inference/go/openai/v1"),
            ("RAG_CLOUD_EMBED_MODEL", "gemini-embedding-2"),
            ("RAG_ALLOW_REMOTE_ENDPOINTS", "1"),
            ("RAG_ALLOWED_ENDPOINT_HOSTS", "opencode.ai"),
            ("RAG_VECTOR_SIZE", "3072"),
            ("RAG_COLLECTION", "rag_cloud_3072"),
        ];
        for (k, d) in cloud_defaults {
            if env::var(k).map(|v| v.is_empty()).unwrap_or(true)
                && !extra.iter().any(|(ek, _)| ek == k)
            {
                extra.push((k.to_string(), d.to_string()));
            }
        }
    }

    // Ensure log parent exists.
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let mut log_file = match OpenOptions::new().create(true).append(true).open(&log) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("rag-maintain: cannot open log {}: {err}", log.display());
            return ExitCode::FAILURE;
        }
    };

    let mut write_log = |msg: &str| {
        let _ = writeln!(log_file, "{msg}");
        let _ = log_file.flush();
    };

    write_log(&format!("[{}] start", date_is()));

    if !rag_dir.is_dir() {
        write_log(&format!("rag dir missing: {}", rag_dir.display()));
        return ExitCode::from(1);
    }

    // Change working dir for ragcore (it may rely on cwd).
    if let Err(err) = env::set_current_dir(&rag_dir) {
        write_log(&format!("cannot cd {}: {err}", rag_dir.display()));
        return ExitCode::from(1);
    }

    // Create unique 0600 temp report file without following symlinks or colliding.
    let (report, report_file) = match create_unique_report_file(&std::env::temp_dir()) {
        Ok(pair) => pair,
        Err(err) => {
            write_log(&format!("cannot create report: {err}"));
            return ExitCode::FAILURE;
        }
    };
    let report_guard = TempFileGuard(report.clone());

    let report_file2 = match report_file.try_clone() {
        Ok(f) => f,
        Err(err) => {
            write_log(&format!("cannot clone report handle: {err}"));
            return ExitCode::FAILURE;
        }
    };

    // Run doctor.
    let mut doc_cmd = Command::new(&ragcore);
    doc_cmd.args(["doctor", "--format", "json"]);
    for (k, v) in &extra {
        doc_cmd.env(k, v);
    }
    // Redirect stdout+stderr to report file.
    doc_cmd.stdout(Stdio::from(report_file));
    doc_cmd.stderr(Stdio::from(report_file2));
    let _ = doc_cmd.status(); // ignore exit code

    // Check JSON parse.
    let jq_status = Command::new("jq")
        .args(["-e", "."])
        .arg(&report)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !jq_status.map(|s| s.success()).unwrap_or(false) {
        write_log("doctor produced no JSON:");
        if let Ok(content) = fs::read_to_string(&report) {
            for line in content.lines() {
                write_log(line);
            }
        }
        return ExitCode::from(1);
    }

    // status_of helper via jq.
    let status_of = |name: &str, report: &Path| -> String {
        let out = Command::new("jq")
            .args([
                "-r",
                "--arg",
                "n",
                name,
                ".checks[] | select(.name == $n) | .status",
            ])
            .arg(report)
            .output()
            .ok();
        if let Some(o) = out {
            let text = String::from_utf8_lossy(&o.stdout);
            let first = text.lines().next().unwrap_or("").trim();
            if first.is_empty() {
                String::new()
            } else {
                first.to_string()
            }
        } else {
            String::new()
        }
    };

    let qdrant = status_of("qdrant", &report);
    let embedding = status_of("embedding", &report);
    drop(report_guard);

    if qdrant != "ok" || embedding != "ok" {
        let q = if qdrant.is_empty() { "unknown" } else { &qdrant };
        let e = if embedding.is_empty() {
            "unknown"
        } else {
            &embedding
        };
        write_log(&format!("skip: qdrant={} embedding={}", q, e));
        return ExitCode::SUCCESS;
    }

    // Ingest.
    let mut ing_cmd = Command::new(&ragcore);
    ing_cmd.args(["ingest", "--skip-unreadable"]);
    for (k, v) in &extra {
        ing_cmd.env(k, v);
    }
    let ing_status = ing_cmd.status();
    let rc = ing_status.map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    write_log(&format!("[{}] ingest exit={}", date_is(), rc));
    ExitCode::from(u8::try_from(rc).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn create_unique_report_file_sets_0600_and_avoids_collisions() {
        let dir = env::temp_dir().join(format!(
            "rag-maintain-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let (p1, f1) = create_unique_report_file(&dir).unwrap();
        let (p2, f2) = create_unique_report_file(&dir).unwrap();
        assert_ne!(p1, p2);
        drop(f1);
        drop(f2);

        #[cfg(unix)]
        {
            let mode = fs::metadata(&p1).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        {
            let _g1 = TempFileGuard(p1.clone());
            let _g2 = TempFileGuard(p2.clone());
            assert!(p1.exists());
            assert!(p2.exists());
        }
        assert!(!p1.exists());
        assert!(!p2.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
