import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Dashboard } from './stores/dashboard.svelte';
import { FakeWebSocket, installFakeFetch, installFakeWebSocket } from './testutil';
import type { Host, LogRow } from './types';

const host = (id: string, sources: number[] = []): Host => ({
  id,
  name: id,
  kind: 'standalone',
  node: null,
  vmid: null,
  status: null,
  color_tag: null,
  metrics: { cpu_pct: 1, mem_pct: 1, origin: 'collector', ts_ms: 1 },
  collector: null,
  sources: sources.map((s) => ({
    id: s,
    key: `k${s}`,
    name: `s${s}`,
    kind: 'container',
    stack: null,
    logs_available: true,
    unavailable_reason: null,
    state: 'running',
    metrics: null,
  })),
});
const row = (id: number): LogRow => ({ id, ts_ms: id, level: 'info', stream: 'stdout', text: `l${id}` });

let hosts: Host[];
let calls: ReturnType<typeof installFakeFetch>;
beforeEach(() => {
  hosts = [host('a', [1]), host('b', [2])];
  installFakeWebSocket();
  calls = installFakeFetch((url) =>
    url.startsWith('/api/v1/dashboard') ? [200, { hosts }] : [200, { lines: [] }],
  );
});
afterEach(() => vi.unstubAllGlobals());

const dashboardCalls = () => calls.filter((c) => c.url === '/api/v1/dashboard').length;

