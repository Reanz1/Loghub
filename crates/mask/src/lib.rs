//! Secret masking engine shared by the Loghub collector and hub.
//!
//! Masking is one-way: the original text is never stored. Lines are
//! scanned with a single `RegexSet` first, so clean lines cost one scan
//! and are returned as `Cow::Borrowed`.

use std::borrow::Cow;
use std::fmt;
use std::sync::LazyLock;

use loghub_proto::MaskRuleSpec;
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};

/// Replacement for every masked secret.
pub const MARKER: &str = "••••••";
/// Maximum length of a stored log line in bytes (before the truncation suffix).
pub const MAX_LINE_BYTES: usize = 16384;
/// Appended to a line that was cut.
pub const TRUNCATED_SUFFIX: &str = " …[truncated]";
/// An unterminated private-key block closes itself after this many body lines.
const MAX_KEY_BODY_LINES: usize = 100;
const SIZE_LIMIT: usize = 1 << 20;

const KEYS: &str = "password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|client[_-]?secret";

/// Built-in rules as `(id, pattern)`. A group whose name starts with
/// `secret` marks the text to replace; without one, the whole match goes.
/// Custom rules may only use a group named exactly `secret`.
fn builtin_rules() -> Vec<(String, String)> {
    // A key is an optional identifier prefix, the keyword, then a separator,
    // so `accessToken=x` and `DB_PASSWORD=x` match but `tokens=5` does not.
    // Values: closed quotes (plain or JSON-escaped `\"`), then an unclosed
    // quote masked to end of line, then a bare token. The escaped-quote body
    // knows both encoding levels: `\\\"` and `\\\\` are middle-level escapes.
    fn value(bare: &str) -> String {
        [
            r#"(?:\\"(?P<secret_edq>(?:\\\\\\"|\\\\\\\\|\\\\[^\\"]|\\[^"\\]|[^"\\])*)\\""#,
            r#"|"(?P<secret_dq>(?:[^"\\]|\\.)*)""#,
            r#"|'(?P<secret_sq>(?:[^'\\]|\\.)*)'"#,
            r#"|\\"(?P<secret_uedq>.*)"#,
            r#"|"(?P<secret_udq>.*)"#,
            r#"|'(?P<secret_usq>.*)"#,
            // Arrays and objects cannot be bounded safely: fail closed.
            r#"|(?P<secret_agg>[\[{].*)"#,
        ]
        .concat()
            + &format!(r"|(?:(?:bearer|basic|token)\s+)?(?P<secret_raw>{bare}+))")
    }
    // Unquoted key: bare value runs to whitespace or `&`. Quoted key (JSON):
    // bare tokens such as numbers or null stop at whitespace, `,` or `}`.
    let (loose, json) = (value(r"[^\s&]"), value(r"[^\s,}]"));
    let kv = format!(r#"(?i)(?:{KEYS})\s*[:=]\s*{loose}"#);
    let kv_q = format!(r#"(?i)(?:{KEYS})\\?["']\s*[:=]\s*{json}"#);
    // `pass` is common in prose: only `pass=x` and `"pass":"x"`, and only at
    // identifier start or after a separator (`db_pass`, `db.pass`), not `bypass`.
    let pass = format!(r#"(?i)(?:^|[^A-Za-z0-9])pass\s*=\s*{loose}"#);
    let pass_q = format!(r#"(?i)(?:^|[^A-Za-z0-9])pass\\?["']\s*[:=]\s*{json}"#);
    [
        ("builtin:key-value", kv.as_str()),
        ("builtin:key-value-quoted", kv_q.as_str()),
        ("builtin:pass", pass.as_str()),
        ("builtin:pass-quoted", pass_q.as_str()),
        (
            "builtin:authorization",
            r#"(?i)\bauthorization["']?\s*[:=]\s*["']?(?:bearer|basic|token)\s+(?P<secret>[^\s"',;]+)"#,
        ),
        (
            "builtin:url-userinfo",
            r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/?#@:]*:(?P<secret>[^\s/?#]*)@",
        ),
        (
            "builtin:jwt",
            r"eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*",
        ),
        ("builtin:github-token", r"gh[pousr]_[A-Za-z0-9]{36,}"),
        ("builtin:aws-key-id", r"AKIA[0-9A-Z]{16}"),
    ]
    .iter()
    .map(|(id, p)| (id.to_string(), p.to_string()))
    .collect()
}

static PEM_BEGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").expect("static regex")
});
static PEM_END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").expect("static regex")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaskError {
    InvalidPattern { id: String, reason: String },
}

impl fmt::Display for MaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MaskError::InvalidPattern { id, reason } => {
                write!(f, "invalid mask pattern '{id}': {reason}")
            }
        }
    }
}

impl std::error::Error for MaskError {}

/// Per-source state: whether the previous lines opened a private-key block.
#[derive(Debug, Default)]
pub struct BlockState {
    key_body_lines: Option<usize>,
}

