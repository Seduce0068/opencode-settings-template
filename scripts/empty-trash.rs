#!/usr/bin/env rust-script
//! Empty the XDG trash and announce it. Rust port of `empty_trash.sh`.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let Some(home) = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    else {
        eprintln!("empty-trash: HOME is not set or empty");
        std::process::exit(1);
    };
    let trash = home.join(".local/share/Trash");
    if let Ok(entries) = fs::read_dir(&trash) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let removed = if file_type.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(err) = removed {
                eprintln!("empty-trash: {}: {err}", path.display());
            }
        }
    }
    let _ = Command::new("notify-send")
        .args(["ゴミ箱を空にしました", "ディスク容量が解放されました。"])
        .status();
}