describe('Dashboard store', () => {
  it('ring_buffer_caps_at_200', () => {
    const d = new Dashboard();
    d.applyLines({ type: 'lines', source: 1, lines: Array.from({ length: 250 }, (_, i) => row(i + 1)), skipped: 0 });
    d.applyLines({ type: 'lines', source: 1, lines: [row(251), row(252)], skipped: 0 });
    const got = d.linesBySource.get(1)!;
    expect(got.length).toBe(200);
    expect(got[0].id).toBe(53);
    expect(got.at(-1)!.id).toBe(252);
  });

  it('ignores duplicate line ids', () => {
    const d = new Dashboard();
    d.applyLines({ type: 'lines', source: 1, lines: [row(1), row(2)], skipped: 0 });
    d.applyLines({ type: 'lines', source: 1, lines: [row(2), row(3)], skipped: 0 });
    expect(d.linesBySource.get(1)!.map((l) => l.id)).toEqual([1, 2, 3]);
  });

  it('metrics_merge_keeps_other_hosts', async () => {
    const d = new Dashboard();
    await d.refresh();
    d.applyMetrics({
      type: 'metrics',
      hosts: { a: { cpu_pct: 50, mem_pct: 60, origin: 'collector', ts_ms: 9 } },
      sources: { '1': { cpu_pct: 5, cpu_docker_pct: 4, mem_pct: 3, ts_ms: 9 } },
    });
    expect(d.hosts[0].metrics?.cpu_pct).toBe(50);
    expect(d.hosts[1].metrics?.cpu_pct).toBe(1);
    expect(d.hosts[0].sources[0].metrics?.mem_pct).toBe(3);
    expect(d.hosts[1].sources[0].metrics).toBeNull();
  });

  it('resync_triggers_refresh', async () => {
    const d = new Dashboard();
    d.start('wss://x/api/v1/live');
    const ws = FakeWebSocket.instances[0];
    ws.open();
    await vi.waitFor(() => expect(dashboardCalls()).toBe(1));
    ws.receive({ type: 'resync' });
    await vi.waitFor(() => expect(dashboardCalls()).toBe(2));
    ws.receive({ type: 'inventory_changed' });
    await vi.waitFor(() => expect(dashboardCalls()).toBe(3));
    // subscription covers every source
    await vi.waitFor(() => expect(ws.sent.at(-1)).toBe(JSON.stringify({ subscribe: [1, 2] })));
    d.stop();
  });

  it('history_only_for_sources_without_lines', async () => {
    const d = new Dashboard();
    await d.refresh();
    await d.refresh();
    const logCalls = () => calls.filter((c) => c.url.includes('/logs')).length;
    expect(logCalls()).toBe(2); // one per source, not per refresh
    hosts = [...hosts, host('c', [3])];
    await d.refresh();
    expect(logCalls()).toBe(3);
  });

  it('refills history for every subscribed source after a reopen', async () => {
    vi.useFakeTimers();
    try {
      // The hub has stored lines 1-3 of source 1 and 7 of source 2.
      calls = installFakeFetch((url) => {
        if (url.startsWith('/api/v1/dashboard')) return [200, { hosts }];
        if (url.startsWith('/api/v1/sources/1/')) return [200, { lines: [row(1), row(2), row(3)] }];
        return [200, { lines: [row(7)] }];
      });
      const logCalls = () => calls.filter((c) => c.url.includes('/logs')).length;
      const d = new Dashboard();
      d.start('wss://x/api/v1/live');
      FakeWebSocket.instances[0].open();
      await vi.waitFor(() => expect(logCalls()).toBe(2));
      const before = d.resyncs;
      // A line arrives live, then the socket drops and comes back.
      d.applyLines({ type: 'lines', source: 1, lines: [row(4)], skipped: 0 });
      FakeWebSocket.instances[0].drop();
      await vi.advanceTimersByTimeAsync(1000);
      FakeWebSocket.instances[1].open();
      await vi.waitFor(() => expect(logCalls()).toBe(4));
      await vi.waitFor(() => expect(d.linesBySource.get(1)!.map((l) => l.id)).toEqual([1, 2, 3, 4]));
      expect(d.linesBySource.get(2)!.map((l) => l.id)).toEqual([7]);
      // Open sheets are told to refetch their page.
      expect(d.resyncs).toBe(before + 1);
      // A resync message refills too.
      FakeWebSocket.instances[1].receive({ type: 'resync' });
      await vi.waitFor(() => expect(logCalls()).toBe(6));
      expect(d.linesBySource.get(1)!.map((l) => l.id)).toEqual([1, 2, 3, 4]);
      d.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('logs_known_per_source_once_its_history_settles_and_resets', async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    const fetchMock = vi.fn(async (url: string) => {
      if (url.startsWith('/api/v1/dashboard')) return new Response(JSON.stringify({ hosts }));
      await gate;
      return new Response(JSON.stringify({ lines: [] }));
    });
    vi.stubGlobal('fetch', fetchMock);
    const d = new Dashboard();
    const pending = d.refresh();
    await vi.waitFor(() => expect(d.loaded).toBe(true));
    const all = d.hosts.flatMap((h) => h.sources);
    const readable = all.filter((s) => s.logs_available);
    expect(readable.length).toBeGreaterThan(0);
    expect(readable.some((s) => d.logsKnown(s))).toBe(false); // hosts are in, history is not
    expect(d.logsKnown({ id: -1, logs_available: false })).toBe(true); // unreadable: nothing to wait for
    release();
    await pending;
    expect(all.every((s) => d.logsKnown(s))).toBe(true);
    d.reset();
    expect(readable.some((s) => d.logsKnown(s))).toBe(false);
  });

  it('logs_known_even_when_a_history_fetch_fails', async () => {
    calls = installFakeFetch((url) => (url.startsWith('/api/v1/dashboard') ? [200, { hosts }] : [500, { error: 'boom' }]));
    const d = new Dashboard();
    await d.refresh();
    expect(d.hosts.flatMap((h) => h.sources).every((s) => d.logsKnown(s))).toBe(true);
  });

  it('load error uses errorText', async () => {
    calls = installFakeFetch(() => [500, { error: 'boom' }]);
    const d = new Dashboard();
    await d.refresh();
    expect(d.error).toBe('Request failed (boom).');
  });
});

describe('skipped lines', () => {
  it('adds up skipped counts per source and clears them', () => {
    const d = new Dashboard();
    d.applyLines({ type: 'lines', source: 1, lines: [row(1)], skipped: 3 });
    d.applyLines({ type: 'lines', source: 1, lines: [], skipped: 2 });
    d.applyLines({ type: 'lines', source: 2, lines: [row(5)], skipped: 0 });
    expect(d.skippedBySource.get(1)).toBe(5);
    expect(d.skippedBySource.has(2)).toBe(false);
    d.clearSkipped(1);
    expect(d.skippedBySource.has(1)).toBe(false);
  });
});
