#!/usr/bin/env rust-script
//! Worker dispatcher across OpenCode models and DeepSeek Harness (`dsh`).
//!
//! Defaults to `--profile auto` with deterministic task routing, a 3-attempt
//! fallback chain, stdin prompt transport, pre-flight secret screening, and
//! log spilling to `$HOME/.local/share/worker-dispatch/logs/`.
//!
//! ```cargo
//! [package]
//! edition = "2024"
//! ```

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_TIMEOUT_SECS: u64 = 180;
const DEFAULT_MAX_LINES: usize = 80;
const DEFAULT_MAX_ATTEMPTS: usize = 3;
const HARD_MAX_ATTEMPTS: usize = 3;
const MIN_REMAINING_SECS: u64 = 5;
const AUTO_LONG_THRESHOLD_BYTES: usize = 100_000;
const AUTO_KEYWORD_PREFIX_BYTES: usize = 2_000;
const POLL_INTERVAL_MS: u64 = 50;
const AUTO_RR_LOCK_MAX_RETRIES: usize = 50;
const AUTO_RR_LOCK_RETRY_MS: u64 = 10;
const AUTO_RR_STALE_LOCK_SECS: u64 = 10;

const OPENCODE_EXPLORE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
const OPENCODE_FAST_MODEL: &str = "nvidia/z-ai/glm-5.3-flash";
const OPENCODE_LONG_MODEL: &str = "amd/deepseek-v4.1-flash";
const OPENCODE_REVIEW_MODEL: &str = "nvidia/moonshotai/kimi-k3.1-pro";
const OPENCODE_LOGFARE_MODEL: &str = "logfare/auto";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Auto,
    Explore,
    Fast,
    Long,
    Review,
    Summarize,
    Logfare,
    Dsh,
    DshFree,
    GeminiApi,
    GeminiPro,
    ColabLlm,
}

impl Profile {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "auto" => Ok(Self::Auto),
            "explore" => Ok(Self::Explore),
            "fast" => Ok(Self::Fast),
            "long" => Ok(Self::Long),
            "review" => Ok(Self::Review),
            "summarize" => Ok(Self::Summarize),
            "logfare" => Ok(Self::Logfare),
            "dsh" => Ok(Self::Dsh),
            "dsh-free" => Ok(Self::DshFree),
            "gemini-api" => Ok(Self::GeminiApi),
            "gemini-pro" => Ok(Self::GeminiPro),
            "colab-llm" => Ok(Self::ColabLlm),
            other => Err(format!(
                "unknown profile `{other}` (expected: auto, explore, fast, long, review, summarize, logfare, dsh, dsh-free, gemini-api, gemini-pro, colab-llm)"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Explore => "explore",
            Self::Fast => "fast",
            Self::Long => "long",
            Self::Review => "review",
            Self::Summarize => "summarize",
            Self::Logfare => "logfare",
            Self::Dsh => "dsh",
            Self::DshFree => "dsh-free",
            Self::GeminiApi => "gemini-api",
            Self::GeminiPro => "gemini-pro",
            Self::ColabLlm => "colab-llm",
        }
    }

    fn allows_dsh_patch(self) -> bool {
        matches!(self, Self::Dsh | Self::DshFree)
    }

    fn allows_gemini_model(self) -> bool {
        matches!(self, Self::GeminiApi | Self::GeminiPro)
    }

    fn allows_colab_model(self) -> bool {
        matches!(self, Self::ColabLlm)
    }

