use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

#[path = "secret_patterns.rs"]
mod secret_patterns;

fn main() {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let res = match cmd {
        "secret-scan" => cmd_secret_scan(),
        "json-check" => cmd_json_check(),
        "validate-md" => cmd_validate_md(),
        "syntax-check" => cmd_syntax_check(),
        "all" => cmd_all(),
        _ => {
            Err("usage: ci_check <all|secret-scan|json-check|validate-md|syntax-check>".to_string())
        }
    };
    if let Err(err) = res {
        eprintln!("{err}");
        process::exit(1);
    }
}

fn git_ls_files(pattern: Option<&str>) -> Result<Vec<String>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("ls-files");
    if let Some(p) = pattern {
        cmd.arg(p);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to execute git ls-files: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files failed with status {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn is_private_key_header(bytes: &[u8], start: usize) -> bool {
    let prefix = b"-----BEGIN ";
    let suffix = b"PRIVATE KEY-----";
    if !bytes[start..].starts_with(prefix) {
        return false;
    }
    let mut i = start + prefix.len();
    while i < bytes.len() && (bytes[i].is_ascii_uppercase() || bytes[i] == b' ') {
        if bytes[i..].starts_with(suffix) {
            return true;
        }
        i += 1;
    }
    bytes[i..].starts_with(suffix)
}

/// Environment variable suffixes that carry provider credentials.
const ENV_SECRET_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_TOKEN",
    "_SECRET",
    "_ACCESS_KEY",
    "_PRIVATE_KEY",
];

fn has_env_secret_assignment(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (eq, _) in bytes.iter().enumerate().filter(|(_, &b)| b == b'=') {
        let mut start = eq;
        while start > 0
            && (bytes[start - 1].is_ascii_uppercase()
                || bytes[start - 1].is_ascii_digit()
                || bytes[start - 1] == b'_')
        {
            start -= 1;
        }
        if start == eq || !bytes[start].is_ascii_uppercase() {
            continue;
        }
        let boundary_ok = start == 0
            || bytes[start - 1].is_ascii_whitespace()
            || matches!(
                bytes[start - 1],
                b'"' | b'\'' | b'`' | b'(' | b'[' | b'{' | b',' | b';'
            );
        if !boundary_ok {
            continue;
        }
        let name = &text[start..eq];
        if !ENV_SECRET_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        {
            continue;
        }
        let raw = text[eq + 1..].split_whitespace().next().unwrap_or("");
        let val = raw.trim_matches(|c| c == '"' || c == '\'' || c == ')' || c == ',' || c == ';');
        if !secret_patterns::is_placeholder_secret_val(val) {
            return true;
        }
    }
    false
}

fn contains_secret_pattern(text: &str) -> bool {
    if secret_patterns::scan_token_patterns(text).is_some() || has_env_secret_assignment(text) {
        return true;
    }
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i..].starts_with(b"-----BEGIN ") && is_private_key_header(bytes, i) {
            return true;
        }
    }
    false
}

fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("failed to execute {program}: {e}"))?;
    if !status.success() {
        return Err(format!(
            "{program} {:?} failed with status {}",
            args, status
        ));
    }
    Ok(())
}

fn cmd_secret_scan() -> Result<(), String> {
    let mut hits = Vec::new();
    for rel in git_ls_files(None)? {
        let p = Path::new(&rel);
        let Ok(meta) = fs::metadata(p) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(p) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if contains_secret_pattern(&text) {
            hits.push(rel);
        }
    }
    if !hits.is_empty() {
        return Err(format!("secret-like content: {hits:?}"));
    }
    println!("secret scan: OK");
    Ok(())
}

fn cmd_syntax_check() -> Result<(), String> {
    let sh_files = git_ls_files(Some("*.sh"))?;
    for f in &sh_files {
        run_cmd("bash", &["-n", f])?;
    }
    let cjs_files = git_ls_files(Some("*.cjs"))?;
    for f in &cjs_files {
        run_cmd("node", &["--check", f])?;
    }
    if Path::new("mcp-paths.test.cjs").is_file() {
        run_cmd("node", &["--test", "mcp-paths.test.cjs"])?;
    }
    println!(
        "syntax checks: OK (sh={}, cjs={})",
        sh_files.len(),
        cjs_files.len()
    );
    Ok(())
}

