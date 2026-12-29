#!/usr/bin/env rust-script
//! Meat prompt proxy for DeepAI Code's free models.
//!
//! DeepAI's API needs a Pro subscription (the free tier only exists inside the
//! DeepAI Code GUI), so the free workflow is a human-in-the-loop (HITL) relay:
//!
//!   1. deepai-relay new "your prompt"         # save batch + copy 1-line trigger + notify/open GUI
//!   2. Paste the 1-line trigger into a fresh DeepAI Code chat
//!   3. Or inspect / emit triggers via `next` and `trigger`, and attach answers via `save`
//!
//! Batches live in ~/.local/share/deepai-relay/ as markdown files, so a long
//! session can be replayed or reviewed later. No network calls are made here.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DESKTOP_ID: &str = "org.deepai.code.desktop";
const APPIMAGE_GLOB_PREFIX: &str = "DeepAI-Code-";
const APPIMAGE_GLOB_SUFFIX: &str = ".AppImage";
const RESPONSE_MARK: &str = "## Response";

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn store_dir() -> PathBuf {
    env::var_os("DEEPAI_RELAY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local").join("share").join("deepai-relay"))
}

fn expanduser(input: &str) -> PathBuf {
    if input == "~" {
        home_dir()
    } else if let Some(rest) = input.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(input)
    }
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false)
    }
}

fn which(name: &str) -> bool {
    if name.contains('/') || name.contains('\\') {
        let path = Path::new(name);
        return path.is_file() && is_executable(path);
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(name);
            if candidate.is_file() && is_executable(&candidate) {
                return true;
            }
        }
    }
    false
}

fn read_text(path: &Path) -> String {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn batches() -> Vec<PathBuf> {
    let store = store_dir();
    let mut result = Vec::new();
    if let Ok(entries) = fs::read_dir(&store) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                result.push(path);
            }
        }
    }
    result.sort();
    result
}

fn pending_batches() -> Vec<PathBuf> {
    batches()
        .into_iter()
        .filter(|path| !read_text(path).contains(RESPONSE_MARK))
        .collect()
}

fn relay_script_path() -> PathBuf {
    let arg0 = env::args().next().unwrap_or_default();
    let path = PathBuf::from(arg0);
    if path.exists() {
        path.canonicalize().unwrap_or(path)
    } else {
        home_dir().join(".config/opencode/scripts/deepai-relay.rs")
    }
}

fn build_trigger_prompt(batch_path: &Path) -> String {
    let relay_script = relay_script_path();
    format!(
        "次の未回答バッチファイルを読み、プロンプトに回答した結果を `{relay} save {batch} -` で保存してください。\
         元のプロジェクトファイル編集・外部送信・無関係なコマンド実行は禁止です。 バッチ: {batch}",
        relay = relay_script.display(),
        batch = batch_path.display()
    )
}

fn resolve(target: &str) -> PathBuf {
    let path = expanduser(target);
    if path.exists() {
        return path;
    }
    let matches: Vec<PathBuf> = batches()
        .into_iter()
        .filter(|batch| {
            batch
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with(target))
                .unwrap_or(false)
        })
        .collect();
    if matches.is_empty() {
        eprintln!("deepai-relay: no batch matches '{target}'");
        std::process::exit(1);
    }
    if matches.len() > 1 {
        let names: Vec<String> = matches
            .iter()
            .filter_map(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .collect();
        eprintln!(
            "deepai-relay: ambiguous batch '{target}': {}",
            names.join(", ")
        );
        std::process::exit(1);
    }
    matches[0].clone()
}

fn is_boundary_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

fn is_placeholder_secret(val: &str) -> bool {
    if val.len() < 8 {
        return true;
    }
    if val.starts_with('<') || val.starts_with('$') {
        return true;
    }
    let low = val.to_lowercase();
    if [
        "your_",
        "example",
        "placeholder",
        "changeme",
        "redacted",
        "dummy",
    ]
    .iter()
    .any(|token| low.contains(token))
    {
        return true;
    }
    val.chars().all(|ch| ch == 'x' || ch == 'X' || ch == '*')
}