    fn default_fallback(self) -> bool {
        !matches!(self, Self::Dsh)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TargetKind {
    OpencodeModel(&'static str),
    Dsh { patch: Option<String> },
    GeminiApi { model: Option<String> },
    ColabLlm { model: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AttemptTarget {
    label: &'static str,
    kind: TargetKind,
    default_cap_secs: u64,
}

impl AttemptTarget {
    fn explore() -> Self {
        Self {
            label: "explore",
            kind: TargetKind::OpencodeModel(OPENCODE_EXPLORE_MODEL),
            default_cap_secs: 60,
        }
    }

    fn fast() -> Self {
        Self {
            label: "fast",
            kind: TargetKind::OpencodeModel(OPENCODE_FAST_MODEL),
            default_cap_secs: 60,
        }
    }

    fn long() -> Self {
        Self {
            label: "long",
            kind: TargetKind::OpencodeModel(OPENCODE_LONG_MODEL),
            default_cap_secs: 90,
        }
    }

    fn review() -> Self {
        Self {
            label: "review",
            kind: TargetKind::OpencodeModel(OPENCODE_REVIEW_MODEL),
            default_cap_secs: 75,
        }
    }

    fn logfare() -> Self {
        Self {
            label: "logfare",
            kind: TargetKind::OpencodeModel(OPENCODE_LOGFARE_MODEL),
            default_cap_secs: 60,
        }
    }

    fn dsh(label: &'static str, patch: Option<String>) -> Self {
        Self {
            label,
            kind: TargetKind::Dsh { patch },
            default_cap_secs: 90,
        }
    }

    fn dsh_auto_free(label: &'static str, patch: &'static str) -> Self {
        Self {
            label,
            kind: TargetKind::Dsh {
                patch: Some(patch.to_string()),
            },
            default_cap_secs: 60,
        }
    }

    fn gemini_api(label: &'static str, model: Option<String>) -> Self {
        Self {
            label,
            kind: TargetKind::GeminiApi { model },
            default_cap_secs: 60,
        }
    }

    fn colab_llm(label: &'static str, model: Option<String>) -> Self {
        Self {
            label,
            kind: TargetKind::ColabLlm { model },
            default_cap_secs: 90,
        }
    }
}

#[derive(Debug)]
struct Config {
    profile: Profile,
    cwd: Option<PathBuf>,
    timeout_secs: u64,
    max_lines: usize,
    read_stdin: bool,
    dry_run: bool,
    show_help: bool,
    fallback_override: Option<bool>,
    max_attempts: usize,
    attempt_timeout_secs: Option<u64>,
    inline_only: bool,
    dsh_patch: Option<String>,
    dsh_auto_override: Option<bool>,
    allow_gemini_fallback: bool,
    gemini_model: Option<String>,
    colab_model: Option<String>,
    archived: bool,
    verbose: bool,
    prompt_parts: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            profile: Profile::Auto,
            cwd: None,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_lines: DEFAULT_MAX_LINES,
            read_stdin: false,
            dry_run: false,
            show_help: false,
            fallback_override: None,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            attempt_timeout_secs: None,
            inline_only: false,
            dsh_patch: None,
            dsh_auto_override: None,
            allow_gemini_fallback: false,
            gemini_model: None,
            colab_model: None,
            archived: true,
            verbose: false,
            prompt_parts: Vec::new(),
        }
    }
}

struct ChildInvocation {
    program: PathBuf,
    args: Vec<String>,
    work_dir: PathBuf,
    extra_env: Vec<(String, String)>,
}

struct ChildOutcome {
    status: Option<ExitStatus>,
    timed_out: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

enum ChildError {
    Fatal(String),
    Retryable(String),
}

enum PromptInput {
    Text(String),
    DryRunStdinPlaceholder,
    DryRunNone,
}

impl PromptInput {
    fn text_for_routing_and_scan(&self) -> &str {
        match self {
            Self::Text(s) => s,
            Self::DryRunStdinPlaceholder | Self::DryRunNone => "",
        }
    }

    fn bytes_for_execution(&self) -> &[u8] {
        match self {
            Self::Text(s) => s.as_bytes(),
            Self::DryRunStdinPlaceholder | Self::DryRunNone => &[],
        }
    }
}

struct DispatchError {
    exit_code: i32,
    message: String,
    already_printed: bool,
}

impl DispatchError {
    fn usage(msg: impl Into<String>) -> Self {
        Self {
            exit_code: 2,
            message: msg.into(),
            already_printed: false,
        }
    }

    fn runtime(msg: impl Into<String>) -> Self {
        Self {
            exit_code: 1,
            message: msg.into(),
            already_printed: false,
        }
    }

    fn secret_blocked(kind: &str) -> Self {
        Self {
            exit_code: 3,
            message: format!(
                "worker-dispatch secret-guard: blocked prompt matching {kind} (never send secrets to external workers)"
            ),
            already_printed: false,
        }
    }
}

fn print_help() {
    println!(
        "\
worker-dispatch - Dispatch one-shot worker tasks to OpenCode or dsh

USAGE:
  worker-dispatch [OPTIONS] [--] <prompt...>
  worker-dispatch [OPTIONS] --stdin

OPTIONS:
  --profile <name>         Worker profile (default: auto)
                             auto       : route by prompt/flags (explore load-balances opencode + dsh-free; up to 3 fallbacks)
                                          Colab の GPU セッションが起動済みなら最後の受け皿に colab-llm を追加
                             explore    : {OPENCODE_EXPLORE_MODEL} (-> fast -> long|gemini-api)
                             fast       : {OPENCODE_FAST_MODEL} (-> explore -> long|gemini-api)
                             long       : {OPENCODE_LONG_MODEL} (-> explore -> fast|gemini-api)
                             review     : {OPENCODE_REVIEW_MODEL} (-> fast -> explore|gemini-api)
                             summarize  : inline-only text summary (explore -> fast -> logfare)
                             logfare    : {OPENCODE_LOGFARE_MODEL} (-> explore -> fast)
                             dsh        : $HOME/.config/opencode/scripts/dsh-task.rs (no auto fallback)
                             dsh-free   : dsh-task.rs free chain (subq -> iceman -> nvidia)
                             gemini-api : Tier 1 Gemini API (-> explore -> fast)
                             gemini-pro : Gemini 4 Hydrogen -> Neon -> 3.6 Flash via API
                             colab-llm  : Colab GPU local Ollama tunnel (-> explore -> fast)
  --cwd <dir>              Working directory for child (also sets DSH_CWD for dsh)
  --timeout <sec>          Overall wall-clock timeout in seconds (default: {DEFAULT_TIMEOUT_SECS})
  --attempt-timeout <sec>  Max seconds per single attempt (positive integer)
  --max-attempts <1..=3>   Max fallback attempts (default: {DEFAULT_MAX_ATTEMPTS}, max: {HARD_MAX_ATTEMPTS})
  --fallback               Enable fallback chain
  --no-fallback            Disable fallback (run primary attempt only)
  --allow-gemini-fallback  Use Tier 1 gemini-api as 3rd fallback (or WORKER_DISPATCH_GEMINI_FALLBACK=1)
  --inline-only            Declare prompt has inline text only (allows summarize/logfare in auto)
  --dsh-auto               Enable opencode + dsh-free load balancing in auto explore (default)
  --no-dsh-auto            Disable dsh-free load balancing in auto explore (or WORKER_DISPATCH_AUTO_DSH=0)
  --dsh-patch <name|path>  Pass DSH_PATCH to dsh-task.rs (only with --profile dsh|dsh-free)
  --gemini-model <name>    Override Gemini API model (only with --profile gemini-api|gemini-pro)
  --colab-model <name>     Override Colab Ollama model (only with --profile colab-llm)
  --no-archived            Do not pass --archived to `opencode run`
  --max-lines <N>          Max combined output lines before spilling to log (default: {DEFAULT_MAX_LINES})
  --stdin                  Read prompt text from stdin
  --dry-run                Print resolved route, chain, and command then exit 0
  -v, --verbose            Print routing decision and per-attempt diagnostics to stderr
  -h, --help               Show this help message"
    );
}

fn next_flag_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut impl Iterator<Item = String>,
) -> Result<String, String> {
    if let Some(val) = inline {
        if val.is_empty() {
            return Err(format!("{flag} requires a non-empty value"));
        }
        return Ok(val.to_string());
    }
    let val = iter
        .next()
        .ok_or_else(|| format!("{flag} requires a value"))?;
    if val.is_empty() {
        return Err(format!("{flag} requires a non-empty value"));
    }
    Ok(val)
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (arg, None),
    }
}

fn parse_args<I>(args: I) -> Result<Config, String>
where
    I: IntoIterator<Item = String>,
{
    let mut cfg = Config::default();
    let mut iter = args.into_iter();
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if positional_only {
            cfg.prompt_parts.push(arg);
            continue;
        }
        if arg == "--" {
            positional_only = true;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            cfg.show_help = true;
            return Ok(cfg);
        }
        if arg == "--stdin" {
            cfg.read_stdin = true;
            continue;
        }
        if arg == "--dry-run" {
            cfg.dry_run = true;
            continue;
        }
        if arg == "--fallback" {
            cfg.fallback_override = Some(true);
            continue;
        }
        if arg == "--no-fallback" {
            cfg.fallback_override = Some(false);
            continue;
        }
        if arg == "--inline-only" {
            cfg.inline_only = true;
            continue;
        }
        if arg == "--dsh-auto" {
            cfg.dsh_auto_override = Some(true);
            continue;
        }
        if arg == "--no-dsh-auto" {
            cfg.dsh_auto_override = Some(false);
            continue;
        }
        if arg == "--allow-gemini-fallback" {
            cfg.allow_gemini_fallback = true;
            continue;
        }
        if arg == "--no-archived" {
            cfg.archived = false;
            continue;
        }
        if arg == "-v" || arg == "--verbose" {
            cfg.verbose = true;
            continue;
        }

        let (flag, inline) = split_flag(&arg);
        match flag {
            "--profile" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                cfg.profile = Profile::parse(&val)?;
            }
            "--cwd" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                cfg.cwd = Some(PathBuf::from(val));
            }
            "--timeout" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                let secs: u64 = val.parse().map_err(|_| {
                    format!("invalid --timeout `{val}` (expected positive integer)")
                })?;
                if secs == 0 {
                    return Err("--timeout must be greater than 0".to_string());
                }
                cfg.timeout_secs = secs;
            }
            "--attempt-timeout" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                let secs: u64 = val.parse().map_err(|_| {
                    format!("invalid --attempt-timeout `{val}` (expected positive integer)")
                })?;
                if secs == 0 {
                    return Err("--attempt-timeout must be greater than 0".to_string());
                }
                cfg.attempt_timeout_secs = Some(secs);
            }
            "--max-attempts" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                let n: usize = val.parse().map_err(|_| {
                    format!(
                        "invalid --max-attempts `{val}` (expected integer 1..={HARD_MAX_ATTEMPTS})"
                    )
                })?;
                if !(1..=HARD_MAX_ATTEMPTS).contains(&n) {
                    return Err(format!(
                        "--max-attempts must be between 1 and {HARD_MAX_ATTEMPTS} (got {n})"
                    ));
                }
                cfg.max_attempts = n;
            }
            "--max-lines" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                let max: usize = val.parse().map_err(|_| {
                    format!("invalid --max-lines `{val}` (expected non-negative integer)")
                })?;
                cfg.max_lines = max;
            }
            "--dsh-patch" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                cfg.dsh_patch = Some(val);
            }
            "--gemini-model" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                cfg.gemini_model = Some(val);
            }
            "--colab-model" => {
                let val = next_flag_value(flag, inline, &mut iter)?;
                cfg.colab_model = Some(val);
            }
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option `{arg}` (try --help)"));
            }
            _ => {
                cfg.prompt_parts.push(arg);
            }
        }
    }

    if cfg.dsh_patch.is_some() && !cfg.profile.allows_dsh_patch() {
        return Err(format!(
            "--dsh-patch is only supported with --profile dsh or dsh-free (got `{}`)",
            cfg.profile.as_str()
        ));
    }
    if cfg.gemini_model.is_some() && !cfg.profile.allows_gemini_model() {
        return Err(format!(
            "--gemini-model is only supported with --profile gemini-api or gemini-pro (got `{}`)",
            cfg.profile.as_str()
        ));
    }
    if cfg.colab_model.is_some() && !cfg.profile.allows_colab_model() {
        return Err(format!(
            "--colab-model is only supported with --profile colab-llm (got `{}`)",
            cfg.profile.as_str()
        ));
    }

    Ok(cfg)
}

