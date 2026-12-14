#!/usr/bin/env rust-script
//! Re-apply the SameSite=Lax compatibility patch after npm updates.
//!
//! dsh hardcodes SameSite=Strict in two packages:
//!   - dsh-host-authentication-token (host auth cookie)
//!   - dsh-client-remote-connection (remote connection cookie)
//! Android/Edge withholds SameSite=Strict cookies on a cold PWA launch
//! (cross-site top-level navigation), producing a 401. Rewrite it to
//! SameSite=Lax in both the TypeScript source and the compiled library.
//! Upstream issue: https://github.com/deepseek-ai/deepseek-harness/discussions/5362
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

fn main() {
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    // npm の配置は更新で変わる（かつては dsh 配下にネスト、現在はトップレベル）。
    let roots = [
        home.join(".npm-global/lib/node_modules/@deepseek-ai"),
        home.join(".npm-global/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai"),
    ];
    let packages: [(&str, [&str; 2]); 2] = [
        (
            "dsh-host-authentication-token",
            ["src/browser-auth.ts", "lib/index.js"],
        ),
        (
            "dsh-client-remote-connection",
            ["src/remote-auth.ts", "lib/index.js"],
        ),
    ];
    let mut patched_files = 0;
    for root in roots {
        for (package, files) in packages {
            for rel in files {
                let path = root.join(package).join(rel);
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                if text.contains("SameSite=Strict") {
                    let patched = text.replace("SameSite=Strict", "SameSite=Lax");
                    match fs::write(&path, patched) {
                        Ok(()) => patched_files += 1,
                        Err(err) => eprintln!("samesite-lax: {}: {err}", path.display()),
                    }
                }
            }
        }
    }
    println!("samesite-lax: patched {patched_files} file(s)");
}
