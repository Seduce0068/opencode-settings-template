#!/usr/bin/env rust-script
#![forbid(unsafe_code)]

use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn home() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn collect_git_repos(dir: &Path, depth: usize, maxdepth: usize, out: &mut Vec<PathBuf>) {
    if depth > maxdepth {
        return;
    }
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if !ft.is_dir() {
            continue;
        }
        if entry.file_name() == ".git" {
            out.push(dir.to_path_buf());
            continue; // prune
        }
        if depth < maxdepth {
            collect_git_repos(&path, depth + 1, maxdepth, out);
        }
    }
}

fn has_glob_prefix(dir: &Path, prefix: &str) -> bool {
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                if name.starts_with(prefix) {
                    // ensure it's a file-ish (not dir) - original compgen -G matches any
                    return true;
                }
            }
        }
    }
    false
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        if let Ok(meta) = fs::metadata(path) {
            return meta.permissions().mode() & 0o111 != 0;
        }
        false
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false)
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let roots: Vec<PathBuf> = if args.is_empty() {
        vec![
            home().join("document"),
            home().join("work"),
            home().join("repos"),
        ]
    } else {
        args.into_iter().map(PathBuf::from).collect()
    };

    let mut repos: Vec<PathBuf> = Vec::new();
    for root in &roots {
        collect_git_repos(root, 0, 4, &mut repos);
    }
    repos.sort();
    repos.dedup();

    println!("repo\tmarkdownlint\tcli2\tgithooks\thookspath\tci\tagents\tprecommit");

    let h = home();
    for repo in &repos {
        let md = if has_glob_prefix(repo, ".markdownlint") {
            "yes"
        } else {
            "no"
        };
        let cli2 = if has_glob_prefix(repo, ".markdownlint-cli2") {
            "yes"
        } else {
            "no"
        };
        let hooks = if repo.join(".githooks").is_dir() {
            "yes"
        } else {
            "no"
        };
        let agents = if repo.join("AGENTS.md").is_file() {
            "yes"
        } else {
            "no"
        };
        let mut precommit = "-".to_string();
        let pc = repo.join(".githooks/pre-commit");
        if pc.is_file() {
            if is_executable(&pc) {
                precommit = "exec".to_string();
            } else {
                precommit = "noexec".to_string();
            }
        }
        let hookspath = Command::new("git")
            .args(["-C", repo.to_str().unwrap_or(""), "config", "core.hooksPath"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());

        // ci count
        let mut ci: usize = 0;
        let wf = repo.join(".github/workflows");
        if let Ok(rd) = fs::read_dir(&wf) {
            for entry in rd.flatten() {
                if let Ok(name) = entry.file_name().into_string() {
                    if name.ends_with(".yml") || name.ends_with(".yaml") {
                        ci += 1;
                    }
                }
            }
        }

        let display = repo.to_string_lossy();
        let home_str = h.to_string_lossy();
        let display = if let Some(stripped) = display.strip_prefix(home_str.as_ref()) {
            stripped.trim_start_matches('/').to_string()
        } else {
            display.to_string()
        };

        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            display, md, cli2, hooks, hookspath, ci, agents, precommit
        );
    }
}