fn home_dir() -> Result<PathBuf, String> {
    let raw = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    Ok(PathBuf::from(raw))
}

fn resolve_prompt(cfg: &Config) -> Result<PromptInput, String> {
    if cfg.read_stdin && !cfg.prompt_parts.is_empty() {
        return Err("cannot combine --stdin with positional prompt arguments".to_string());
    }
    if cfg.read_stdin {
        if cfg.dry_run {
            return Ok(PromptInput::DryRunStdinPlaceholder);
        }
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        if buf.trim().is_empty() {
            return Err("empty prompt received from stdin".to_string());
        }
        return Ok(PromptInput::Text(buf));
    }
    if !cfg.prompt_parts.is_empty() {
        let joined = cfg.prompt_parts.join(" ");
        if joined.trim().is_empty() {
            return Err("prompt cannot be whitespace only".to_string());
        }
        return Ok(PromptInput::Text(joined));
    }
    if cfg.dry_run {
        return Ok(PromptInput::DryRunNone);
    }
    Err("missing prompt (pass prompt arguments or --stdin; try --help)".to_string())
}

fn prefix_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn has_ascii_prefix_keyword(haystack_lower: &str, kw: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let mut offset = 0;
    while let Some(rel) = haystack_lower[offset..].find(kw) {
        let idx = offset + rel;
        let boundary_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if boundary_ok {
            return true;
        }
        offset = idx + kw.len();
    }
    false
}

fn resolve_auto_route(prompt: &str, inline_only: bool) -> (Profile, &'static str) {
    if inline_only {
        return (Profile::Summarize, "inline-only text summary/transform");
    }
    if prompt.len() >= AUTO_LONG_THRESHOLD_BYTES {
        return (Profile::Long, "prompt >= 100KB (long context)");
    }

    let head = prefix_utf8(prompt, AUTO_KEYWORD_PREFIX_BYTES);
    let head_lower = head.to_ascii_lowercase();
    let ascii_keywords = ["review", "audit", "security", "vulnerability", "regression"];
    let jp_keywords = ["レビュー", "監査", "脆弱性", "セキュリティ", "回帰", "精査"];
    if ascii_keywords
        .iter()
        .any(|kw| has_ascii_prefix_keyword(&head_lower, kw))
        || jp_keywords.iter().any(|kw| head.contains(kw))
    {
        return (Profile::Review, "review/audit keyword in prompt");
    }

    (Profile::Explore, "default free exploration")
}

fn build_chain_for_profile(
    profile: Profile,
    dsh_patch: Option<&str>,
    gemini_model: Option<&str>,
    colab_model: Option<&str>,
    allow_gemini_fallback: bool,
) -> Vec<AttemptTarget> {
    let tail_or_gemini = |fallback_target: AttemptTarget| {
        if allow_gemini_fallback {
            AttemptTarget::gemini_api("gemini-api", None)
        } else {
            fallback_target
        }
    };

    match profile {
        Profile::Auto | Profile::Explore => vec![
            AttemptTarget::explore(),
            AttemptTarget::fast(),
            tail_or_gemini(AttemptTarget::long()),
        ],
        Profile::Fast => vec![
            AttemptTarget::fast(),
            AttemptTarget::explore(),
            tail_or_gemini(AttemptTarget::long()),
        ],
        Profile::Long => vec![
            AttemptTarget::long(),
            AttemptTarget::explore(),
            tail_or_gemini(AttemptTarget::fast()),
        ],
        Profile::Review => vec![
            AttemptTarget::review(),
            AttemptTarget::fast(),
            tail_or_gemini(AttemptTarget::explore()),
        ],
        Profile::Summarize => vec![
            AttemptTarget::explore(),
            AttemptTarget::fast(),
            AttemptTarget::logfare(),
        ],
        Profile::Logfare => vec![
            AttemptTarget::logfare(),
            AttemptTarget::explore(),
            AttemptTarget::fast(),
        ],
        Profile::Dsh => vec![AttemptTarget::dsh(
            "dsh",
            dsh_patch.map(ToString::to_string),
        )],
        Profile::DshFree => {
            if let Some(patch) = dsh_patch {
                vec![AttemptTarget::dsh(
                    "dsh-free:custom",
                    Some(patch.to_string()),
                )]
            } else {
                vec![
                    AttemptTarget::dsh("dsh-free:subq", Some("subq".to_string())),
                    AttemptTarget::dsh("dsh-free:iceman", Some("iceman".to_string())),
                    AttemptTarget::dsh("dsh-free:nvidia", Some("nvidia".to_string())),
                ]
            }
        }
        Profile::GeminiApi => vec![
            AttemptTarget::gemini_api("gemini-api", gemini_model.map(ToString::to_string)),
            AttemptTarget::explore(),
            AttemptTarget::fast(),
        ],
        Profile::GeminiPro => vec![
            AttemptTarget::gemini_api(
                "gemini-pro:hydrogen",
                Some(gemini_model.unwrap_or("gemini-4-hydrogen").to_string()),
            ),
            AttemptTarget::gemini_api("gemini-pro:neon", Some("gemini-4-neon".to_string())),
            AttemptTarget::gemini_api("gemini-pro:3.6-flash", Some("gemini-3.6-flash".to_string())),
        ],
        Profile::ColabLlm => vec![
            AttemptTarget::colab_llm("colab-llm", colab_model.map(ToString::to_string)),
            AttemptTarget::explore(),
            AttemptTarget::fast(),
        ],
    }
}

fn build_auto_explore_chain(
    slot: u64,
    allow_dsh_auto: bool,
    allow_gemini_fallback: bool,
) -> (&'static str, Vec<AttemptTarget>) {
    let tail_or_gemini = |fallback_target: AttemptTarget| {
        if allow_gemini_fallback {
            AttemptTarget::gemini_api("gemini-api", None)
        } else {
            fallback_target
        }
    };

    if !allow_dsh_auto {
        return (
            "default free exploration",
            vec![
                AttemptTarget::explore(),
                AttemptTarget::fast(),
                tail_or_gemini(AttemptTarget::long()),
            ],
        );
    }

    match slot % 4 {
        0 => (
            "auto load-balance 1/4 (opencode explore)",
            vec![
                AttemptTarget::explore(),
                AttemptTarget::dsh_auto_free("dsh-free:subq", "subq"),
                tail_or_gemini(AttemptTarget::fast()),
            ],
        ),
        1 => (
            "auto load-balance 2/4 (dsh-free subq)",
            vec![
                AttemptTarget::dsh_auto_free("dsh-free:subq", "subq"),
                AttemptTarget::explore(),
                tail_or_gemini(AttemptTarget::fast()),
            ],
        ),
        2 => (
            "auto load-balance 3/4 (opencode fast)",
            vec![
                AttemptTarget::fast(),
                AttemptTarget::explore(),
                tail_or_gemini(AttemptTarget::dsh_auto_free("dsh-free:iceman", "iceman")),
            ],
        ),
        _ => (
            "auto load-balance 4/4 (dsh-free iceman)",
            vec![
                AttemptTarget::dsh_auto_free("dsh-free:iceman", "iceman"),
                AttemptTarget::explore(),
                tail_or_gemini(AttemptTarget::fast()),
            ],
        ),
    }
}

