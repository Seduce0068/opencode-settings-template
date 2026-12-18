#!/usr/bin/env rust-script
#![forbid(unsafe_code)]
//! dsh-ctl をビルドし、バイナリと .desktop を配置する。

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

fn resolve_home_from(val: Option<OsString>) -> Result<PathBuf, String> {
    match val {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Err("HOME environment variable is unset or empty".to_string()),
    }
}

fn home() -> Result<PathBuf, String> {
    resolve_home_from(env::var_os("HOME"))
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

fn copy_with_mode(source: &Path, destination: &Path, mode: u32) -> Result<(), String> {
    fs::copy(source, destination)
        .map_err(|error| format!("cannot install {}: {error}", source.display()))?;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("cannot chmod {}: {error}", destination.display()))
}

fn expand_home_placeholder(content: &str, home_dir: &Path) -> Result<String, String> {
    let home_str = home_dir
        .to_str()
        .ok_or_else(|| format!("HOME path is not valid UTF-8: {}", home_dir.display()))?;
    if home_str.is_empty() {
        return Err("HOME path is empty".to_string());
    }
    Ok(content.replace("%h", home_str))
}

fn install_desktop_file(
    source: &Path,
    destination: &Path,
    home_dir: &Path,
    mode: u32,
) -> Result<(), String> {
    let template = fs::read_to_string(source)
        .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    let rendered = expand_home_placeholder(&template, home_dir)?;
    fs::write(destination, rendered)
        .map_err(|error| format!("cannot write {}: {error}", destination.display()))?;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("cannot chmod {}: {error}", destination.display()))
}

fn main() -> ExitCode {
    let src = script_dir();
    let home_dir = match home() {
        Ok(dir) => dir,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };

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
    let bin_dir = home_dir.join(".local/bin");
    if let Err(error) = fs::create_dir_all(&bin_dir) {
        eprintln!("mkdir {}: {error}", bin_dir.display());
        return ExitCode::from(1);
    }
    if let Err(message) = copy_with_mode(
        &src.join("target/release/dsh-ctl"),
        &bin_dir.join("dsh-ctl"),
        0o755,
    ) {
        eprintln!("{message}");
        return ExitCode::from(1);
    }

    println!("3/3 .desktop を配置");
    let desktop_dir = home_dir.join(".local/share/applications");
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
        if let Err(message) =
            install_desktop_file(desktop, &desktop_dir.join(name), &home_dir, 0o644)
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn resolve_home_from_rejects_missing_and_empty() {
        assert!(resolve_home_from(None).is_err());
        assert!(resolve_home_from(Some(OsString::new())).is_err());
        assert_eq!(
            resolve_home_from(Some(OsString::from("/home/alice"))).unwrap(),
            PathBuf::from("/home/alice")
        );
    }

    #[test]
    fn expand_home_placeholder_replaces_all_occurrences_literally() {
        let tpl = "Exec=%h/.local/bin/dsh-ctl start\nPath=%h/.local/bin\n";
        let out = expand_home_placeholder(tpl, Path::new("/home/a&b|c\\d")).unwrap();
        assert_eq!(
            out,
            "Exec=/home/a&b|c\\d/.local/bin/dsh-ctl start\nPath=/home/a&b|c\\d/.local/bin\n"
        );
    }

    #[test]
    fn expand_home_placeholder_rejects_empty_home() {
        assert!(expand_home_placeholder("Exec=%h/bin/dsh-ctl", Path::new("")).is_err());
    }

    #[test]
    fn install_desktop_file_expands_sets_mode_and_preserves_source() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = env::temp_dir().join(format!(
            "dsh-ctl-install-test-{}-{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&tmp).unwrap();

        let src_path = tmp.join("dsh-status.desktop");
        let dst_path = tmp.join("installed-dsh-status.desktop");
        let template = "[Desktop Entry]\nExec=%h/.local/bin/dsh-ctl status\n";
        fs::write(&src_path, template).unwrap();

        install_desktop_file(&src_path, &dst_path, Path::new("/home/tester"), 0o644).unwrap();

        assert_eq!(fs::read_to_string(&src_path).unwrap(), template);
        assert_eq!(
            fs::read_to_string(&dst_path).unwrap(),
            "[Desktop Entry]\nExec=/home/tester/.local/bin/dsh-ctl status\n"
        );
        let mode = fs::metadata(&dst_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);

        let _ = fs::remove_dir_all(&tmp);
    }
}
