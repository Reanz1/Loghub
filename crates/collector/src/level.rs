//! Log level detection from line text.

use std::sync::LazyLock;

use loghub_proto::Level;
use regex::Regex;

/// Bare tokens count only within this many leading bytes.
const BARE_PREFIX: usize = 64;

/// `level=x`, `lvl=x`, `severity=x`, `"level":"x"` anywhere, any case.
static KEY_FORM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:^|[^a-z0-9_])"?(?:level|lvl|severity)"?\s*[:=]\s*"?([a-z]+)"#).unwrap()
});

/// Upper-case bare tokens (`ERROR`) or bracketed ones in any case (`[warn]`).
static BARE: LazyLock<Regex> = LazyLock::new(|| {
    const T: &str = "ERROR|ERR|FATAL|PANIC|CRITICAL|CRIT|WARNING|WARN|INFO|NOTICE|DEBUG|TRACE";
    Regex::new(&format!(r"\b({T})\b|\[(?i:({T}))\]")).unwrap()
});

/// Guess a line's level from its text. The stream (stdout/stderr) is not used.
pub fn detect(text: &str) -> Level {
    for cap in KEY_FORM.captures_iter(text) {
        if let Some(level) = word_level(&cap[1]) {
            return level;
        }
    }
    let head = &text[..text.floor_char_boundary(BARE_PREFIX)];
    BARE.captures(head)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .and_then(|m| word_level(m.as_str()))
        .unwrap_or(Level::Unknown)
}

fn word_level(word: &str) -> Option<Level> {
    Some(match word.to_ascii_lowercase().as_str() {
        "error" | "err" | "fatal" | "panic" | "crit" | "critical" | "alert" | "emerg" => {
            Level::Error
        }
        "warn" | "warning" => Level::Warn,
        "info" | "notice" | "information" => Level::Info,
        "debug" | "trace" => Level::Debug,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(detect("2026-11-21 ERROR boom"), Level::Error);
        assert_eq!(detect("[warn] disk"), Level::Warn);
        assert_eq!(detect(r#"{"level":"info","msg":"x"}"#), Level::Info);
        assert_eq!(detect("level=debug x"), Level::Debug);
        assert_eq!(detect("no errors found today"), Level::Unknown);
        assert_eq!(detect("user error_count=0"), Level::Unknown);
    }

    #[test]
    fn key_forms_anywhere_and_case_insensitive() {
        let pad = "x".repeat(100);
        assert_eq!(detect(&format!("{pad} lvl=WARN")), Level::Warn);
        assert_eq!(detect(&format!("{pad} severity=Critical")), Level::Error);
        assert_eq!(detect(r#"{"msg":"a", "Level" : "Trace"}"#), Level::Debug);
        assert_eq!(detect(r#"time=1 level="notice" m"#), Level::Info);
    }

    #[test]
    fn bare_tokens_only_early_and_upper_or_bracketed() {
        assert_eq!(detect("FATAL: out of memory"), Level::Error);
        assert_eq!(detect("x CRITICAL y"), Level::Error);
        assert_eq!(detect("[Debug] cache"), Level::Debug);
        assert_eq!(detect("NOTICE hello"), Level::Info);
        assert_eq!(detect("an error happened"), Level::Unknown);
        assert_eq!(detect("ERRORS: none"), Level::Unknown);
        let pad = "x ".repeat(40);
        assert_eq!(detect(&format!("{pad}ERROR late")), Level::Unknown);
    }
}