fn env_truthy(name: &str) -> bool {
    env::var(name).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

fn env_falsy(name: &str) -> bool {
    env::var(name).is_ok_and(|v| matches!(v.trim(), "0" | "false" | "FALSE" | "no" | "NO"))
}

fn dsh_task_script_exists() -> bool {
    home_dir()
        .map(|h| h.join(".config/opencode/scripts/dsh-task.rs").is_file())
        .unwrap_or(false)
}

fn resolve_state_dir() -> Result<PathBuf, String> {
    if let Some(raw) = env::var_os("WORKER_DISPATCH_STATE_DIR")
        && !raw.is_empty()
    {
        return Ok(PathBuf::from(raw));
    }
    Ok(home_dir()?.join(".local/share/worker-dispatch"))
}

struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn fallback_slot_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos() as u64;
    (std::process::id() as u64) ^ nanos
}

fn peek_auto_rr_slot(state_dir: &Path) -> u64 {
    fs::read_to_string(state_dir.join("auto-rr.counter"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn next_auto_rr_slot(state_dir: &Path) -> u64 {
    if fs::create_dir_all(state_dir).is_err() {
        return fallback_slot_seed();
    }

    let lock_path = state_dir.join("auto-rr.lock");
    let mut lock_guard = None;
    for _ in 0..AUTO_RR_LOCK_MAX_RETRIES {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(_) => {
                lock_guard = Some(LockGuard(lock_path.clone()));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let is_stale = fs::metadata(&lock_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
                    .is_some_and(|age| age >= Duration::from_secs(AUTO_RR_STALE_LOCK_SECS));
                if is_stale {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                thread::sleep(Duration::from_millis(AUTO_RR_LOCK_RETRY_MS));
            }
            Err(_) => return fallback_slot_seed(),
        }
    }

    let Some(_guard) = lock_guard else {
        return fallback_slot_seed();
    };

    let cur = peek_auto_rr_slot(state_dir);
    let next = cur.wrapping_add(1);
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = state_dir.join(format!("auto-rr.counter.tmp.{}.{seq}", std::process::id()));
    let counter_path = state_dir.join("auto-rr.counter");

    if let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
    {
        if file.write_all(format!("{next}\n").as_bytes()).is_ok() && file.flush().is_ok() {
            drop(file);
            if fs::rename(&tmp_path, &counter_path).is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
        } else {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
        }
    }

    cur
}

fn resolve_execution_plan(
    cfg: &Config,
    prompt_for_routing: &str,
    allow_dsh_auto: bool,
    auto_slot: Option<u64>,
) -> (Profile, &'static str, bool, Vec<AttemptTarget>) {
    let (routed_profile, auto_reason) = match cfg.profile {
        Profile::Auto => resolve_auto_route(prompt_for_routing, cfg.inline_only),
        other => (other, "explicit --profile"),
    };

    let fallback_enabled = cfg
        .fallback_override
        .unwrap_or_else(|| routed_profile.default_fallback());
    let limit = if fallback_enabled {
        cfg.max_attempts.min(HARD_MAX_ATTEMPTS)
    } else {
        1
    };

    let (route_reason, mut chain) =
        if cfg.profile == Profile::Auto && routed_profile == Profile::Explore {
            build_auto_explore_chain(
                auto_slot.unwrap_or(0),
                allow_dsh_auto,
                cfg.allow_gemini_fallback,
            )
        } else {
            (
                auto_reason,
                build_chain_for_profile(
                    routed_profile,
                    cfg.dsh_patch.as_deref(),
                    cfg.gemini_model.as_deref(),
                    cfg.colab_model.as_deref(),
                    cfg.allow_gemini_fallback,
                ),
            )
        };
    chain.truncate(limit);

    // Colab の GPU セッションが起動済みのときだけ、auto の最後の受け皿として
    // 追加する（VM の自動起動はしない。起動していなければ何も変わらない）。
    if cfg.profile == Profile::Auto
        && fallback_enabled
        && limit >= HARD_MAX_ATTEMPTS
        && colab_endpoint_healthy()
        && !chain
            .iter()
            .any(|t| matches!(t.kind, TargetKind::ColabLlm { .. }))
    {
        chain.push(AttemptTarget::colab_llm("colab-llm:auto", None));
    }

    (routed_profile, route_reason, fallback_enabled, chain)
}

/// Colab のローカルエンドポイント（colab-llm ブリッジ）へ短時間で接続確認する。
///
/// HTTP ではなく TCP 接続のみを見る軽量プローブ。実際の疎通・モデル確認は
/// colab-llm 側の試行が行い、失敗すれば次の受け皿へ進む。
fn colab_endpoint_healthy() -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 11435));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// colab-llm プロファイルでは、GPU セッションが未起動なら先に冪等起動を試みる。
///
/// Colab VM の起動は数分かかり attempt のタイムアウトには収まらないため、
/// 試行ループの外で 1 回だけ実行する。起動に失敗しても chat の試行と
/// 既存のフォールバックはそのまま続く。
fn ensure_colab_session(cfg: &Config) {
    if colab_endpoint_healthy() {
        return;
    }
    let Ok(home) = home_dir() else {
        return;
    };
    let script = home.join(".config/opencode/scripts/colab-llm.rs");
    if !script.is_file() {
        return;
    }
    let timeout_secs = env::var("COLAB_ENSURE_TIMEOUT").unwrap_or_else(|_| "900".to_string());
    if cfg.verbose {
        eprintln!(
            "[worker-dispatch] colab endpoint down; running ensure (timeout {timeout_secs}s)"
        );
    }
    let mut cmd = Command::new("timeout");
    cmd.arg(&timeout_secs).arg(&script).arg("ensure");
    if let Some(model) = &cfg.colab_model {
        cmd.args(["--model", model]);
    }
    match cmd.status() {
        Ok(status) => {
            if cfg.verbose {
                eprintln!("[worker-dispatch] colab ensure exited: {status}");
            }
        }
        Err(err) => {
            if cfg.verbose {
                eprintln!("[worker-dispatch] colab ensure failed to run: {err}");
            }
        }
    }
}

fn is_token_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-')
}

fn count_matching_bytes(slice: &[u8], pred: impl Fn(u8) -> bool) -> usize {
    slice.iter().take_while(|&&b| pred(b)).count()
}

fn has_prefixed_secret(
    text: &str,
    prefix_a: &str,
    prefix_b: &str,
    min_body_len: usize,
    exact_body_len: Option<usize>,
    body_pred: impl Fn(u8) -> bool,
) -> bool {
    let bytes = text.as_bytes();
    let a = prefix_a.as_bytes();
    let b = prefix_b.as_bytes();
    let total_prefix_len = a.len() + b.len();
    if bytes.len() < total_prefix_len + min_body_len {
        return false;
    }

    let mut i = 0;
    while i + total_prefix_len <= bytes.len() {
        if is_token_boundary(bytes, i)
            && &bytes[i..i + a.len()] == a
            && &bytes[i + a.len()..i + total_prefix_len] == b
        {
            let rest = &bytes[i + total_prefix_len..];
            let body_len = count_matching_bytes(rest, &body_pred);
            if let Some(exact) = exact_body_len {
                let after = i + total_prefix_len + body_len;
                let end_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
                if body_len == exact && end_ok {
                    return true;
                }
            } else if body_len >= min_body_len {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_placeholder_secret_val(val: &str) -> bool {
    if val.len() < 8 {
        return true;
    }
    if val.starts_with('<') || val.starts_with('$') {
        return true;
    }
    let lower = val.to_ascii_lowercase();
    if lower.contains("your_")
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("changeme")
        || lower.contains("redacted")
        || lower.contains("dummy")
    {
        return true;
    }
    val.bytes().all(|b| b == b'x' || b == b'X' || b == b'*')
}

fn has_env_secret_assignment(text: &str) -> bool {
    let var_prefixes = [
        ("RADEON_", "API_KEY="),
        ("LOGFARE_", "API_KEY="),
        ("NVIDIA_", "API_KEY="),
        ("OPENCODE_", "CONSOLE_TOKEN="),
    ];
    let bytes = text.as_bytes();
    for (p1, p2) in var_prefixes {
        let p1b = p1.as_bytes();
        let p2b = p2.as_bytes();
        let plen = p1b.len() + p2b.len();
        let mut i = 0;
        while i + plen <= bytes.len() {
            let boundary_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
            if boundary_ok
                && &bytes[i..i + p1b.len()] == p1b
                && &bytes[i + p1b.len()..i + plen] == p2b
            {
                let rest = &text[i + plen..];
                let raw_tok = rest.split_whitespace().next().unwrap_or("");
                let trimmed = raw_tok.trim_matches(|c| c == '"' || c == '\'');
                if !is_placeholder_secret_val(trimmed) {
                    return true;
                }
            }
            i += 1;
        }
    }
    false
}

fn scan_for_secrets(prompt: &str) -> Option<&'static str> {
    if prompt.is_empty() {
        return None;
    }

    let is_tok = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let is_alnum_underscore = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let is_alnum_dash = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    let is_upper_alnum = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit();

    if prompt.contains("-----BEGIN ") && prompt.contains("PRIVATE KEY-----") {
        return Some("PEM private key");
    }
    if has_prefixed_secret(prompt, "sk-", "proj-", 20, None, is_tok)
        || has_prefixed_secret(prompt, "sk-", "ant-", 20, None, is_tok)
        || has_prefixed_secret(prompt, "s", "k-", 20, None, is_tok)
    {
        return Some("API secret key (sk-*)");
    }
    if has_prefixed_secret(prompt, "AI", "za", 30, None, is_tok) {
        return Some("Google API key");
    }
    if has_prefixed_secret(prompt, "gh", "p_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "gh", "o_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "gh", "u_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "gh", "s_", 20, None, is_alnum_underscore)
        || has_prefixed_secret(prompt, "github_", "pat_", 20, None, is_alnum_underscore)
    {
        return Some("GitHub token");
    }
    if has_prefixed_secret(prompt, "AK", "IA", 16, Some(16), is_upper_alnum) {
        return Some("AWS access key");
    }
    if has_prefixed_secret(prompt, "xox", "b-", 16, None, is_alnum_dash)
        || has_prefixed_secret(prompt, "xox", "p-", 16, None, is_alnum_dash)
        || has_prefixed_secret(prompt, "xap", "p-", 16, None, is_alnum_dash)
    {
        return Some("Slack token");
    }
    if has_prefixed_secret(prompt, "nv", "api-", 20, None, is_tok) {
        return Some("NVIDIA API key");
    }
    if has_env_secret_assignment(prompt) {
        return Some("provider key environment assignment");
    }

    None
}

fn resolve_work_dir(cfg: &Config) -> Result<PathBuf, String> {
    match cfg.cwd {
        Some(ref dir) => Ok(dir.clone()),
        None => env::current_dir().map_err(|e| format!("failed to resolve current dir: {e}")),
    }
}

fn build_invocation_for_target(
    cfg: &Config,
    target: &AttemptTarget,
    work_dir: &Path,
    attempt_timeout_secs: u64,
) -> Result<ChildInvocation, String> {
    let mut extra_env = Vec::new();
    let (program, args) = match &target.kind {
        TargetKind::OpencodeModel(model) => {
            let mut a = vec!["run".to_string()];
            if cfg.archived {
                a.push("--archived".to_string());
            }
            a.push("-m".to_string());
            a.push((*model).to_string());
            (PathBuf::from("opencode"), a)
        }
        TargetKind::Dsh { patch } => {
            let script = home_dir()?.join(".config/opencode/scripts/dsh-task.rs");
            if let Some(ref dir) = cfg.cwd {
                extra_env.push(("DSH_CWD".to_string(), dir.to_string_lossy().into_owned()));
            }
            if let Some(p) = patch {
                extra_env.push(("DSH_PATCH".to_string(), p.clone()));
            }
            if env::var_os("DSH_TIMEOUT").is_none() {
                extra_env.push(("DSH_TIMEOUT".to_string(), attempt_timeout_secs.to_string()));
            }
            (script, Vec::new())
        }
        TargetKind::GeminiApi { model } => {
            let script = home_dir()?.join(".config/opencode/scripts/gemini-proxy.rs");
            let mut a = vec![
                "run".to_string(),
                "--route".to_string(),
                "api".to_string(),
                "--stdin".to_string(),
                "--no-open".to_string(),
                "--no-clipboard".to_string(),
                "--timeout".to_string(),
                attempt_timeout_secs.to_string(),
            ];
            if let Some(m) = model {
                a.push("--model".to_string());
                a.push(m.clone());
            }
            (script, a)
        }
        TargetKind::ColabLlm { model } => {
            let script = home_dir()?.join(".config/opencode/scripts/colab-llm.rs");
            let mut a = vec![
                "chat".to_string(),
                "--stdin".to_string(),
                "--timeout".to_string(),
                attempt_timeout_secs.to_string(),
            ];
            if let Some(m) = model {
                a.push("--model".to_string());
                a.push(m.clone());
            }
            (script, a)
        }
    };

    Ok(ChildInvocation {
        program,
        args,
        work_dir: work_dir.to_path_buf(),
        extra_env,
    })
}

fn effective_attempt_budget(
    cfg: &Config,
    target: &AttemptTarget,
    remaining: Duration,
    is_last: bool,
) -> Duration {
    if let Some(override_secs) = cfg.attempt_timeout_secs {
        return remaining.min(Duration::from_secs(override_secs));
    }
    if is_last {
        return remaining;
    }
    remaining.min(Duration::from_secs(target.default_cap_secs))
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@+".contains(&b))
    {
        return s.to_string();
    }
    let escaped = s.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

fn print_dry_run(
    cfg: &Config,
    routed_profile: Profile,
    route_reason: &str,
    fallback_enabled: bool,
    chain: &[AttemptTarget],
    inv: &ChildInvocation,
) {
    println!("profile: {}", cfg.profile.as_str());
    println!("route: {} ({route_reason})", routed_profile.as_str());
    println!("cwd: {}", inv.work_dir.display());
    println!(
        "fallback: {} (max_attempts={})",
        if fallback_enabled {
            "enabled"
        } else {
            "disabled"
        },
        chain.len()
    );

    let total_budget = Duration::from_secs(cfg.timeout_secs);
    let chain_desc: Vec<String> = chain
        .iter()
        .enumerate()
        .map(|(idx, t)| {
            let is_last = idx + 1 == chain.len();
            let cap_secs = effective_attempt_budget(cfg, t, total_budget, is_last).as_secs();
            format!("{}:{} (cap={}s)", idx + 1, t.label, cap_secs)
        })
        .collect();
    println!("chain: {}", chain_desc.join(", "));

    for (k, v) in &inv.extra_env {
        println!("env: {k}={}", shell_quote(v));
    }
    let mut parts = Vec::with_capacity(1 + inv.args.len());
    parts.push(shell_quote(&inv.program.to_string_lossy()));
    for a in &inv.args {
        parts.push(shell_quote(a));
    }
    println!("cmd: {} [prompt via stdin]", parts.join(" "));
}

fn spawn_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut reader) = pipe {
            reader.read_to_end(&mut buf)?;
        }
        Ok(buf)
    })
}

fn spawn_writer(pipe: Option<ChildStdin>, data: Vec<u8>) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        if let Some(mut writer) = pipe {
            match writer.write_all(&data) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Err(e) => return Err(e),
            }
            match writer.flush() {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    })
}

