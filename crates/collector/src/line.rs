//! Raw log line handling: sanitising, Docker timestamp split, line framing.

use loghub_mask::TRUNCATED_SUFFIX;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Longest unterminated line kept in a [`LineBuf`] before it is cut and emitted.
pub const MAX_PENDING: usize = 64 * 1024;

/// Turn raw line bytes into display text: drop trailing CR/LF, strip ANSI
/// escape sequences and decode lossily as UTF-8. Length is clamped later,
/// after masking, so a cut never splits a secret out of a rule's reach.
pub fn sanitize(raw: &[u8]) -> String {
    let mut end = raw.len();
    while end > 0 && matches!(raw[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    let bytes = strip_ansi(&raw[..end]);
    String::from_utf8_lossy(&bytes).into_owned()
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
    /// A line overflowed `MAX_PENDING`; drop bytes until its `\n`.
    discarding: bool,
}

impl LineBuf {
    /// Append `chunk`; return every completed line without its `\n`.
    ///
    /// A line longer than `MAX_PENDING` is emitted once: its first
    /// `MAX_PENDING` bytes plus the truncation suffix. The rest of that
    /// physical line is discarded, so it never becomes rows of its own (a
    /// secret cut at the boundary would otherwise leak its tail unmasked).
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        let mut chunk = chunk;
        if self.discarding {
            match chunk.iter().position(|&c| c == b'\n') {
                Some(pos) => {
                    self.discarding = false;
                    chunk = &chunk[pos + 1..];
                }
                None => return lines,
            }
        }
        self.buf.extend_from_slice(chunk);
        let mut start = 0;
        while let Some(pos) = self.buf[start..].iter().position(|&c| c == b'\n') {
            lines.push(self.buf[start..start + pos].to_vec());
            start += pos + 1;
        }
        self.buf.drain(..start);
        if self.buf.len() > MAX_PENDING {
            self.buf.truncate(MAX_PENDING);
            self.buf.extend_from_slice(TRUNCATED_SUFFIX.as_bytes());
            lines.push(std::mem::take(&mut self.buf));
            self.discarding = true;
        }
        lines
    }

    /// Take the unterminated rest, if any (call when the stream ends).
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        self.discarding = false;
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
    fn sanitize_leaves_length_to_the_masking_step() {
        let raw = "é".repeat(20_000);
        assert_eq!(sanitize(raw.as_bytes()).len(), raw.len());
        assert!(raw.len() > MAX_LINE_BYTES);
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

    #[test]
    fn line_buf_overlong_line_is_one_cut_row() {
        let mut b = LineBuf::default();
        let mut out = Vec::new();
        // 1 MB without a newline, in 4 KiB chunks, then two normal lines.
        for _ in 0..256 {
            out.extend(b.push(&[b'a'; 4096]));
        }
        out.extend(b.push(b"aaa\nnext\nlast"));
        assert_eq!(out.len(), 2, "one cut row plus `next`");
        assert_eq!(out[0].len(), MAX_PENDING + TRUNCATED_SUFFIX.len());
        assert!(out[0].ends_with(TRUNCATED_SUFFIX.as_bytes()));
        assert_eq!(out[1], b"next");
        assert_eq!(b.flush(), Some(b"last".to_vec()));
    }

    #[test]
    fn line_buf_discards_tail_even_without_newline() {
        let mut b = LineBuf::default();
        assert_eq!(b.push(&vec![b'x'; MAX_PENDING + 10]).len(), 1);
        assert!(b.push(b"tail-of-the-same-line").is_empty());
        assert_eq!(b.flush(), None);
    }
}
