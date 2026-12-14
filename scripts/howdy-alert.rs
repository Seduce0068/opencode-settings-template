#!/usr/bin/env rust-script
//! Play a sound whenever a pam_howdy authentication appears in the journal.
//! Rust port of `howdy-alert.sh`.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

const SOUND: &str = "/usr/share/sounds/freedesktop/stereo/message.oga";

fn main() {
    let mut journal = match Command::new("journalctl")
        .args(["-f", "-t", "pam_howdy", "-t", "sudo", "--no-pager"])
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("howdy-alert: failed to start journalctl: {err}");
            return;
        }
    };
    let Some(stdout) = journal.stdout.take() else {
        return;
    };
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if line.contains("pam_howdy") {
            let _ = Command::new("paplay").arg(SOUND).spawn();
        }
    }
    let _ = journal.wait();
}