fn run_child_with_timeout(
    inv: &ChildInvocation,
    timeout: Duration,
    stdin_bytes: &[u8],
) -> Result<ChildOutcome, ChildError> {
    if !inv.work_dir.is_dir() {
        return Err(ChildError::Fatal(format!(
            "working directory does not exist or is not a directory: {}",
            inv.work_dir.display()
        )));
    }

    let mut cmd = Command::new(&inv.program);
    cmd.args(&inv.args)
        .current_dir(&inv.work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &inv.extra_env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|e| {
        let msg = format!("failed to spawn {}: {e}", inv.program.display());
        if e.kind() == io::ErrorKind::NotFound {
            ChildError::Fatal(msg)
        } else {
            ChildError::Retryable(msg)
        }
    })?;

    let writer_handle = spawn_writer(child.stdin.take(), stdin_bytes.to_vec());
    let stdout_handle = spawn_reader(child.stdout.take());
    let stderr_handle = spawn_reader(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ChildError::Retryable(format!(
                    "failed waiting for child process: {e}"
                )));
            }
        }
    };

    let _ = writer_handle
        .join()
        .map_err(|_| ChildError::Retryable("stdin writer thread panicked".to_string()))?
        .map_err(|e| ChildError::Retryable(format!("failed writing child stdin: {e}")))?;

    let stdout = stdout_handle
        .join()
        .map_err(|_| ChildError::Retryable("stdout reader thread panicked".to_string()))?
        .map_err(|e| ChildError::Retryable(format!("failed reading child stdout: {e}")))?;

    let stderr = stderr_handle
        .join()
        .map_err(|_| ChildError::Retryable("stderr reader thread panicked".to_string()))?
        .map_err(|e| ChildError::Retryable(format!("failed reading child stderr: {e}")))?;

    Ok(ChildOutcome {
        status,
        timed_out,
        stdout,
        stderr,
    })
}