fn scan_for_secrets(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return Some("PEM private key".to_string());
    }

    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();

    let starts_with = |i: usize, needle: &str| -> bool {
        let needle_chars: Vec<char> = needle.chars().collect();
        i + needle_chars.len() <= n && chars[i..i + needle_chars.len()] == needle_chars[..]
    };
    let count_class = |i: usize, allowed: fn(char) -> bool| -> usize {
        let mut count = 0;
        while i + count < n && allowed(chars[i + count]) {
            count += 1;
        }
        count
    };

    for i in 0..n {
        let boundary = i == 0 || !is_boundary_char(chars[i - 1]);
        if !boundary {
            continue;
        }

        // API secret key (sk-*)
        for prefix in ["sk-proj-", "sk-ant-", "sk-"] {
            if starts_with(i, prefix) {
                let allowed = |ch: char| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
                if count_class(i + prefix.chars().count(), allowed) >= 20 {
                    return Some("API secret key (sk-*)".to_string());
                }
            }
        }

        // Google API key
        if starts_with(i, "AIza") {
            let allowed = |ch: char| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
            if count_class(i + 4, allowed) >= 30 {
                return Some("Google API key".to_string());
            }
        }

        // GitHub token
        for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "github_pat_"] {
            if starts_with(i, prefix) {
                let allowed = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
                if count_class(i + prefix.chars().count(), allowed) >= 20 {
                    return Some("GitHub token".to_string());
                }
            }
        }

        // AWS access key
        if starts_with(i, "AKIA") {
            let allowed = |ch: char| ch.is_ascii_uppercase() || ch.is_ascii_digit();
            let count = count_class(i + 4, allowed);
            if count >= 16 {
                let next = i + 4 + 16;
                let lookahead_ok = next >= n || !chars[next].is_ascii_alphanumeric();
                if lookahead_ok {
                    return Some("AWS access key".to_string());
                }
            }
        }

        // Slack token
        for prefix in ["xoxb-", "xoxp-", "xapp-"] {
            if starts_with(i, prefix) {
                let allowed = |ch: char| ch.is_ascii_alphanumeric() || ch == '-';
                if count_class(i + prefix.chars().count(), allowed) >= 16 {
                    return Some("Slack token".to_string());
                }
            }
        }

        // NVIDIA API key
        if starts_with(i, "nvapi-") {
            let allowed = |ch: char| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
            if count_class(i + 6, allowed) >= 20 {
                return Some("NVIDIA API key".to_string());
            }
        }
    }

    let env_names = [
        "RADEON_API_KEY",
        "LOGFARE_API_KEY",
        "NVIDIA_API_KEY",
        "OPENCODE_CONSOLE_TOKEN",
        "DEEPAI_API_KEY",
    ];
    for i in 0..n {
        for name in env_names {
            let name_chars: Vec<char> = name.chars().collect();
            if i + name_chars.len() + 1 > n {
                continue;
            }
            if chars[i..i + name_chars.len()] != name_chars[..] {
                continue;
            }
            if i > 0 && !chars[i - 1].is_whitespace() {
                continue;
            }
            if chars[i + name_chars.len()] != '=' {
                continue;
            }
            let mut j = i + name_chars.len() + 1;
            while j < n && !chars[j].is_whitespace() {
                j += 1;
            }
            let raw: String = chars[i + name_chars.len() + 1..j].iter().collect();
            let val = raw.trim_matches(|ch| ch == '"' || ch == '\'');
            if !is_placeholder_secret(val) {
                return Some("provider key environment assignment".to_string());
            }
        }
    }

    None
}

