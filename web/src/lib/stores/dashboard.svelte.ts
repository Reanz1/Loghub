import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { errorText } from '../format';
import { ApiError, apiFetch } from '../api';
import { LiveClient, liveUrl, type LiveOptions } from '../live';
import type { DashboardResponse, Host, LinesMsg, LogRow, MetricsMsg, Source } from '../types';

export const LINE_CAP = 200;
const HISTORY_LIMIT = 50;

export class Dashboard {
  hosts = $state<Host[]>([]);
  loaded = $state(false);
  /** Sources whose first history fetch has settled (ok or not): no lines then really means none. */
  historySettled = new SvelteSet<number>();
  error = $state<string | null>(null);
  connected = $state(false);
  linesBySource = new SvelteMap<number, LogRow[]>();
  /** Lines the hub stored but did not send live (rate limit), per source. */
  skippedBySource = new SvelteMap<number, number>();
  /** Bumped on every resync after the first open; open sheets refetch their page. */
  resyncs = $state(0);

  private live: LiveClient | null = null;
  private historyLoaded = new Set<number>();
  private refreshing: Promise<void> | null = null;
  private again = false;
  private synced = false;

  /** Appends new lines (ids above the newest held), keeping the newest 200. */
  applyLines(msg: LinesMsg): void {
    if (msg.skipped > 0) {
      this.skippedBySource.set(msg.source, (this.skippedBySource.get(msg.source) ?? 0) + msg.skipped);
    }
    this.merge(msg.source, msg.lines);
  }

  /** Forgets the skipped count once the full log has been reloaded. */
  clearSkipped(source: number): void {
    this.skippedBySource.delete(source);
  }

  private merge(source: number, incoming: LogRow[]): void {
    const cur = this.linesBySource.get(source) ?? [];
    const seen = new Set(cur.map((l) => l.id));
    const add = incoming.filter((l) => !seen.has(l.id));
    if (add.length === 0) return;
    const next = [...cur, ...add].sort((a, b) => a.id - b.id);
    this.linesBySource.set(source, next.length > LINE_CAP ? next.slice(-LINE_CAP) : next);
  }

  /** Merges pushed figures into the hosts they name; others stay as they are. */
  applyMetrics(msg: MetricsMsg): void {
    const sourceMetrics = msg.sources ?? {};
    const hostMetrics = msg.hosts ?? {};
    for (const h of this.hosts) {
      const hm = hostMetrics[h.id];
      if (hm) h.metrics = hm;
      for (const s of h.sources) {
        const sm = sourceMetrics[String(s.id)];
        if (sm) s.metrics = sm;
      }
    }
  }

  /** Reloads the inventory; calls arriving mid-flight trigger one more run. */
  refresh(): Promise<void> {
    if (this.refreshing) {
      this.again = true;
      return this.refreshing;
    }
    this.refreshing = (async () => {
      try {
        do {
          this.again = false;
          await this.load();
        } while (this.again);
      } finally {
        this.refreshing = null;
      }
    })();
    return this.refreshing;
  }

  private async load(): Promise<void> {
    try {
      const res = await apiFetch<DashboardResponse>('/api/v1/dashboard');
      this.hosts = res.hosts;
      this.loaded = true;
      this.error = null;
    } catch (e) {
      this.error = e instanceof ApiError ? errorText(e.code) : 'Cannot reach the hub.';
      return;
    }
    const sources = this.hosts.flatMap((h) => h.sources);
    this.live?.subscribe(sources.map((s) => s.id));
    await Promise.all(
      sources
        .filter((s) => s.logs_available && !this.historyLoaded.has(s.id))
        .map(async (s) => {
          try {
            const r = await apiFetch<{ lines: LogRow[] }>(
              `/api/v1/sources/${s.id}/logs?limit=${HISTORY_LIMIT}`,
            );
            this.historyLoaded.add(s.id);
            this.merge(s.id, r.lines);
          } catch {
            /* history is best effort; live lines still arrive */
          } finally {
            this.historySettled.add(s.id);
          }
        }),
    );
  }

  /**
   * Socket (re)opened or the hub asked for a resync. After the first time,
   * lines may have been missed: refetch the recent history of every source
   * (merge drops duplicates) and tell open sheets to refetch theirs.
   */
  private resync(): void {
    if (this.synced) {
      this.historyLoaded.clear();
      this.resyncs++;
    }
    this.synced = true;
    void this.refresh();
  }

  start(url: string = liveUrl(), opts: LiveOptions = {}): void {
    this.stop();
    this.synced = false;
    this.live = new LiveClient(url, {
      onLines: (m) => this.applyLines(m),
      onMetrics: (m) => this.applyMetrics(m),
      onInventoryChanged: () => void this.refresh(),
      onResync: () => this.resync(),
      onStatus: (c) => (this.connected = c),
    }, opts);
  }

  stop(): void {
    this.live?.close();
    this.live = null;
    this.connected = false;
  }

  /** True once a source's lines can be trusted to say whether it has logs. */
  logsKnown(s: Pick<Source, 'id' | 'logs_available'>): boolean {
    return !s.logs_available || this.historySettled.has(s.id);
  }

  reset(): void {
    this.stop();
    this.hosts = [];
    this.loaded = false;
    this.historySettled.clear();
    this.linesBySource.clear();
    this.skippedBySource.clear();
    this.historyLoaded.clear();
  }
}

export const dashboard = new Dashboard();