fn build_combined_output(stdout: &str, stderr: &str) -> String {
    if stderr.is_empty() {
        return stdout.to_string();
    }
    if stdout.is_empty() {
        return stderr.to_string();
    }
    let mut combined = String::with_capacity(stdout.len() + stderr.len() + 16);
    combined.push_str(stdout);
    if !combined.ends_with('\n') {
        combined.push('\n');
    }
    combined.push_str("[stderr]\n");
    combined.push_str(stderr);
    combined
}

fn open_unique_log_file(log_dir: &Path, unix_ts: u64) -> Result<(PathBuf, fs::File), String> {
    let primary = log_dir.join(format!("{unix_ts}.log"));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&primary)
    {
        Ok(file) => return Ok((primary, file)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("failed creating log {}: {e}", primary.display())),
    }

    let pid = std::process::id();
    for seq in 0u32..1000 {
        let candidate = if seq == 0 {
            log_dir.join(format!("{unix_ts}-{pid}.log"))
        } else {
            log_dir.join(format!("{unix_ts}-{pid}-{seq}.log"))
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed creating log {}: {e}", candidate.display())),
        }
    }
    Err(format!(
        "exhausted unique log filenames in {}",
        log_dir.display()
    ))
}

fn save_combined_log(combined: &str) -> Result<PathBuf, String> {
    let log_dir = home_dir()?.join(".local/share/worker-dispatch/logs");
    fs::create_dir_all(&log_dir)
        .map_err(|e| format!("failed creating log dir {}: {e}", log_dir.display()))?;

    let unix_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (path, mut file) = open_unique_log_file(&log_dir, unix_ts)?;
    file.write_all(combined.as_bytes())
        .map_err(|e| format!("failed writing log {}: {e}", path.display()))?;
    Ok(path)
}

fn print_excerpt(combined: &str, max_lines: usize, log_path: &Path) {
    let lines: Vec<&str> = combined.lines().collect();
    let total = lines.len();

    if max_lines == 0 {
        println!(
            "[worker-dispatch] omitted {total} lines (--max-lines=0); full log: {}",
            log_path.display()
        );
        return;
    }

    let content_budget = max_lines.saturating_sub(1);
    let head_count = (content_budget + 1) / 2;
    let tail_count = content_budget - head_count;
    let omitted = total.saturating_sub(head_count + tail_count);

    for line in lines.iter().take(head_count) {
        println!("{line}");
    }
    println!(
        "... [worker-dispatch: omitted {omitted} of {total} lines; full log: {}] ...",
        log_path.display()
    );
    if tail_count > 0 {
        let tail_start = total.saturating_sub(tail_count);
        for line in &lines[tail_start..] {
            println!("{line}");
        }
    }
}

fn emit_outcome(outcome: &ChildOutcome, max_lines: usize) -> Result<(), String> {
    let stdout_str = String::from_utf8_lossy(&outcome.stdout);
    let stderr_str = String::from_utf8_lossy(&outcome.stderr);
    let combined = build_combined_output(&stdout_str, &stderr_str);
    let total_lines = combined.lines().count();

    if total_lines > max_lines {
        let log_path = save_combined_log(&combined)?;
        print_excerpt(&combined, max_lines, &log_path);
        return Ok(());
    }

    if !stdout_str.is_empty() {
        print!("{stdout_str}");
        if !stdout_str.ends_with('\n') {
            println!();
        }
        let _ = io::stdout().flush();
    }
    if !stderr_str.is_empty() {
        eprint!("{stderr_str}");
        if !stderr_str.ends_with('\n') {
            eprintln!();
        }
        let _ = io::stderr().flush();
    }
    Ok(())
}

fn failure_reason(outcome: &ChildOutcome) -> String {
    if outcome.timed_out {
        return "timeout".to_string();
    }
    match outcome.status.and_then(|s| s.code()) {
        Some(0) => "empty-stdout".to_string(),
        Some(code) => format!("exit={code}"),
        None => "signal".to_string(),
    }
}

fn is_successful_outcome(outcome: &ChildOutcome) -> bool {
    !outcome.timed_out
        && outcome.status.is_some_and(|s| s.success())
        && !String::from_utf8_lossy(&outcome.stdout).trim().is_empty()
}