struct Rule {
    re: Regex,
    /// Capture indices of secret groups; empty means whole match.
    secret_groups: Vec<usize>,
}

pub struct Masker {
    set: RegexSet,
    rules: Vec<Rule>,
}

impl Masker {
    pub fn builtin() -> Masker {
        Self::with_custom(&[]).expect("built-in mask rules compile")
    }

    /// Built-in rules plus the given custom rules.
    pub fn with_custom(rules: &[MaskRuleSpec]) -> Result<Masker, MaskError> {
        let mut all = builtin_rules();
        let builtin_count = all.len();
        all.extend(rules.iter().map(|r| (r.id.clone(), r.pattern.clone())));
        Self::build(all, builtin_count)
    }

    /// The first `builtin_count` specs are built-ins.
    fn build(specs: Vec<(String, String)>, builtin_count: usize) -> Result<Masker, MaskError> {
        let err = |id: &str, e: regex::Error| MaskError::InvalidPattern {
            id: id.to_string(),
            reason: e.to_string(),
        };
        let mut rules = Vec::with_capacity(specs.len());
        for (i, (id, pattern)) in specs.iter().enumerate() {
            let builtin = i < builtin_count;
            let re = RegexBuilder::new(pattern)
                .size_limit(SIZE_LIMIT)
                .build()
                .map_err(|e| err(id, e))?;
            let secret_groups = re
                .capture_names()
                .enumerate()
                .filter(|(_, n)| {
                    n.is_some_and(|n| n == "secret" || (builtin && n.starts_with("secret")))
                })
                .map(|(i, _)| i)
                .collect();
            rules.push(Rule { re, secret_groups });
        }
        let set = RegexSetBuilder::new(specs.iter().map(|(_, p)| p))
            .size_limit(SIZE_LIMIT)
            .build()
            .map_err(|e| err("(set)", e))?;
        Ok(Masker { set, rules })
    }

    /// Mask secrets in one log line. Clean lines are returned borrowed.
    pub fn mask<'a>(&self, state: &mut BlockState, line: &'a str) -> Cow<'a, str> {
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        if pem_ranges(state, line, &mut ranges) {
            return Cow::Owned(MARKER.to_string());
        }
        for idx in self.set.matches(line).iter() {
            let rule = &self.rules[idx];
            for caps in rule.re.captures_iter(line) {
                let m = rule
                    .secret_groups
                    .iter()
                    .find_map(|&g| caps.get(g))
                    .or_else(|| caps.get(0));
                if let Some(m) = m {
                    ranges.push((m.start(), m.end()));
                }
            }
        }
        ranges.retain(|(s, e)| s < e);
        if ranges.is_empty() {
            return Cow::Borrowed(line);
        }
        ranges.sort_unstable();
        let mut out = String::with_capacity(line.len());
        let mut pos = 0;
        for (s, e) in ranges {
            if s >= pos {
                out.push_str(&line[pos..s]);
                out.push_str(MARKER);
            }
            pos = pos.max(e);
        }
        out.push_str(&line[pos..]);
        Cow::Owned(out)
    }
}

/// Track private-key blocks. Pushes ranges to mask; returns true when the
/// whole line is key body and must become just the marker.
fn pem_ranges(state: &mut BlockState, line: &str, ranges: &mut Vec<(usize, usize)>) -> bool {
    let mut pos = 0;
    if let Some(body_lines) = state.key_body_lines {
        match PEM_END.find(line) {
            None if body_lines < MAX_KEY_BODY_LINES => {
                state.key_body_lines = Some(body_lines + 1);
                return true;
            }
            // Fail-safe bound: give up on a block that never ends.
            None => state.key_body_lines = None,
            Some(e) => {
                ranges.push((0, e.start()));
                state.key_body_lines = None;
                pos = e.end();
            }
        }
    }
    if !line.contains("PRIVATE KEY") {
        return false;
    }
    while let Some(b) = PEM_BEGIN.find_at(line, pos) {
        match PEM_END.find_at(line, b.end()) {
            Some(e) => {
                ranges.push((b.end(), e.start()));
                pos = e.end();
            }
            None => {
                ranges.push((b.end(), line.len()));
                state.key_body_lines = Some(0);
                break;
            }
        }
    }
    false
}

/// Cut `s` to `MAX_LINE_BYTES` on a char boundary and append a truncation suffix.
/// A line already cut upstream (short enough body plus the suffix) is kept,
/// so clamping twice never doubles the suffix.
pub fn clamp_len(s: &str) -> Cow<'_, str> {
    if s.len() <= MAX_LINE_BYTES
        || (s.len() <= MAX_LINE_BYTES + TRUNCATED_SUFFIX.len() && s.ends_with(TRUNCATED_SUFFIX))
    {
        return Cow::Borrowed(s);
    }
    let cut = s.floor_char_boundary(MAX_LINE_BYTES);
    Cow::Owned([&s[..cut], TRUNCATED_SUFFIX].concat())
}

#[cfg(test)]
mod tests;
