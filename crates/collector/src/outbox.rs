//! Bounded offline buffer between the sources and the hub link.

use std::collections::VecDeque;

use loghub_proto::{CollectorMsg, ContainerMetrics, HostMetrics, LogLine, SourceInfo};

/// Largest serialised `Logs` message [`Outbox::drain`] produces. The hub
/// closes on messages over 4 MiB; one clamped line (16 KiB, at most 6x from
/// JSON escaping) always fits.
pub const MAX_LOGS_JSON_BYTES: usize = 2 * 1024 * 1024;
/// `{"type":"logs","lines":[]}`
const LOGS_ENVELOPE_BYTES: usize = 26;

/// Exact serialised size of `line` as an element of the `lines` array.
fn json_len(line: &LogLine) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    // Serialising a plain struct of strings and enums cannot fail; if it
    // did, `usize::MAX` sends the line alone.
    match serde_json::to_writer(&mut c, line) {
        Ok(()) => c.0,
        Err(_) => usize::MAX,
    }
}

/// Memory charged for one buffered line: text, source key, and a fixed
/// allowance for the struct and queue slot, so even empty lines are bounded.
pub(crate) fn line_cost(line: &LogLine) -> usize {
    line.text.len() + line.source.len() + LINE_OVERHEAD_BYTES
}

/// Fixed per-line allowance in [`line_cost`].
const LINE_OVERHEAD_BYTES: usize = 64;

/// Buffers log lines (bounded by [`line_cost`] per line, oldest dropped first)
/// plus one latest-wins metrics slot and one latest-wins sources slot.
///
/// Anything handed out by [`Outbox::drain`] is removed. If the connection fails
/// while sending that batch, the link counts its lines as dropped through
/// [`Outbox::lost_in_flight`] and re-queues any drop count the batch carried
/// through [`Outbox::restore_dropped`] (no ack protocol in phase 1).
pub struct Outbox {
    max_bytes: usize,
    bytes: usize,
    lines: VecDeque<LogLine>,
    metrics: Option<(HostMetrics, Vec<ContainerMetrics>)>,
    sources: Option<Vec<SourceInfo>>,
    dropped: u64,
    /// Drops not yet reported to the hub.
    unreported: u64,
}