fn run_main() -> Result<i32, DispatchError> {
    let mut cfg = parse_args(env::args().skip(1)).map_err(DispatchError::usage)?;
    if cfg.show_help {
        print_help();
        return Ok(0);
    }
    if !cfg.allow_gemini_fallback && env_truthy("WORKER_DISPATCH_GEMINI_FALLBACK") {
        cfg.allow_gemini_fallback = true;
    }

    let prompt_input = resolve_prompt(&cfg).map_err(DispatchError::usage)?;
    let routing_text = prompt_input.text_for_routing_and_scan();

    if let Some(kind) = scan_for_secrets(routing_text) {
        return Err(DispatchError::secret_blocked(kind));
    }

    let dsh_auto_enabled = cfg
        .dsh_auto_override
        .unwrap_or_else(|| !env_falsy("WORKER_DISPATCH_AUTO_DSH"))
        && dsh_task_script_exists();

    let needs_auto_rr = dsh_auto_enabled
        && cfg.profile == Profile::Auto
        && matches!(
            resolve_auto_route(routing_text, cfg.inline_only).0,
            Profile::Explore
        );

    let auto_slot = if needs_auto_rr {
        match resolve_state_dir() {
            Ok(dir) => {
                if cfg.dry_run {
                    Some(peek_auto_rr_slot(&dir))
                } else {
                    Some(next_auto_rr_slot(&dir))
                }
            }
            Err(_) => Some(fallback_slot_seed()),
        }
    } else {
        None
    };

    let (routed_profile, route_reason, fallback_enabled, chain) =
        resolve_execution_plan(&cfg, routing_text, dsh_auto_enabled, auto_slot);
    let work_dir = resolve_work_dir(&cfg).map_err(DispatchError::runtime)?;

    if cfg.dry_run {
        let primary = &chain[0];
        let total_budget = Duration::from_secs(cfg.timeout_secs);
        let first_budget = effective_attempt_budget(&cfg, primary, total_budget, chain.len() == 1);
        let inv =
            build_invocation_for_target(&cfg, primary, &work_dir, first_budget.as_secs().max(1))
                .map_err(DispatchError::runtime)?;
        print_dry_run(
            &cfg,
            routed_profile,
            route_reason,
            fallback_enabled,
            &chain,
            &inv,
        );
        return Ok(0);
    }

    if cfg.profile == Profile::ColabLlm {
        ensure_colab_session(&cfg);
    }

    if cfg.verbose {
        let labels: Vec<&str> = chain.iter().map(|t| t.label).collect();
        eprintln!(
            "[worker-dispatch] route={} ({route_reason}), fallback={}, chain=[{}]",
            routed_profile.as_str(),
            fallback_enabled,
            labels.join(" -> ")
        );
    }

    let stdin_bytes = prompt_input.bytes_for_execution();
    let overall_start = Instant::now();
    let total_deadline = overall_start + Duration::from_secs(cfg.timeout_secs);

    let mut tried_labels: Vec<&'static str> = Vec::with_capacity(chain.len());
    let mut last_outcome: Option<ChildOutcome> = None;
    let mut last_err_msg: Option<String> = None;
    let mut stopped_on_budget = false;

    for (idx, target) in chain.iter().enumerate() {
        let remaining = total_deadline.saturating_duration_since(Instant::now());
        if remaining < Duration::from_secs(MIN_REMAINING_SECS) {
            stopped_on_budget = true;
            break;
        }

        let is_last = idx + 1 == chain.len();
        let budget = effective_attempt_budget(&cfg, target, remaining, is_last);
        let budget_secs = budget.as_secs().max(1);
        let inv = build_invocation_for_target(&cfg, target, &work_dir, budget_secs)
            .map_err(DispatchError::runtime)?;

        if cfg.verbose {
            eprintln!(
                "[worker-dispatch] attempt {}/{}: {} (budget={}s)",
                idx + 1,
                chain.len(),
                target.label,
                budget_secs
            );
        }

        let attempt_start = Instant::now();
        tried_labels.push(target.label);

        match run_child_with_timeout(&inv, budget, stdin_bytes) {
            Ok(outcome) => {
                if cfg.verbose {
                    eprintln!(
                        "[worker-dispatch] attempt {} finished in {:.2}s (status={}, timed_out={}, stdout_bytes={})",
                        target.label,
                        attempt_start.elapsed().as_secs_f64(),
                        outcome
                            .status
                            .and_then(|s| s.code())
                            .map_or_else(|| "none".to_string(), |c| c.to_string()),
                        outcome.timed_out,
                        outcome.stdout.len()
                    );
                }
                if is_successful_outcome(&outcome) {
                    emit_outcome(&outcome, cfg.max_lines).map_err(DispatchError::runtime)?;
                    return Ok(0);
                }

                let reason = failure_reason(&outcome);
                if let Some(next_target) = chain.get(idx + 1) {
                    eprintln!(
                        "[worker-dispatch] fallback: {} ({reason}) -> {}",
                        target.label, next_target.label
                    );
                }
                last_outcome = Some(outcome);
                last_err_msg = None;
            }
            Err(ChildError::Fatal(msg)) => {
                return Err(DispatchError::runtime(msg));
            }
            Err(ChildError::Retryable(msg)) => {
                if let Some(next_target) = chain.get(idx + 1) {
                    eprintln!(
                        "[worker-dispatch] fallback: {} (spawn/io error: {msg}) -> {}",
                        target.label, next_target.label
                    );
                }
                last_outcome = None;
                last_err_msg = Some(msg);
            }
        }
    }

    if let Some(ref outcome) = last_outcome {
        emit_outcome(outcome, cfg.max_lines).map_err(DispatchError::runtime)?;
    }

    eprintln!(
        "[worker-dispatch] all {} attempts failed (tried: {}); escalate to parent",
        tried_labels.len(),
        tried_labels.join(", ")
    );

    if stopped_on_budget || last_outcome.as_ref().is_some_and(|o| o.timed_out) {
        eprintln!(
            "worker-dispatch: timed out after {}s budget",
            cfg.timeout_secs
        );
        return Ok(124);
    }

    if let Some(msg) = last_err_msg {
        return Err(DispatchError {
            exit_code: 1,
            message: msg,
            already_printed: false,
        });
    }

    let code = last_outcome
        .and_then(|o| o.status)
        .and_then(|s| s.code())
        .filter(|&c| c != 0)
        .unwrap_or(1);
    Ok(code)
}