fn cmd_all() -> Result<(), String> {
    cmd_secret_scan()?;
    cmd_syntax_check()?;
    cmd_json_check()?;
    cmd_validate_md()?;
    println!("all checks: OK");
    Ok(())
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            b: s.as_bytes(),
            i: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() {
            match self.b[self.i] {
                b' ' | b'\t' | b'\r' | b'\n' => self.i += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        Some(c)
    }

    fn expect_bytes(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.b[self.i..].starts_with(lit) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(format!(
                "expected '{}' at byte {}",
                String::from_utf8_lossy(lit),
                self.i
            ))
        }
    }

    fn parse_all(&mut self) -> Result<(), String> {
        self.skip_ws();
        self.parse_value()?;
        self.skip_ws();
        if self.i != self.b.len() {
            return Err(format!("trailing content at byte {}", self.i));
        }
        Ok(())
    }

    fn parse_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string(),
            Some(b't') => self.expect_bytes(b"true"),
            Some(b'f') => self.expect_bytes(b"false"),
            Some(b'n') => self.expect_bytes(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(c) => Err(format!("unexpected byte '{}' at {}", c as char, self.i)),
            None => Err("unexpected end of JSON input".to_string()),
        }
    }

    fn parse_string(&mut self) -> Result<(), String> {
        if self.bump() != Some(b'"') {
            return Err(format!("expected '\"' at byte {}", self.i));
        }
        while let Some(c) = self.bump() {
            match c {
                b'"' => return Ok(()),
                b'\\' => match self.bump() {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {}
                    Some(b'u') => {
                        for _ in 0..4 {
                            match self.bump() {
                                Some(h) if h.is_ascii_hexdigit() => {}
                                _ => {
                                    return Err(format!(
                                        "invalid unicode escape at byte {}",
                                        self.i
                                    ))
                                }
                            }
                        }
                    }
                    _ => return Err(format!("invalid escape sequence at byte {}", self.i)),
                },
                0x00..=0x1F => {
                    return Err(format!("unescaped control character at byte {}", self.i))
                }
                _ => {}
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.bump() {
            Some(b'0') => {}
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(format!("invalid number at byte {}", self.i)),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.bump(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction at byte {}", self.i));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !matches!(self.bump(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at byte {}", self.i));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        Ok(())
    }

    fn parse_array(&mut self) -> Result<(), String> {
        self.i += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.parse_value()?;
            self.skip_ws();
            match self.bump() {
                Some(b',') => continue,
                Some(b']') => return Ok(()),
                _ => return Err(format!("expected ',' or ']' at byte {}", self.i)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<(), String> {
        self.i += 1; // '{'
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(b':') {
                return Err(format!("expected ':' at byte {}", self.i));
            }
            self.parse_value()?;
            self.skip_ws();
            match self.bump() {
                Some(b',') => continue,
                Some(b'}') => return Ok(()),
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.i)),
            }
        }
    }
}

fn cmd_json_check() -> Result<(), String> {
    let files = git_ls_files(Some("*.json"))?;
    for rel in &files {
        let content =
            fs::read_to_string(rel).map_err(|e| format!("failed to read JSON file {rel}: {e}"))?;
        let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
        let mut parser = JsonParser::new(content);
        parser
            .parse_all()
            .map_err(|e| format!("invalid JSON in {rel}: {e}"))?;
    }
    println!("json syntax: OK ({} files)", files.len());
    Ok(())
}

fn collect_md(dir: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    out.sort();
    out
}

fn has_valid_frontmatter(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("---\n") else {
        return false;
    };
    let Some((body, _)) = rest.split_once("\n---\n") else {
        return false;
    };
    body.lines().any(|line| line.starts_with("description:"))
}

fn cmd_validate_md() -> Result<(), String> {
    let agents_md = Path::new("AGENTS.md");
    let meta = fs::metadata(agents_md).map_err(|_| "AGENTS.md missing/empty".to_string())?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("AGENTS.md missing/empty".to_string());
    }
    let mut targets = collect_md("agents");
    targets.extend(collect_md("commands"));
    if targets.is_empty() {
        return Err("no agents/commands markdown found".to_string());
    }
    let mut bad = Vec::new();
    for p in &targets {
        let bytes = fs::read(p).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        if !has_valid_frontmatter(&text) {
            bad.push(p.display().to_string());
        }
    }
    if !bad.is_empty() {
        let shown: Vec<String> = bad.into_iter().take(10).collect();
        return Err(format!("invalid agent/command definitions: {shown:?}"));
    }
    println!("agents/commands: OK ({} files)", targets.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(prefix_a: &str, prefix_b: &str, body: &str) -> String {
        format!("{prefix_a}{prefix_b}{body}")
    }

    fn assignment(name_a: &str, name_b: &str, value: &str) -> String {
        format!("{name_a}{name_b}={value}")
    }

    #[test]
    fn detects_every_shared_token_format() {
        let cases = [
            token("AI", "za", &"A".repeat(35)),
            token("gh", "o_", &"a".repeat(36)),
            token("gh", "u_", &"a".repeat(36)),
            token("gh", "s_", &"a".repeat(36)),
            token("gh", "p_", &"a".repeat(36)),
            token("github_", "pat_", &"a".repeat(36)),
            token("xox", "b-", "1234567890-abcdef123456"),
            token("xox", "p-", "1234567890-abcdef123456"),
            token("xap", "p-", "1234567890-abcdef123456"),
            token("sk-", "proj-", &"A".repeat(30)),
            token("nv", "api-", &"A".repeat(24)),
            token("AK", "IA", "IOSFODNN7EXAMPLE"),
        ];
        for case in &cases {
            assert!(
                contains_secret_pattern(case),
                "not detected: {}…",
                &case[..4]
            );
        }
    }

    #[test]
    fn detects_provider_key_environment_assignments() {
        let cases = [
            assignment("NVIDIA_", "API_KEY", "my_real_secret_value_123"),
            assignment("GEMINI_", "API_KEY", "my_real_secret_value_123"),
            assignment("DEEPAI_", "API_KEY", "my_real_secret_value_123"),
            assignment("OPENCODE_", "CONSOLE_TOKEN", "my_real_secret_value_123"),
            assignment("MY_SERVICE_", "ACCESS_KEY", "my_real_secret_value_123"),
        ];
        for case in &cases {
            assert!(contains_secret_pattern(case), "not detected: {case}");
        }
    }

    #[test]
    fn ignores_benign_text_short_strings_and_placeholders() {
        let benign = [
            "Summarize worker-dispatch.rs without secrets",
            "check task-sk-short-id and AKIA123",
            "Reply with exactly: COLAB_LLM_OK",
            "AIzaShort",
            "ghp_short",
            "xoxb-123",
        ];
        for text in benign {
            assert!(!contains_secret_pattern(text), "false positive: {text}");
        }
        let placeholders = [
            assignment("NVIDIA_", "API_KEY", "$NVIDIA_API_KEY"),
            assignment("NVIDIA_", "API_KEY", "<redacted>"),
            assignment("GEMINI_", "API_KEY", "your_key_here"),
        ];
        for text in &placeholders {
            assert!(!contains_secret_pattern(text), "false positive: {text}");
        }
    }

    fn quoted_literals(text: &str) -> Vec<String> {
        text.split('"')
            .skip(1)
            .step_by(2)
            .map(ToOwned::to_owned)
            .collect()
    }

    fn guard_prefix_literals(source: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in source.lines() {
            let code = line.split("//").next().unwrap_or("");
            if let Some(idx) = code.find("for prefix in [") {
                out.extend(quoted_literals(&code[idx..]));
            }
            if let Some(idx) = code.find("starts_with(i, ") {
                out.extend(quoted_literals(&code[idx..]));
            }
            if let Some(idx) = code.find("has_prefixed_secret(") {
                let lits = quoted_literals(&code[idx..]);
                if lits.len() >= 2 {
                    out.push(format!("{}{}", lits[0], lits[1]));
                }
            }
        }
        out
    }

    /// Runtime guards that still match prefixes locally must stay inside the
    /// shared table. Delete this test once every guard uses `secret_patterns`.
    #[test]
    fn runtime_guard_prefixes_stay_covered_by_shared_table() {
        let sources = [
            include_str!("colab-llm.rs"),
            include_str!("worker-dispatch.rs"),
            include_str!("deepai-relay.rs"),
        ];
        let mut prefixes = Vec::new();
        for source in sources {
            prefixes.extend(guard_prefix_literals(source));
        }
        assert!(
            prefixes.len() >= 10,
            "guard prefix parser found too few literals: {prefixes:?}"
        );
        for prefix in prefixes {
            let covered = (1..=64).any(|n| {
                let probe = format!("{prefix}{}", "A".repeat(n));
                secret_patterns::scan_token_patterns(&probe).is_some()
            });
            assert!(
                covered,
                "guard prefix {prefix:?} is missing from secret_patterns::TOKEN_PATTERNS"
            );
        }
    }
}
