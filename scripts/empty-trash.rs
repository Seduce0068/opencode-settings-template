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
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let trash = home.join(".local/share/Trash");
    if let Ok(entries) = fs::read_dir(&trash) {
        for entry in entries.flatten() {
            let path = entry.path();
            let removed = if path.is_dir() {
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