fn main() {
    match run_main() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            if !err.already_printed {
                if err.exit_code == 3 {
                    eprintln!("{}", err.message);
                } else {
                    eprintln!("worker-dispatch error: {}", err.message);
                }
            }
            std::process::exit(err.exit_code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_vec(args: &[&str]) -> Result<Config, String> {
        parse_args(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn auto_routes_prompt_categories() {
        assert_eq!(
            resolve_auto_route("Find all calls to worker-dispatch", false).0,
            Profile::Explore
        );
        assert_eq!(
            resolve_auto_route("Please review this pull request", false).0,
            Profile::Review
        );
        assert_eq!(
            resolve_auto_route("この変更をレビューして問題点を挙げて", false).0,
            Profile::Review
        );
        assert_eq!(
            resolve_auto_route("セキュリティ監査を実施して", false).0,
            Profile::Review
        );
        assert_eq!(
            resolve_auto_route("Summarize this text", true).0,
            Profile::Summarize
        );

        let huge = "a".repeat(AUTO_LONG_THRESHOLD_BYTES);
        assert_eq!(resolve_auto_route(&huge, false).0, Profile::Long);

        // A keyword after the 2000-byte head must not trigger review mode.
        let tail_review = format!(
            "{} please review later",
            "x".repeat(AUTO_KEYWORD_PREFIX_BYTES + 20)
        );
        assert_eq!(resolve_auto_route(&tail_review, false).0, Profile::Explore);

        // "preview" should not trigger "review".
        assert_eq!(
            resolve_auto_route("Show a preview of the layout", false).0,
            Profile::Explore
        );
    }

    #[test]
    fn prefix_utf8_handles_multibyte_boundaries_without_panic() {
        let jp = "あ".repeat(900); // 2700 bytes, 3 bytes per char
        let head = prefix_utf8(&jp, AUTO_KEYWORD_PREFIX_BYTES);
        assert!(head.len() <= AUTO_KEYWORD_PREFIX_BYTES);
        assert!(head.is_char_boundary(head.len()));
        assert_eq!(head.chars().count(), AUTO_KEYWORD_PREFIX_BYTES / 3);
    }

    #[test]
    fn policy_invariants_for_fallback_chains() {
        for p in [
            Profile::Auto,
            Profile::Explore,
            Profile::Fast,
            Profile::Long,
            Profile::Review,
        ] {
            let chain = build_chain_for_profile(p, None, None, None, false);
            assert!(chain.len() <= HARD_MAX_ATTEMPTS);
            for t in chain {
                match t.kind {
                    TargetKind::Dsh { .. } => panic!("dsh must never be in {p:?} chain"),
                    TargetKind::GeminiApi { .. } | TargetKind::ColabLlm { .. } => {
                        panic!("paid/colab target must not be in default free {p:?} chain");
                    }
                    TargetKind::OpencodeModel(m) => {
                        assert_ne!(
                            m, OPENCODE_LOGFARE_MODEL,
                            "logfare must not be in {p:?} chain"
                        );
                    }
                }
            }
        }

        let no_dsh_cfg = parse_vec(&["--no-dsh-auto", "list files"]).unwrap();
        let (_, no_dsh_reason, _, no_dsh_chain) =
            resolve_execution_plan(&no_dsh_cfg, "list files", false, Some(1));
        assert_eq!(no_dsh_reason, "default free exploration");
        for t in no_dsh_chain {
            if matches!(t.kind, TargetKind::Dsh { .. }) {
                panic!("dsh must not appear when allow_dsh_auto is false");
            }
        }

        let mut first_labels = Vec::new();
        for slot in 0u64..4 {
            let (_, chain) = build_auto_explore_chain(slot, true, false);
            assert!(chain.len() <= HARD_MAX_ATTEMPTS);
            first_labels.push(chain[0].label);
            for t in chain {
                match &t.kind {
                    TargetKind::Dsh { patch } => {
                        assert!(
                            matches!(patch.as_deref(), Some("subq") | Some("iceman")),
                            "auto explore dsh patch must only be subq or iceman, got {patch:?}"
                        );
                    }
                    TargetKind::GeminiApi { .. } | TargetKind::ColabLlm { .. } => {
                        panic!("paid/colab target must not be in default auto explore chain");
                    }
                    TargetKind::OpencodeModel(m) => {
                        assert_ne!(
                            *m, OPENCODE_LOGFARE_MODEL,
                            "logfare must not be in auto explore chain"
                        );
                    }
                }
            }

            let (_, gem_chain) = build_auto_explore_chain(slot, true, true);
            assert_eq!(gem_chain.len(), 3);
            assert_eq!(gem_chain[2].label, "gemini-api");
        }
        assert_eq!(
            first_labels,
            vec!["explore", "dsh-free:subq", "fast", "dsh-free:iceman"]
        );

        let gem_fb = build_chain_for_profile(Profile::Auto, None, None, None, true);
        assert_eq!(gem_fb.len(), 3);
        assert_eq!(gem_fb[2].label, "gemini-api");

        let gem_pro = build_chain_for_profile(Profile::GeminiPro, None, None, None, false);
        assert_eq!(
            gem_pro.iter().map(|t| t.label).collect::<Vec<_>>(),
            vec![
                "gemini-pro:hydrogen",
                "gemini-pro:neon",
                "gemini-pro:3.6-flash"
            ]
        );

        let colab_chain =
            build_chain_for_profile(Profile::ColabLlm, None, None, Some("qwen2.5:14b"), false);
        assert_eq!(
            colab_chain.iter().map(|t| t.label).collect::<Vec<_>>(),
            vec!["colab-llm", "explore", "fast"]
        );

        let sum_chain = build_chain_for_profile(Profile::Summarize, None, None, None, false);
        assert_eq!(sum_chain[2].label, "logfare");

        let dsh_free_chain = build_chain_for_profile(Profile::DshFree, None, None, None, false);
        assert_eq!(dsh_free_chain.len(), 3);
        let patches: Vec<Option<&str>> = dsh_free_chain
            .iter()
            .map(|t| match &t.kind {
                TargetKind::Dsh { patch } => patch.as_deref(),
                other => panic!("expected dsh target, got {other:?}"),
            })
            .collect();
        assert_eq!(patches, vec![Some("subq"), Some("iceman"), Some("nvidia")]);

        let dsh_cfg = parse_vec(&["--profile", "dsh", "hello"]).unwrap();
        let (_, _, fb_dsh, dsh_chain) = resolve_execution_plan(&dsh_cfg, "hello", true, None);
        assert!(!fb_dsh);
        assert_eq!(dsh_chain.len(), 1);
    }

    #[test]
    fn cli_flag_validation_rules() {
        assert!(parse_vec(&["--max-attempts", "0", "hi"]).is_err());
        assert!(parse_vec(&["--max-attempts", "4", "hi"]).is_err());
        assert!(parse_vec(&["--max-attempts", "2", "hi"]).is_ok());

        assert_eq!(
            parse_vec(&["--dsh-auto", "hi"]).unwrap().dsh_auto_override,
            Some(true)
        );
        assert_eq!(
            parse_vec(&["--no-dsh-auto", "hi"])
                .unwrap()
                .dsh_auto_override,
            Some(false)
        );

        assert!(parse_vec(&["--attempt-timeout", "0", "hi"]).is_err());
        assert!(parse_vec(&["--profile", "explore", "--dsh-patch", "subq", "hi"]).is_err());
        assert!(parse_vec(&["--profile", "dsh-free", "--dsh-patch", "nvidia", "hi"]).is_ok());
        assert!(parse_vec(&["--profile", "dsh", "--dsh-patch", "amd", "hi"]).is_ok());

        assert!(
            parse_vec(&[
                "--profile",
                "explore",
                "--gemini-model",
                "gemini-4-neon",
                "hi"
            ])
            .is_err()
        );
        assert!(
            parse_vec(&[
                "--profile",
                "gemini-api",
                "--gemini-model",
                "gemini-3.6-flash",
                "hi"
            ])
            .is_ok()
        );
        assert!(
            parse_vec(&[
                "--profile",
                "gemini-pro",
                "--gemini-model",
                "gemini-4-neon",
                "hi"
            ])
            .is_ok()
        );

        assert!(parse_vec(&["--profile", "explore", "--colab-model", "qwen2.5:7b", "hi"]).is_err());
        assert!(
            parse_vec(&[
                "--profile",
                "colab-llm",
                "--colab-model",
                "qwen2.5:7b",
                "hi"
            ])
            .is_ok()
        );
    }

    #[test]
    fn secret_guard_detects_synthetic_patterns_and_ignores_benign_text() {
        let pem = format!("{}{}{}\nbody", "-----BEGIN ", "RSA PRIVATE ", "KEY-----");
        assert!(scan_for_secrets(&pem).is_some());

        let openai = format!("{}{}", "sk-proj-", "A1b2C3d4E5f6G7h8I9j0K1");
        assert!(scan_for_secrets(&openai).is_some());

        let google = format!("{}{}{}", "AI", "za", "SyAbCdEfGhIjKlMnOpQrStUvWxYz0123456");
        assert!(scan_for_secrets(&google).is_some());

        let gh = format!("{}{}{}", "gh", "p_", "a".repeat(36));
        assert!(scan_for_secrets(&gh).is_some());

        let aws = format!("{}{}{}", "AK", "IA", "IOSFODNN7EXAMPLE");
        assert!(scan_for_secrets(&aws).is_some());

        let slack = format!("{}{}{}", "xox", "b-", "1234567890-abcdef123456");
        assert!(scan_for_secrets(&slack).is_some());

        let nv = format!("{}{}{}", "nv", "api-", "AbCdEfGhIjKlMnOpQrStUvWx");
        assert!(scan_for_secrets(&nv).is_some());

        let env_assign = format!("{}{}=my_real_secret_value_123", "NVIDIA_", "API_KEY");
        assert!(scan_for_secrets(&env_assign).is_some());

        // Benign / placeholder values must pass.
        assert!(scan_for_secrets("NVIDIA_API_KEY=$NVIDIA_API_KEY").is_none());
        assert!(scan_for_secrets("NVIDIA_API_KEY=<redacted>").is_none());
        assert!(scan_for_secrets("check task-sk-short-id and AKIA123").is_none());
        assert!(scan_for_secrets("Summarize worker-dispatch.rs without secrets").is_none());
    }

    #[test]
    fn auto_rr_counter_is_atomic_and_peek_is_readonly() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        let state_dir = std::env::temp_dir().join(format!(
            "worker-dispatch-rr-test-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&state_dir);

        assert_eq!(peek_auto_rr_slot(&state_dir), 0);
        assert!(
            !state_dir.exists(),
            "peek_auto_rr_slot must not create state_dir"
        );

        let mut handles = Vec::new();
        for _ in 0..4 {
            let dir = state_dir.clone();
            handles.push(thread::spawn(move || {
                let mut got = Vec::with_capacity(5);
                for _ in 0..5 {
                    got.push(next_auto_rr_slot(&dir));
                }
                got
            }));
        }

        let mut all_slots = Vec::with_capacity(20);
        for h in handles {
            all_slots.extend(h.join().unwrap());
        }
        all_slots.sort_unstable();
        let expected: Vec<u64> = (0..20).collect();
        assert_eq!(all_slots, expected);
        assert_eq!(peek_auto_rr_slot(&state_dir), 20);

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn build_combined_output_formats_streams() {
        assert_eq!(build_combined_output("out\n", ""), "out\n");
        assert_eq!(build_combined_output("", "err\n"), "err\n");
        assert_eq!(build_combined_output("out", "err"), "out\n[stderr]\nerr");
    }
}
