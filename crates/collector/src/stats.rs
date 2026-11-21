//! Container CPU and memory figures from Docker stats.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuSample {
    pub total_usage: u64,
    pub system_usage: Option<u64>,
    pub online_cpus: Option<u32>,
    pub percpu_len: Option<u32>,
}

/// CPU use between two samples as `(guest %, docker %)`.
///
/// Guest % is `cpu_delta / system_delta * 100`, a share of the whole guest
/// (0–100). Docker % is that times the online CPU count, as `docker stats`
/// shows it. `None` if the system delta is zero or missing, or a counter went
/// backwards. An idle container gives `Some((0.0, 0.0))`.
pub fn cpu_percent(cur: &CpuSample, prev: &CpuSample) -> Option<(f32, f32)> {
    let cpu_delta = cur.total_usage.checked_sub(prev.total_usage)?;
    let system_delta = cur.system_usage?.checked_sub(prev.system_usage?)?;
    if system_delta == 0 {
        return None;
    }
    let guest = (cpu_delta as f64 / system_delta as f64 * 100.0).clamp(0.0, 100.0);
    let cpus = cur
        .online_cpus
        .filter(|&n| n > 0)
        .or(cur.percpu_len.filter(|&n| n > 0))
        .unwrap_or(1);
    Some((guest as f32, (guest * f64::from(cpus)) as f32))
}

/// Memory in use without page cache: `usage - inactive_file` (cgroup v2) or
/// `usage - cache` (cgroup v1), never below zero.
pub fn mem_used(usage: u64, stats: &HashMap<String, u64>) -> u64 {
    let cache = stats
        .get("inactive_file")
        .or_else(|| stats.get("cache"))
        .copied()
        .unwrap_or(0);
    usage.saturating_sub(cache)
}

/// `used / limit * 100`, clamped to 0–100; `None` without a limit.
pub fn mem_percent(used: u64, limit: u64) -> Option<f32> {
    (limit > 0).then(|| (used as f64 / limit as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MI: u64 = 1024 * 1024;

    fn sample(total: u64, system: Option<u64>, online: Option<u32>) -> CpuSample {
        CpuSample {
            total_usage: total,
            system_usage: system,
            online_cpus: online,
            percpu_len: None,
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn cpu_guest_and_docker_percent() {
        let prev = sample(1_000_000_000, Some(10_000_000_000), Some(4));
        let cur = sample(1_200_000_000, Some(14_000_000_000), Some(4));
        let (guest, docker) = cpu_percent(&cur, &prev).unwrap();
        assert!(close(guest, 5.0), "{guest}");
        assert!(close(docker, 20.0), "{docker}");
    }

    #[test]
    fn cpu_none_when_no_system_delta() {
        let prev = sample(1, Some(100), Some(2));
        assert_eq!(cpu_percent(&sample(5, Some(100), Some(2)), &prev), None);
        assert_eq!(cpu_percent(&sample(5, None, Some(2)), &prev), None);
        assert_eq!(
            cpu_percent(&sample(5, Some(200), Some(2)), &sample(1, None, Some(2))),
            None
        );
    }

    #[test]
    fn cpu_idle_is_zero_and_percpu_fallback() {
        let prev = CpuSample {
            total_usage: 10,
            system_usage: Some(100),
            online_cpus: None,
            percpu_len: Some(2),
        };
        let cur = CpuSample {
            total_usage: 60,
            system_usage: Some(200),
            online_cpus: None,
            percpu_len: Some(2),
        };
        let (g, d) = cpu_percent(&cur, &prev).unwrap();
        assert!(close(g, 50.0) && close(d, 100.0));
        let idle = CpuSample {
            total_usage: 10,
            ..cur
        };
        assert_eq!(cpu_percent(&idle, &prev), Some((0.0, 0.0)));
    }

    #[test]
    fn mem_v2_subtracts_inactive_file() {
        let stats = HashMap::from([("inactive_file".to_string(), 100 * MI)]);
        let used = mem_used(500 * MI, &stats);
        assert_eq!(used, 400 * MI);
        assert!(close(mem_percent(used, 1600 * MI).unwrap(), 25.0));
    }

    #[test]
    fn mem_v1_subtracts_cache() {
        let stats = HashMap::from([("cache".to_string(), 200)]);
        let used = mem_used(500, &stats);
        assert_eq!(used, 300);
        assert!(close(mem_percent(used, 1000).unwrap(), 30.0));
    }

    #[test]
    fn mem_saturates_at_zero() {
        let stats = HashMap::from([("inactive_file".to_string(), 900)]);
        assert_eq!(mem_used(500, &stats), 0);
        assert_eq!(mem_used(500, &HashMap::new()), 500);
        assert_eq!(mem_percent(10, 0), None);
        assert_eq!(mem_percent(200, 100), Some(100.0));
    }
}