fn slug(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '-' {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else if ch.is_whitespace() || ch == '_' {
            if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    let limited: String = trimmed.chars().take(limit).collect();
    let limited = limited.trim_matches('-').to_string();
    if limited.is_empty() {
        "prompt".to_string()
    } else {
        limited
    }
}

fn copy_to_clipboard(text: &str) -> String {
    let commands: [&[&str]; 3] = [
        &["wl-copy"],
        &["xclip", "-selection", "clipboard"],
        &["xsel", "--clipboard", "--input"],
    ];
    for command in commands {
        if which(command[0]) {
            let mut child = match Command::new(command[0])
                .args(&command[1..])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(_) => continue,
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            match child.wait_with_output() {
                Ok(output) if output.status.success() => {
                    return command[0].to_string();
                }
                _ => continue,
            }
        }
    }
    String::new()
}

fn send_notification(title: &str, body: &str) -> bool {
    if !which("notify-send") {
        return false;
    }
    if env::var("DISPLAY").unwrap_or_default().is_empty()
        && env::var("WAYLAND_DISPLAY").unwrap_or_default().is_empty()
    {
        return false;
    }
    match Command::new("notify-send")
        .args(["-a", "DeepAI Relay", title, body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

fn desktop_file_exists() -> bool {
    let roots = [
        home_dir().join(".local").join("share").join("applications"),
        PathBuf::from("/usr/share/applications"),
    ];
    roots
        .iter()
        .any(|root| root.join(format!("{DESKTOP_ID}.desktop")).exists())
}

fn launch_gui() -> String {
    let app_link = home_dir()
        .join(".deepai-code")
        .join("bin")
        .join("DeepAI-Code.AppImage");
    if app_link.exists() && is_executable(&app_link) {
        let mut command = Command::new(&app_link);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(child) = command.spawn() {
            std::mem::forget(child);
            return app_link.display().to_string();
        }
    }

    if which("gtk-launch") && desktop_file_exists() {
        let mut command = Command::new("gtk-launch");
        command
            .arg(DESKTOP_ID)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(child) = command.spawn() {
            std::mem::forget(child);
            return DESKTOP_ID.to_string();
        }
    }

    let applications = home_dir().join("Applications");
    let mut appimages: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(&applications) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                if name.starts_with(APPIMAGE_GLOB_PREFIX) && name.ends_with(APPIMAGE_GLOB_SUFFIX) {
                    appimages.push(path);
                }
            }
        }
    }
    appimages.sort();
    if let Some(path) = appimages.last() {
        let mut command = Command::new(path);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(child) = command.spawn() {
            std::mem::forget(child);
            return path.display().to_string();
        }
    }

    String::new()
}

fn resolve_prompt_input(stdin: bool, prompt: Option<String>) -> String {
    if stdin && prompt.is_some() {
        eprintln!("deepai-relay: cannot combine --stdin with prompt argument");
        std::process::exit(2);
    }
    let prompt = if stdin {
        let mut input = String::new();
        let _ = io::stdin().read_to_string(&mut input);
        input.trim().to_string()
    } else {
        prompt.unwrap_or_default().trim().to_string()
    };
    if prompt.is_empty() {
        eprintln!("deepai-relay: empty prompt");
        std::process::exit(2);
    }
    prompt
}

fn now_stamp() -> String {
    match Command::new("date").arg("+%Y%m%d-%H%M%S").output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

fn now_iso() -> String {
    match Command::new("date").arg("+%Y-%m-%dT%H:%M:%S%:z").output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

fn cmd_new(args: &NewArgs) -> i32 {
    let prompt = resolve_prompt_input(args.stdin, args.prompt.clone());
    if let Some(kind) = scan_for_secrets(&prompt) {
        eprintln!(
            "deepai-relay secret-guard: blocked prompt matching {kind} \
             (never send secrets to DeepAI free GUI)"
        );
        return 3;
    }

    let store = store_dir();
    if let Err(err) = fs::create_dir_all(&store) {
        eprintln!("deepai-relay: {err}");
        return 1;
    }
    let stamp = now_stamp();
    let path = store.join(format!("{}-{}.md", stamp, slug(&prompt, 40)));
    let model = args
        .model
        .clone()
        .unwrap_or_else(|| "(choose a free model in the GUI)".to_string());
    let copied_flag = if args.clipboard { "yes" } else { "no" };
    let created = now_iso();
    let content = format!(
        "# DeepAI relay {stamp}\n\n- model: {model}\n- copied: {copied_flag}\n- created: {created}\n\n## Prompt\n\n{prompt}\n",
    );
    if let Err(err) = fs::write(&path, content) {
        eprintln!("deepai-relay: {err}");
        return 1;
    }

    let trigger_text = build_trigger_prompt(&path);
    let to_copy = if args.copy_mode == Mode::Trigger {
        trigger_text.clone()
    } else {
        prompt.clone()
    };
    let copied = if args.clipboard {
        copy_to_clipboard(&to_copy)
    } else {
        String::new()
    };
    let opened = if args.open {
        launch_gui()
    } else {
        String::new()
    };
    if args.notify {
        send_notification(
            "DeepAI Relay Ready",
            &path.file_name().unwrap_or_default().to_string_lossy(),
        );
    }

    println!("{}", path.display());
    if args.copy_mode == Mode::Trigger {
        println!("trigger: {trigger_text}");
    }
    if args.clipboard {
        let fallback = if args.copy_mode == Mode::Trigger {
            "unavailable (copy manually)"
        } else {
            "unavailable (copy the prompt from the file)"
        };
        println!(
            "clipboard: {}",
            if copied.is_empty() { fallback } else { &copied }
        );
    }
    if args.open {
        let fallback = "unavailable (open DeepAI Code manually)";
        println!(
            "gui: {}",
            if opened.is_empty() { fallback } else { &opened }
        );
    }
    0
}

fn cmd_next(all: bool) -> i32 {
    let pending = pending_batches();
    if pending.is_empty() {
        eprintln!("deepai-relay: no pending batches");
        return 1;
    }
    if all {
        for path in pending {
            println!("{}", path.display());
        }
    } else {
        println!("{}", pending[pending.len() - 1].display());
    }
    0
}

fn cmd_trigger(batch: Option<String>, clipboard: bool, open: bool, notify: bool) -> i32 {
    let path = if let Some(target) = batch {
        resolve(&target)
    } else {
        let pending = pending_batches();
        if pending.is_empty() {
            eprintln!("deepai-relay: no pending batches");
            return 1;
        }
        pending[pending.len() - 1].clone()
    };

    let trigger_text = build_trigger_prompt(&path);
    println!("{trigger_text}");
    if clipboard {
        copy_to_clipboard(&trigger_text);
    }
    if open {
        launch_gui();
    }
    if notify {
        send_notification(
            "DeepAI Relay Trigger Ready",
            &path.file_name().unwrap_or_default().to_string_lossy(),
        );
    }
    0
}

fn cmd_save(batch: &str, response: &str) -> i32 {
    let path = resolve(batch);
    let response_text = if response == "-" {
        let mut input = String::new();
        if let Err(err) = io::stdin().read_to_string(&mut input) {
            eprintln!("deepai-relay: {err}");
            return 1;
        }
        input
    } else {
        match fs::read_to_string(expanduser(response)) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("deepai-relay: {err}");
                return 1;
            }
        }
    };
    let response_text = response_text.trim().to_string();
    if response_text.is_empty() {
        eprintln!("deepai-relay: empty response; nothing saved");
        return 2;
    }
    let mut handle = match fs::OpenOptions::new().append(true).open(&path) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("deepai-relay: {err}");
            return 1;
        }
    };
    if let Err(err) = write!(handle, "\n{RESPONSE_MARK}\n\n{response_text}\n") {
        eprintln!("deepai-relay: {err}");
        return 1;
    }
    println!("{}", path.display());
    0
}