impl Outbox {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            bytes: 0,
            lines: VecDeque::new(),
            metrics: None,
            sources: None,
            dropped: 0,
            unreported: 0,
        }
    }

    pub fn push_line(&mut self, line: LogLine) {
        self.bytes += line_cost(&line);
        self.lines.push_back(line);
        while self.bytes > self.max_bytes {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= line_cost(&old);
            self.dropped += 1;
            self.unreported += 1;
        }
    }

    pub fn set_metrics(&mut self, host: HostMetrics, containers: Vec<ContainerMetrics>) {
        self.metrics = Some((host, containers));
    }

    pub fn set_sources(&mut self, sources: Vec<SourceInfo>) {
        self.sources = Some(sources);
    }

    /// Total lines dropped since creation.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Order: Sources, Dropped (if any unreported), Logs (up to `max_lines`
    /// and [`MAX_LOGS_JSON_BYTES`] serialised, but always at least one line),
    /// Metrics.
    pub fn drain(&mut self, max_lines: usize) -> Vec<CollectorMsg> {
        let mut out = Vec::new();
        if let Some(sources) = self.sources.take() {
            out.push(CollectorMsg::Sources { sources });
        }
        if self.unreported > 0 {
            out.push(CollectorMsg::Dropped {
                count: std::mem::take(&mut self.unreported),
            });
        }
        let mut n = 0;
        let mut size = LOGS_ENVELOPE_BYTES;
        for l in self.lines.iter().take(max_lines) {
            // Plus one for the separating comma.
            let add = json_len(l).saturating_add(usize::from(n > 0));
            if n > 0 && size.saturating_add(add) > MAX_LOGS_JSON_BYTES {
                break;
            }
            size = size.saturating_add(add);
            n += 1;
        }
        if n > 0 {
            let lines: Vec<LogLine> = self.lines.drain(..n).collect();
            self.bytes -= lines.iter().map(line_cost).sum::<usize>();
            out.push(CollectorMsg::Logs { lines });
        }
        if let Some((host, containers)) = self.metrics.take() {
            out.push(CollectorMsg::Metrics { host, containers });
        }
        out
    }

    /// Re-queue a `Dropped` count whose batch failed to send.
    pub fn restore_dropped(&mut self, count: u64) {
        self.unreported += count;
    }

    /// Count `lines` drained in a batch that failed to send as dropped.
    pub fn lost_in_flight(&mut self, lines: u64) {
        self.dropped += lines;
        self.unreported += lines;
    }

    /// True when `drain` would return something.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
            && self.metrics.is_none()
            && self.sources.is_none()
            && self.unreported == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loghub_proto::{Level, Stream};

    fn line(t: &str) -> LogLine {
        LogLine {
            source: "docker:x".into(),
            ts_ms: 1,
            level: Level::Info,
            stream: Stream::Stdout,
            text: t.into(),
        }
    }

    fn host(ts: i64) -> HostMetrics {
        HostMetrics {
            ts_ms: ts,
            cpu_pct: 1.0,
            mem_pct: 2.0,
            mem_used_bytes: 3,
            mem_total_bytes: 4,
        }
    }

    #[test]
    fn outbox_drops_oldest_and_counts() {
        // Room for two of these lines, not three.
        let mut o = Outbox::new(2 * line_cost(&line("aaaaa")));
        o.push_line(line("aaaaa"));
        o.push_line(line("bbbbb"));
        o.push_line(line("ccccc"));
        assert_eq!(o.dropped(), 1);
        let msgs = o.drain(100);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0], CollectorMsg::Dropped { count: 1 });
        match &msgs[1] {
            CollectorMsg::Logs { lines } => {
                let t: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
                assert_eq!(t, ["bbbbb", "ccccc"]);
            }
            m => panic!("unexpected {m:?}"),
        }
        assert!(o.is_empty());
        // Dropped is reported once; the total stays.
        assert_eq!(o.dropped(), 1);
        assert!(o.drain(100).is_empty());
    }

    #[test]
    fn outbox_bound_counts_per_line_overhead() {
        // Empty lines still cost memory: the cap must bound them too.
        let mut o = Outbox::new(10 * 1024);
        for _ in 0..100_000 {
            o.push_line(line(""));
        }
        let kept = 10 * 1024 / line_cost(&line(""));
        assert_eq!(o.dropped(), 100_000 - kept as u64);
        let msgs = o.drain(usize::MAX);
        assert_eq!(
            msgs[0],
            CollectorMsg::Dropped {
                count: 100_000 - kept as u64
            }
        );
        assert!(matches!(&msgs[1], CollectorMsg::Logs { lines } if lines.len() == kept));
    }

    #[test]
    fn outbox_metrics_latest_wins() {
        let mut o = Outbox::new(100);
        o.set_metrics(host(1), vec![]);
        o.set_metrics(host(2), vec![]);
        o.set_sources(vec![]);
        o.push_line(line("a"));
        let msgs = o.drain(100);
        assert!(matches!(msgs[0], CollectorMsg::Sources { .. }));
        assert!(matches!(msgs[1], CollectorMsg::Logs { .. }));
        match &msgs[2] {
            CollectorMsg::Metrics { host, .. } => assert_eq!(host.ts_ms, 2),
            m => panic!("unexpected {m:?}"),
        }
        assert_eq!(msgs.len(), 3);
    }

    #[test]
    fn outbox_restore_dropped_is_re_reported() {
        let mut o = Outbox::new(line_cost(&line("aaaaa")));
        o.push_line(line("aaaaa"));
        o.push_line(line("bbbbb"));
        assert_eq!(o.drain(100)[0], CollectorMsg::Dropped { count: 1 });
        assert!(o.drain(100).is_empty());
        o.restore_dropped(1);
        assert!(!o.is_empty());
        assert_eq!(o.drain(100), vec![CollectorMsg::Dropped { count: 1 }]);
        // The cumulative total is unchanged by a restore.
        assert_eq!(o.dropped(), 1);
    }

    #[test]
    fn outbox_logs_messages_capped_at_2_mib_of_json() {
        // 16 KiB lines full of ESC: serde_json writes each as `\u001b` (x6).
        let text: String = std::iter::repeat("\x1b[31mred\x1b[0m")
            .flat_map(|s| s.chars())
            .take(16 * 1024)
            .collect();
        assert_eq!(text.len(), 16 * 1024);
        let mut o = Outbox::new(usize::MAX);
        for i in 0..500 {
            let mut l = line(&text);
            l.ts_ms = i;
            o.push_line(l);
        }
        let mut seen = Vec::new();
        let mut messages = 0;
        while !o.is_empty() {
            for m in o.drain(500) {
                let size = serde_json::to_vec(&m).unwrap().len();
                assert!(size <= 2 * 1024 * 1024, "message of {size} bytes");
                if let CollectorMsg::Logs { .. } = &m {
                    // The estimate is exact, so full messages come close.
                    assert!(size > 1024 * 1024 || o.is_empty(), "{size}");
                }
                if let CollectorMsg::Logs { lines } = m {
                    assert!(!lines.is_empty());
                    messages += 1;
                    seen.extend(lines.into_iter().map(|l| l.ts_ms));
                }
            }
        }
        assert!(messages > 1);
        assert_eq!(
            serde_json::to_vec(&CollectorMsg::Logs { lines: vec![] })
                .unwrap()
                .len(),
            LOGS_ENVELOPE_BYTES
        );
        assert_eq!(seen, (0..500).collect::<Vec<i64>>());
    }

    #[test]
    fn outbox_line_over_the_cap_still_sent_alone() {
        let mut o = Outbox::new(usize::MAX);
        o.push_line(line(&"a".repeat(3 * 1024 * 1024)));
        o.push_line(line("next"));
        let first = o.drain(500);
        assert!(matches!(&first[0], CollectorMsg::Logs { lines } if lines.len() == 1));
        let second = o.drain(500);
        assert!(matches!(&second[0], CollectorMsg::Logs { lines } if lines[0].text == "next"));
    }

    #[test]
    fn outbox_drain_respects_max_lines() {
        let mut o = Outbox::new(1000);
        for _ in 0..5 {
            o.push_line(line("a"));
        }
        assert!(matches!(&o.drain(3)[0], CollectorMsg::Logs { lines } if lines.len() == 3));
        assert!(matches!(&o.drain(3)[0], CollectorMsg::Logs { lines } if lines.len() == 2));
        assert!(o.is_empty());
    }
}
