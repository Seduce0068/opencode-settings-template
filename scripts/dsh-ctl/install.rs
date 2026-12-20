#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! dsh-ctl をビルドし、バイナリと .desktop を配置する。

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

/// `command -v <program>`: PATH 上の実行可能ファイルを探す。
fn which(program: &str) -> bool {
    let path = env::var_os("PATH").unwrap_or_default();
    for directory in env::split_paths(&path) {
        let candidate = if directory.as_os_str().is_empty() {
            PathBuf::from(program)
        } else {
            directory.join(program)
        };
        if let Ok(meta) = fs::metadata(&candidate) {
            if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                return true;
            }
        }
    }
    false
}

/// `SRC="$(cd "$(dirname "$0")" && pwd)"` 相当。
/// rust-script はスクリプトをキャッシュ先で実行するため、元スクリプトの場所を
/// `RUST_SCRIPT_PATH` → argv[0] → カレントディレクトリの順に探し、
/// `Cargo.toml` を持つディレクトリを採用する。
fn script_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = env::var_os("RUST_SCRIPT_PATH") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(arg0) = env::args_os().next() {
        candidates.push(PathBuf::from(arg0));
    }
    if let Ok(current) = env::current_dir() {
        candidates.push(current.join("install.rs"));
    }
    for candidate in &candidates {
        if let Some(parent) = candidate.parent() {
            if parent.join("Cargo.toml").is_file() {
                return fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn copy_with_mode(source: &PathBuf, destination: &PathBuf, mode: u32) -> Result<(), String> {
    fs::copy(source, destination)
        .map_err(|error| format!("cannot install {}: {error}", source.display()))?;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("cannot chmod {}: {error}", destination.display()))
}

fn main() -> ExitCode {
    let src = script_dir();

    println!("1/3 ビルド");
    match Command::new("cargo")
        .arg("build")
        .arg("--release")
        .current_dir(&src)
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => return ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(error) => {
            eprintln!("cargo: {error}");
            return ExitCode::from(127);
        }
    }

    println!("2/3 バイナリを配置");
    let bin_dir = home().join(".local/bin");
    if let Err(error) = fs::create_dir_all(&bin_dir) {
        eprintln!("mkdir {}: {error}", bin_dir.display());
        return ExitCode::from(1);
    }
    if let Err(message) =
        copy_with_mode(&src.join("target/release/dsh-ctl"), &bin_dir.join("dsh-ctl"), 0o755)
    {
        eprintln!("{message}");
        return ExitCode::from(1);
    }

    println!("3/3 .desktop を配置");
    let desktop_dir = home().join(".local/share/applications");
    if let Err(error) = fs::create_dir_all(&desktop_dir) {
        eprintln!("mkdir {}: {error}", desktop_dir.display());
        return ExitCode::from(1);
    }
    let mut desktop_files: Vec<PathBuf> = match fs::read_dir(src.join("desktop")) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| match path.file_name() {
                Some(name) => {
                    let name = name.to_string_lossy();
                    name.starts_with("dsh-") && name.ends_with(".desktop")
                }
                None => false,
            })
            .collect(),
        Err(error) => {
            eprintln!("cannot read {}: {error}", src.join("desktop").display());
            return ExitCode::from(1);
        }
    };
    desktop_files.sort();
    if desktop_files.is_empty() {
        eprintln!(
            "install: cannot stat '{}': No such file or directory",
            src.join("desktop/dsh-*.desktop").display()
        );
        return ExitCode::from(1);
    }
    for desktop in &desktop_files {
        let name = match desktop.file_name() {
            Some(name) => name,
            None => continue,
        };
        if let Err(message) = copy_with_mode(desktop, &desktop_dir.join(name), 0o644) {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    }

    if which("update-desktop-database") {
        let _ = Command::new("update-desktop-database").arg(&desktop_dir).status();
    }
    if which("kbuildsycoca6") {
        let _ = Command::new("kbuildsycoca6")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    println!("done");
    ExitCode::SUCCESS
}