fn cmd_list() -> i32 {
    for path in batches() {
        let text = read_text(&path);
        let status = if text.contains(RESPONSE_MARK) {
            "answered"
        } else {
            "pending"
        };
        let first = text
            .lines()
            .find(|line| line.starts_with("- model:"))
            .unwrap_or("");
        let model = first.strip_prefix("- model:").unwrap_or("").trim();
        println!(
            "{status}\t{}\t{model}",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
    }
    0
}

fn cmd_show(batch: &str) -> i32 {
    let path = resolve(batch);
    println!("{}", read_text(&path));
    0
}

// CLI parsing

#[derive(PartialEq)]
enum Mode {
    Trigger,
    Raw,
}

struct NewArgs {
    stdin: bool,
    prompt: Option<String>,
    model: Option<String>,
    copy_mode: Mode,
    clipboard: bool,
    open: bool,
    notify: bool,
}

enum Parsed {
    TopHelp,
    NewHelp,
    NextHelp,
    TriggerHelp,
    SaveHelp,
    ListHelp,
    ShowHelp,
    New(NewArgs),
    Next {
        all: bool,
    },
    Trigger {
        batch: Option<String>,
        clipboard: bool,
        open: bool,
        notify: bool,
    },
    Save {
        batch: String,
        response: String,
    },
    List,
    Show {
        batch: String,
    },
}

fn print_top_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs [-h] {new,next,trigger,save,list,show} ...

Relay prompts to DeepAI Code's free GUI models.

positional arguments:
  {new,next,trigger,save,list,show}
    new                 create a batch, copy trigger/prompt and open the GUI
    next                print pending batch path(s)
    trigger             emit and optionally copy a safe 1-line HITL trigger
    save                attach the GUI response to a batch
    list                list batches and their status
    show                print a batch

options:
  -h, --help            show this help message and exit
"#
    );
}

