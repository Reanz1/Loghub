//! Bounded offline buffer between the sources and the hub link.

use std::collections::VecDeque;

use loghub_proto::{CollectorMsg, ContainerMetrics, HostMetrics, LogLine, SourceInfo};

/// Buffers log lines (bounded by total `text` bytes, oldest dropped first) plus
/// one latest-wins metrics slot and one latest-wins sources slot.
///
/// Anything handed out by [`Outbox::drain`] is removed. If the connection fails
/// while sending that batch, it is lost (accepted for phase 1; no ack protocol).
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
        self.bytes += line.text.len();
        self.lines.push_back(line);
        while self.bytes > self.max_bytes {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= old.text.len();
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

    /// Order: Sources, Dropped (if any unreported), Logs (up to `max_lines`),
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
        let n = max_lines.min(self.lines.len());
        if n > 0 {
            let lines: Vec<LogLine> = self.lines.drain(..n).collect();
            self.bytes -= lines.iter().map(|l| l.text.len()).sum::<usize>();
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
        let mut o = Outbox::new(10);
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
        let mut o = Outbox::new(5);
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
    fn outbox_drain_respects_max_lines() {
        let mut o = Outbox::new(100);
        for _ in 0..5 {
            o.push_line(line("a"));
        }
        assert!(matches!(&o.drain(3)[0], CollectorMsg::Logs { lines } if lines.len() == 3));
        assert!(matches!(&o.drain(3)[0], CollectorMsg::Logs { lines } if lines.len() == 2));
        assert!(o.is_empty());
    }
}
