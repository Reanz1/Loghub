//! Cleaning of strings that come from collectors and guests and end up in
//! notifications.

/// Unicode format characters (category Cf: soft hyphen, zero-width and bidi
/// controls, byte order mark, tags), plus the line and paragraph separators.
fn is_format(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
        | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}' | '\u{e0020}'..='\u{e007f}')
}

/// `s` without control and format characters, at most `max_chars` long.
pub(crate) fn clean(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|&c| !c.is_control() && !is_format(c))
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_format_characters_are_removed() {
        let dirty = "a\n\u{202a}\u{202e}b\u{2066}\u{2069}\u{200b}\u{200f}\u{feff}c\u{7f}é";
        assert_eq!(clean(dirty, 80), "abcé");
        assert_eq!(clean("\u{200b}éé", 1), "é");
    }
}