fn print_new_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL]
                           [--copy-mode {trigger,raw}] [--no-clipboard]
                           [--no-open] [--no-notify]
                           [prompt]

positional arguments:
  prompt

options:
  -h, --help            show this help message and exit
  --stdin               read prompt text from stdin
  --model MODEL         free model name to remember
  --copy-mode {trigger,raw}
                        what to copy to clipboard (default: trigger)
  --no-clipboard
  --no-open
  --no-notify
"#
    );
}

fn print_next_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs next [-h] [--all]

options:
  -h, --help  show this help message and exit
  --all       list all pending batches instead of latest
"#
    );
}

fn print_trigger_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs trigger [-h] [--no-clipboard] [--open] [--notify]
                               [batch]

positional arguments:
  batch           batch id prefix or path (default: latest pending)

options:
  -h, --help      show this help message and exit
  --no-clipboard
  --open          also launch DeepAI Code GUI
  --notify        also send desktop notification
"#
    );
}

fn print_save_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs save [-h] batch response

positional arguments:
  batch       batch id prefix or path
  response    response file, or - for stdin

options:
  -h, --help  show this help message and exit
"#
    );
}

fn print_list_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs list [-h]

options:
  -h, --help  show this help message and exit
"#
    );
}

fn print_show_help() {
    print!(
        "{}",
        r#"usage: deepai-relay.rs show [-h] batch

positional arguments:
  batch

options:
  -h, --help  show this help message and exit
"#
    );
}

