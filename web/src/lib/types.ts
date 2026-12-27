export type Level = 'error' | 'warn' | 'info' | 'debug' | 'unknown';
export interface LogRow {
  id: number;
  ts_ms: number;
  level: Level;
  stream: string;
  text: string;
}
export interface HostMetrics {
  cpu_pct: number;
  mem_pct: number;
  origin: 'collector' | 'proxmox';
  ts_ms: number;
  /** Set by the dashboard API when the sample is 30 s old or more. */
  stale?: boolean;
}
export interface SourceMetrics {
  cpu_pct: number;
  cpu_docker_pct: number;
  mem_pct: number;
  ts_ms: number;
  /** Set by the dashboard API when the sample is 30 s old or more. */
  stale?: boolean;
}
export interface Source {
  id: number;
  key: string;
  name: string;
  kind: 'container' | 'journal' | 'file';
  stack: string | null;
  logs_available: boolean;
  unavailable_reason: string | null;
  state: 'running' | 'exited' | 'restarting' | 'paused' | 'created' | 'unknown';
  metrics: SourceMetrics | null;
}
export interface CollectorSummary {
  id: string;
  online: boolean;
  version: string | null;
  cipher: string | null;
}
export interface Host {
  id: string;
  name: string;
  kind: 'qemu' | 'lxc' | 'standalone';
  node: string | null;
  vmid: number | null;
  status: string | null;
  color_tag: string | null;
  metrics: HostMetrics | null;
  collector: CollectorSummary | null;
  sources: Source[];
}
export interface DashboardResponse {
  hosts: Host[];
}
export interface LinesMsg {
  type: 'lines';
  source: number;
  lines: LogRow[];
  skipped: number;
}
export interface MetricsMsg {
  type: 'metrics';
  hosts: Record<string, HostMetrics>;
  sources: Record<string, SourceMetrics>;
}
export type LinkState = 'connecting' | 'connected' | 'unreachable' | 'handshake_failed' | 'cert_changed' | 'rejected';
export interface CollectorRow {
  id: string;
  host_id: string;
  host_name: string | null;
  online: boolean;
  version: string | null;
  cipher: string | null;
  last_seen_ms: number | null;
  mode: 'dial' | 'listen';
  address: string | null;
  peer_fingerprint: string | null;
  link: { state: LinkState; detail: string; since_ms: number } | null;
}
export interface EnrolResponse {
  collector_id: string;
  host_id: string;
  token: string;
  fingerprint: string;
  hub_url: string;
  mode: 'dial' | 'listen';
  address: string | null;
  allow_from: string | null;
  commands: { systemd: string; openrc: string; docker_compose: string };
}
export interface ProxmoxStatus {
  ok: boolean;
  last_error: string | null;
  last_ok_ms: number | null;
}
export interface ProxmoxSettings {
  base_url: string | null;
  token_id: string | null;
  token_secret_set: boolean;
  fingerprint: string | null;
  /** Outcome of the last poll; null before the first one. */
  status: ProxmoxStatus | null;
}
export type NotifyService = 'ntfy' | 'gotify';
/** The hub never returns the token, only whether one is stored. */
export interface NotificationSettings {
  enabled: boolean;
  service: NotifyService;
  url: string;
  topic: string;
  token_set: boolean;
  fingerprint: string | null;
  quiet_secs: number;
  os_updates: boolean;
  container_updates: boolean;
}
export interface ProxmoxDisconnectResult {
  hosts_removed: number;
  hosts_detached: number;
}
export interface ProxmoxTestResult {
  ok: boolean;
  fingerprint_seen: string | null;
  guests_found: number | null;
  error: string | null;
}
export type Strength = 'auto' | 'aes256' | 'chacha20' | 'aes128';
