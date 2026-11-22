//! Per-container CPU and memory sampling from one-shot Docker stats.

use std::collections::HashMap;
use std::time::Duration;

use bollard::Docker;
use bollard::models::ContainerStatsResponse;
use bollard::query_parameters::StatsOptionsBuilder;
use futures_util::StreamExt;
use futures_util::future::join_all;
use loghub_proto::ContainerMetrics;

use crate::now_ms;
use crate::stats::{CpuSample, cpu_percent, mem_percent, mem_used};

const STATS_TIMEOUT: Duration = Duration::from_secs(5);

/// Sample every `(key, id)` concurrently. Containers without a previous CPU
/// sample in `prev_cpu` (keyed by id) are left out this round.
pub(super) async fn sample(
    docker: &Docker,
    running: Vec<(String, String)>,
    prev_cpu: &mut HashMap<String, CpuSample>,
) -> Vec<ContainerMetrics> {
    let fetches = running.iter().map(|(_, id)| fetch(docker, id));
    let results = join_all(fetches).await;
    let ts_ms = now_ms();
    running
        .into_iter()
        .zip(results)
        .filter_map(|((key, id), stats)| metric(key, id, &stats?, ts_ms, prev_cpu))
        .collect()
}

async fn fetch(docker: &Docker, id: &str) -> Option<ContainerStatsResponse> {
    let opts = StatsOptionsBuilder::default()
        .stream(false)
        .one_shot(true)
        .build();
    let mut stream = docker.stats(id, Some(opts));
    match tokio::time::timeout(STATS_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(s))) => Some(s),
        Ok(Some(Err(e))) => {
            tracing::debug!(container = id, error = %e, "stats failed");
            None
        }
        Ok(None) => None,
        Err(_) => {
            tracing::debug!(container = id, "stats timed out");
            None
        }
    }
}

/// Figures for one container; `None` until a previous CPU sample exists.
fn metric(
    key: String,
    id: String,
    s: &ContainerStatsResponse,
    ts_ms: i64,
    prev_cpu: &mut HashMap<String, CpuSample>,
) -> Option<ContainerMetrics> {
    let cpu = s.cpu_stats.as_ref()?;
    let usage = cpu.cpu_usage.as_ref()?;
    let sample = CpuSample {
        total_usage: usage.total_usage?,
        system_usage: cpu.system_cpu_usage,
        online_cpus: cpu.online_cpus,
        percpu_len: usage.percpu_usage.as_ref().map(|v| v.len() as u32),
    };
    let prev = prev_cpu.insert(id, sample)?;
    let (cpu_pct, cpu_docker_pct) = cpu_percent(&sample, &prev)?;
    let mem = s.memory_stats.as_ref()?;
    let (usage, limit) = (mem.usage?, mem.limit?);
    let used = mem.stats.as_ref().map_or(usage, |st| mem_used(usage, st));
    Some(ContainerMetrics {
        source: key,
        ts_ms,
        cpu_pct,
        cpu_docker_pct,
        mem_pct: mem_percent(used, limit)?,
        mem_used_bytes: used,
        mem_limit_bytes: limit,
    })
}