fn parse_new(rest: &[String]) -> Result<Parsed, i32> {
    let mut stdin = false;
    let mut prompt: Option<String> = None;
    let mut model: Option<String> = None;
    let mut copy_mode = Mode::Trigger;
    let mut clipboard = true;
    let mut open = true;
    let mut notify = true;

    let mut i = 0;
    while i < rest.len() {
        let token = &rest[i];
        if token == "-h" || token == "--help" {
            return Ok(Parsed::NewHelp);
        } else if token == "--stdin" {
            stdin = true;
        } else if token == "--no-clipboard" {
            clipboard = false;
        } else if token == "--no-open" {
            open = false;
        } else if token == "--no-notify" {
            notify = false;
        } else if let Some(value) = token.strip_prefix("--model=") {
            model = Some(value.to_string());
        } else if token == "--model" {
            if i + 1 >= rest.len() {
                eprintln!("usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL] [--copy-mode {{trigger,raw}}] [--no-clipboard] [--no-open] [--no-notify] [prompt]");
                eprintln!("deepai-relay.rs: error: argument --model: expected one argument");
                return Err(2);
            }
            i += 1;
            model = Some(rest[i].clone());
        } else if let Some(value) = token.strip_prefix("--copy-mode=") {
            match value {
                "trigger" => copy_mode = Mode::Trigger,
                "raw" => copy_mode = Mode::Raw,
                _ => {
                    eprintln!("usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL] [--copy-mode {{trigger,raw}}] [--no-clipboard] [--no-open] [--no-notify] [prompt]");
                    eprintln!(
                        "deepai-relay.rs: error: argument --copy-mode: invalid choice: '{value}' (choose from trigger, raw)"
                    );
                    return Err(2);
                }
            }
        } else if token == "--copy-mode" {
            if i + 1 >= rest.len() {
                eprintln!("usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL] [--copy-mode {{trigger,raw}}] [--no-clipboard] [--no-open] [--no-notify] [prompt]");
                eprintln!("deepai-relay.rs: error: argument --copy-mode: expected one argument");
                return Err(2);
            }
            i += 1;
            match rest[i].as_str() {
                "trigger" => copy_mode = Mode::Trigger,
                "raw" => copy_mode = Mode::Raw,
                value => {
                    eprintln!("usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL] [--copy-mode {{trigger,raw}}] [--no-clipboard] [--no-open] [--no-notify] [prompt]");
                    eprintln!(
                        "deepai-relay.rs: error: argument --copy-mode: invalid choice: '{value}' (choose from trigger, raw)"
                    );
                    return Err(2);
                }
            }
        } else if token.starts_with('-') {
            eprintln!("usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL] [--copy-mode {{trigger,raw}}] [--no-clipboard] [--no-open] [--no-notify] [prompt]");
            eprintln!("deepai-relay.rs: error: unrecognized arguments: {token}");
            return Err(2);
        } else {
            if prompt.is_some() {
                eprintln!("usage: deepai-relay.rs new [-h] [--stdin] [--model MODEL] [--copy-mode {{trigger,raw}}] [--no-clipboard] [--no-open] [--no-notify] [prompt]");
                eprintln!("deepai-relay.rs: error: unrecognized arguments: {token}");
                return Err(2);
            }
            prompt = Some(token.clone());
        }
        i += 1;
    }

    Ok(Parsed::New(NewArgs {
        stdin,
        prompt,
        model,
        copy_mode,
        clipboard,
        open,
        notify,
    }))
}

