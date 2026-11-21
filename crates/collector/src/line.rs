//! Raw log line handling: sanitising, Docker timestamp split, line framing.

use loghub_mask::clamp_len;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Longest unterminated line kept in a [`LineBuf`] before it is cut and emitted.
const MAX_PENDING: usize = 64 * 1024;

/// Turn raw line bytes into display text: drop trailing CR/LF, strip ANSI
/// escape sequences, decode lossily as UTF-8 and clamp to `MAX_LINE_BYTES`.
pub fn sanitize(raw: &[u8]) -> String {
    let mut end = raw.len();
    while end > 0 && matches!(raw[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    let bytes = strip_ansi(&raw[..end]);
    let text = String::from_utf8_lossy(&bytes);
    clamp_len(&text).into_owned()
}

/// Remove CSI (`ESC [ … final`), OSC (`ESC ] … BEL|ESC \`) and two-byte
/// escape sequences. Works on bytes: every escape byte is ASCII.
fn strip_ansi(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != 0x1b {
            out.push(b[i]);
            i += 1;
            continue;
        }
        match b.get(i + 1) {
            Some(b'[') => {
                i += 2;
                // Parameter and intermediate bytes, then one final byte.
                while i < b.len() && !(0x40..=0x7e).contains(&b[i]) {
                    i += 1;
                }
                i += 1;
            }
            Some(b']') => {
                i += 2;
                while i < b.len() {
                    if b[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if b[i] == 0x1b && b.get(i + 1) == Some(&b'\\') {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            Some(_) => i += 2,
            None => i += 1,
        }
    }
    out
}

/// Split the RFC 3339 timestamp that the Docker logs API prefixes to each line
/// (`timestamps=true`) from the message. Returns nanoseconds since the epoch.
pub fn split_docker_ts(line: &str) -> Option<(i64, &str)> {
    let (ts, rest) = match line.split_once(' ') {
        Some((ts, rest)) => (ts, rest),
        None => (line, ""),
    };
    let ns = OffsetDateTime::parse(ts, &Rfc3339)
        .ok()?
        .unix_timestamp_nanos();
    Some((i64::try_from(ns).ok()?, rest))
}

/// Reassembles lines from stream chunks that may split or join lines.
#[derive(Debug, Default)]
pub struct LineBuf {
    buf: Vec<u8>,
}

impl LineBuf {
    /// Append `chunk`; return every completed line without its `\n`.
    /// An unterminated line longer than `MAX_PENDING` is emitted as is.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(pos) = self.buf[start..].iter().position(|&c| c == b'\n') {
            lines.push(self.buf[start..start + pos].to_vec());
            start += pos + 1;
        }
        self.buf.drain(..start);
        if self.buf.len() > MAX_PENDING {
            lines.push(std::mem::take(&mut self.buf));
        }
        lines
    }

    /// Take the unterminated rest, if any (call when the stream ends).
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        (!self.buf.is_empty()).then(|| std::mem::take(&mut self.buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loghub_mask::MAX_LINE_BYTES;

    #[test]
    fn sanitize_strips_ansi_and_crlf() {
        assert_eq!(sanitize(b"\x1b[31mERROR\x1b[0m hi\r\n"), "ERROR hi");
    }

    #[test]
    fn sanitize_strips_osc_sequences() {
        assert_eq!(sanitize(b"\x1b]0;title\x07a\x1b]8;;http://x\x1b\\b"), "ab");
    }

    #[test]
    fn sanitize_truncates_on_char_boundary() {
        let raw = "é".repeat(20_000);
        let out = sanitize(raw.as_bytes());
        let suffix = " …[truncated]";
        assert!(out.len() <= MAX_LINE_BYTES + suffix.len());
        assert!(out.ends_with(suffix));
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    #[test]
    fn sanitize_invalid_utf8() {
        assert_eq!(sanitize(b"ok \xff\xfe end"), "ok \u{FFFD}\u{FFFD} end");
    }

    #[test]
    fn docker_ts_split() {
        let (ns, rest) = split_docker_ts("2026-11-21T12:00:00.123456789Z hello").unwrap();
        assert_eq!(ns, 1_795_262_400_123_456_789);
        assert_eq!(rest, "hello");
    }

    #[test]
    fn docker_ts_split_offset_and_short_fraction() {
        // Podman prints local offsets and keeps trailing zeros; Docker trims them.
        let (a, rest) = split_docker_ts("2026-11-21T15:00:00.123456000+03:00 x y").unwrap();
        assert_eq!(rest, "x y");
        let (b, _) = split_docker_ts("2026-11-21T12:00:00.123456Z x").unwrap();
        assert_eq!(a, b);
        assert_eq!(
            split_docker_ts("2026-11-21T12:00:00Z "),
            Some((1_795_262_400_000_000_000, ""))
        );
    }

    #[test]
    fn docker_ts_split_rejects_non_timestamps() {
        assert_eq!(split_docker_ts("hello world"), None);
        assert_eq!(split_docker_ts(""), None);
    }

    #[test]
    fn line_buf_joins_chunks_and_splits_lines() {
        let mut b = LineBuf::default();
        assert!(b.push(b"ab").is_empty());
        assert_eq!(b.push(b"c\nde\nf"), vec![b"abc".to_vec(), b"de".to_vec()]);
        assert_eq!(b.flush(), Some(b"f".to_vec()));
        assert_eq!(b.flush(), None);
    }
}
