//! Shared secret-token patterns for the CI scanner and the runtime guards.
//!
//! `ci_check.rs` (CI gate), `colab-llm.rs` and `worker-dispatch.rs` (prompt
//! guards) include this file with
//! `#[path = "secret_patterns.rs"] mod secret_patterns;`, so prefixes,
//! thresholds and character classes have a single definition.
//!
//! `deepai-relay.rs` still carries a char-based copy of the matcher. The
//! `ci_check` test suite parses all guard sources and fails when a prefix used
//! there is not covered by [`TOKEN_PATTERNS`], so the copies cannot drift
//! silently.
//!
//! Prefixes are stored split (`prefix_a` + `prefix_b`) and regression tests
//! assemble synthetic keys at runtime: the tracked-file secret scan reads this
//! file too, so a complete token literal here would flag the repository itself.

#![allow(dead_code)]

/// Characters accepted in the body that follows a token prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    /// ASCII alphanumeric, `_` or `-`.
    Token,
    /// ASCII alphanumeric or `_`.
    AlnumUnderscore,
    /// ASCII alphanumeric or `-`.
    AlnumDash,
    /// ASCII uppercase or digit.
    UpperAlnum,
}

impl Charset {
    pub fn allows(self, b: u8) -> bool {
        match self {
            Charset::Token => b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
            Charset::AlnumUnderscore => b.is_ascii_alphanumeric() || b == b'_',
            Charset::AlnumDash => b.is_ascii_alphanumeric() || b == b'-',
            Charset::UpperAlnum => b.is_ascii_uppercase() || b.is_ascii_digit(),
        }
    }
}

/// One secret-token shape: `prefix_a + prefix_b + body`.
#[derive(Clone, Copy, Debug)]
pub struct TokenPattern {
    pub prefix_a: &'static str,
    pub prefix_b: &'static str,
    pub min_body_len: usize,
    pub exact_body_len: Option<usize>,
    pub charset: Charset,
    pub kind: &'static str,
}

/// Canonical token shapes. Order only decides which `kind` is reported first.
pub const TOKEN_PATTERNS: &[TokenPattern] = &[
    TokenPattern {
        prefix_a: "sk-",
        prefix_b: "proj-",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::Token,
        kind: "API secret key (sk-*)",
    },
    TokenPattern {
        prefix_a: "sk-",
        prefix_b: "ant-",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::Token,
        kind: "API secret key (sk-*)",
    },
    TokenPattern {
        prefix_a: "s",
        prefix_b: "k-",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::Token,
        kind: "API secret key (sk-*)",
    },
    TokenPattern {
        prefix_a: "AI",
        prefix_b: "za",
        min_body_len: 30,
        exact_body_len: None,
        charset: Charset::Token,
        kind: "Google API key",
    },
    TokenPattern {
        prefix_a: "gh",
        prefix_b: "p_",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::AlnumUnderscore,
        kind: "GitHub token",
    },
    TokenPattern {
        prefix_a: "gh",
        prefix_b: "o_",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::AlnumUnderscore,
        kind: "GitHub token",
    },
    TokenPattern {
        prefix_a: "gh",
        prefix_b: "u_",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::AlnumUnderscore,
        kind: "GitHub token",
    },
    TokenPattern {
        prefix_a: "gh",
        prefix_b: "s_",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::AlnumUnderscore,
        kind: "GitHub token",
    },
    TokenPattern {
        prefix_a: "github_",
        prefix_b: "pat_",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::AlnumUnderscore,
        kind: "GitHub token",
    },
    TokenPattern {
        prefix_a: "AK",
        prefix_b: "IA",
        min_body_len: 16,
        exact_body_len: Some(16),
        charset: Charset::UpperAlnum,
        kind: "AWS access key",
    },
    TokenPattern {
        prefix_a: "xox",
        prefix_b: "b-",
        min_body_len: 16,
        exact_body_len: None,
        charset: Charset::AlnumDash,
        kind: "Slack token",
    },
    TokenPattern {
        prefix_a: "xox",
        prefix_b: "p-",
        min_body_len: 16,
        exact_body_len: None,
        charset: Charset::AlnumDash,
        kind: "Slack token",
    },
    TokenPattern {
        prefix_a: "xap",
        prefix_b: "p-",
        min_body_len: 16,
        exact_body_len: None,
        charset: Charset::AlnumDash,
        kind: "Slack token",
    },
    TokenPattern {
        prefix_a: "nv",
        prefix_b: "api-",
        min_body_len: 20,
        exact_body_len: None,
        charset: Charset::Token,
        kind: "NVIDIA API key",
    },
];

/// True at a token start: beginning of input or a non-token byte before it.
fn is_token_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || {
        let prev = bytes[idx - 1];
        !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-')
    }
}

fn matches_at(bytes: &[u8], i: usize, pattern: &TokenPattern) -> bool {
    let a = pattern.prefix_a.as_bytes();
    let b = pattern.prefix_b.as_bytes();
    let total = a.len() + b.len();
    if i + total > bytes.len() {
        return false;
    }
    if &bytes[i..i + a.len()] != a || &bytes[i + a.len()..i + total] != b {
        return false;
    }
    let rest = &bytes[i + total..];
    let body_len = rest
        .iter()
        .take_while(|&&byte| pattern.charset.allows(byte))
        .count();
    match pattern.exact_body_len {
        Some(exact) => {
            let after = i + total + body_len;
            body_len == exact && (after == bytes.len() || !bytes[after].is_ascii_alphanumeric())
        }
        None => body_len >= pattern.min_body_len,
    }
}

/// Returns the kind of the first token pattern found in `text`.
pub fn scan_token_patterns(text: &str) -> Option<&'static str> {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        if !is_token_boundary(bytes, i) {
            continue;
        }
        for pattern in TOKEN_PATTERNS {
            if matches_at(bytes, i, pattern) {
                return Some(pattern.kind);
            }
        }
    }
    None
}

/// Placeholder / obviously-not-a-secret values used in docs and examples.
pub fn is_placeholder_secret_val(val: &str) -> bool {
    if val.len() < 8 || val.starts_with('<') || val.starts_with('$') {
        return true;
    }
    let lower = val.to_ascii_lowercase();
    if [
        "your_",
        "example",
        "placeholder",
        "changeme",
        "redacted",
        "dummy",
    ]
    .iter()
    .any(|token| lower.contains(token))
    {
        return true;
    }
    val.bytes().all(|b| b == b'x' || b == b'X' || b == b'*')
}