fn parse_args() -> Result<Parsed, i32> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: deepai-relay.rs [-h] {{new,next,trigger,save,list,show}} ...");
        eprintln!("deepai-relay.rs: error: the following arguments are required: command");
        return Err(2);
    }
    if args[0] == "-h" || args[0] == "--help" {
        return Ok(Parsed::TopHelp);
    }
    match args[0].as_str() {
        "new" => parse_new(&args[1..]),
        "next" => {
            let mut all = false;
            for token in &args[1..] {
                if token == "-h" || token == "--help" {
                    return Ok(Parsed::NextHelp);
                } else if token == "--all" {
                    all = true;
                } else {
                    eprintln!("usage: deepai-relay.rs next [-h] [--all]");
                    eprintln!("deepai-relay.rs: error: unrecognized arguments: {token}");
                    return Err(2);
                }
            }
            Ok(Parsed::Next { all })
        }
        "trigger" => {
            let mut batch: Option<String> = None;
            let mut clipboard = true;
            let mut open = false;
            let mut notify = false;
            for token in &args[1..] {
                if token == "-h" || token == "--help" {
                    return Ok(Parsed::TriggerHelp);
                } else if token == "--no-clipboard" {
                    clipboard = false;
                } else if token == "--open" {
                    open = true;
                } else if token == "--notify" {
                    notify = true;
                } else if token.starts_with('-') {
                    eprintln!(
                        "usage: deepai-relay.rs trigger [-h] [--no-clipboard] [--open] [--notify] [batch]"
                    );
                    eprintln!("deepai-relay.rs: error: unrecognized arguments: {token}");
                    return Err(2);
                } else {
                    if batch.is_some() {
                        eprintln!(
                            "usage: deepai-relay.rs trigger [-h] [--no-clipboard] [--open] [--notify] [batch]"
                        );
                        eprintln!("deepai-relay.rs: error: unrecognized arguments: {token}");
                        return Err(2);
                    }
                    batch = Some(token.clone());
                }
            }
            Ok(Parsed::Trigger {
                batch,
                clipboard,
                open,
                notify,
            })
        }
        "save" => {
            if args[1..].iter().any(|t| t == "-h" || t == "--help") {
                return Ok(Parsed::SaveHelp);
            }
            if args.len() < 3 {
                eprintln!("usage: deepai-relay.rs save [-h] batch response");
                eprintln!(
                    "deepai-relay.rs: error: the following arguments are required: batch, response"
                );
                return Err(2);
            }
            if args.len() > 3 {
                eprintln!("usage: deepai-relay.rs save [-h] batch response");
                eprintln!(
                    "deepai-relay.rs: error: unrecognized arguments: {}",
                    args[3..].join(" ")
                );
                return Err(2);
            }
            Ok(Parsed::Save {
                batch: args[1].clone(),
                response: args[2].clone(),
            })
        }
        "list" => {
            if args[1..].iter().any(|t| t == "-h" || t == "--help") {
                return Ok(Parsed::ListHelp);
            }
            if args.len() > 1 {
                eprintln!("usage: deepai-relay.rs list [-h]");
                eprintln!(
                    "deepai-relay.rs: error: unrecognized arguments: {}",
                    args[1..].join(" ")
                );
                return Err(2);
            }
            Ok(Parsed::List)
        }
        "show" => {
            if args[1..].iter().any(|t| t == "-h" || t == "--help") {
                return Ok(Parsed::ShowHelp);
            }
            if args.len() < 2 {
                eprintln!("usage: deepai-relay.rs show [-h] batch");
                eprintln!("deepai-relay.rs: error: the following arguments are required: batch");
                return Err(2);
            }
            if args.len() > 2 {
                eprintln!("usage: deepai-relay.rs show [-h] batch");
                eprintln!(
                    "deepai-relay.rs: error: unrecognized arguments: {}",
                    args[2..].join(" ")
                );
                return Err(2);
            }
            Ok(Parsed::Show {
                batch: args[1].clone(),
            })
        }
        other => {
            eprintln!("usage: deepai-relay.rs [-h] {{new,next,trigger,save,list,show}} ...");
            eprintln!("deepai-relay.rs: error: invalid choice: '{other}' (choose from new, next, trigger, save, list, show)");
            Err(2)
        }
    }
}

fn main() {
    let parsed = match parse_args() {
        Ok(parsed) => parsed,
        Err(code) => std::process::exit(code),
    };

    let code = match parsed {
        Parsed::TopHelp => {
            print_top_help();
            0
        }
        Parsed::NewHelp => {
            print_new_help();
            0
        }
        Parsed::NextHelp => {
            print_next_help();
            0
        }
        Parsed::TriggerHelp => {
            print_trigger_help();
            0
        }
        Parsed::SaveHelp => {
            print_save_help();
            0
        }
        Parsed::ListHelp => {
            print_list_help();
            0
        }
        Parsed::ShowHelp => {
            print_show_help();
            0
        }
        Parsed::New(args) => cmd_new(&args),
        Parsed::Next { all } => cmd_next(all),
        Parsed::Trigger {
            batch,
            clipboard,
            open,
            notify,
        } => cmd_trigger(batch, clipboard, open, notify),
        Parsed::Save { batch, response } => cmd_save(&batch, &response),
        Parsed::List => cmd_list(),
        Parsed::Show { batch } => cmd_show(&batch),
    };

    std::process::exit(code);
}
