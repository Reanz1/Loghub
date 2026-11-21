//! Host CPU and memory sampling.

use std::time::{SystemTime, UNIX_EPOCH};

use loghub_proto::HostMetrics;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

/// Keeps the `System` between calls: CPU usage is computed against the
/// previous refresh, so `sample` needs only one refresh and never sleeps.
pub struct HostSampler {
    sys: System,
}

impl Default for HostSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSampler {
    pub fn new() -> Self {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_usage())
                .with_memory(MemoryRefreshKind::nothing().with_ram()),
        )
        .expect("sysinfo is supported on this platform");
        // Baseline for the first `sample`.
        sys.refresh_cpu_usage();
        Self { sys }
    }

    /// Callers should space calls by at least
    /// [`sysinfo::MINIMUM_CPU_UPDATE_INTERVAL`] for meaningful CPU numbers.
    pub fn sample(&mut self) -> HostMetrics {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        let total = self.sys.total_memory();
        let used = self.sys.used_memory();
        let mem_pct = if total == 0 {
            0.0
        } else {
            (used as f64 / total as f64 * 100.0) as f32
        };
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        HostMetrics {
            ts_ms,
            cpu_pct: clamp_pct(self.sys.global_cpu_usage()),
            mem_pct: clamp_pct(mem_pct),
            mem_used_bytes: used,
            mem_total_bytes: total,
        }
    }
}

fn clamp_pct(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 100.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_sample_in_range() {
        let mut s = HostSampler::new();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        let m = s.sample();
        assert!((0.0..=100.0).contains(&m.cpu_pct), "{m:?}");
        assert!((0.0..=100.0).contains(&m.mem_pct), "{m:?}");
        assert!(m.mem_total_bytes > 0);
        assert!(m.mem_used_bytes <= m.mem_total_bytes);
        assert!(m.ts_ms > 0);
    }
}
