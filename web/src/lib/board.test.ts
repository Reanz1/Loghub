import { describe, expect, it } from 'vitest';
import {
  hiddenCounts,
  hiddenText,
  hostStale,
  isRemoved,
  isRunning,
  isStoppedContainer,
  isUpdatesLog,
  kindLabel,
  sourceStale,
  sourceTag,
  stockFor,
  STOCKS,
  summary,
  visibleHosts,
  visibleSources,
} from './board';
import type { Host, LogRow, Source } from './types';

const src = (id: number, name: string, extra: Partial<Source> = {}): Source => ({
  id,
  key: `k${id}`,
  name,
  kind: 'container',
  stack: null,
  logs_available: true,
  unavailable_reason: null,
  state: 'running',
  metrics: { cpu_pct: 1, cpu_docker_pct: 2, mem_pct: 5, ts_ms: 1 },
  ...extra,
});
const host = (id: string, extra: Partial<Host> = {}): Host => ({
  id,
  name: id,
  kind: 'qemu',
  node: 'pve1',
  vmid: 101,
  status: 'running',
  color_tag: null,
  metrics: { cpu_pct: 20, mem_pct: 40, origin: 'proxmox', ts_ms: 1 },
  collector: { id: 'c', online: true, version: null, cipher: null },
  sources: [],
  ...extra,
});
const line = (id: number, level: LogRow['level'], ts = 1000): LogRow => ({ id, ts_ms: ts, level, stream: 'stdout', text: 'x' });

describe('labels', () => {
  it('names the kind with its VMID', () => {
    expect(kindLabel({ kind: 'qemu', vmid: 101 })).toBe('VM 101');
    expect(kindLabel({ kind: 'lxc', vmid: 203 })).toBe('LXC 203');
    expect(kindLabel({ kind: 'standalone', vmid: null })).toBe('Host');
  });
  it('gives a stack one paper stock, white when there is none', () => {
    expect(stockFor(null)).toBe('white');
    expect(stockFor('media')).toBe(stockFor('media'));
    expect(STOCKS).toContain(stockFor('web'));
  });
});

describe('visibleHosts', () => {
  const lines = new Map<number, LogRow[]>([[2, [line(1, 'error')]]]);
  const of = (id: number) => lines.get(id);
  const hosts = [
    host('docker-main', { sources: [src(1, 'web'), src(2, 'media', { stack: 'media' })] }),
    host('win-test', { status: 'stopped', metrics: null }),
  ];
  it('keeps every tray with no filter, guests with boxes first', () => {
    const v = visibleHosts([hosts[1], hosts[0]], { query: '', errorsOnly: false, sort: 'name', hideStopped: false }, of);
    expect(v.map((x) => x.host.name)).toEqual(['docker-main', 'win-test']);
  });
  it('errors only keeps boxes with errors', () => {
    const v = visibleHosts(hosts, { query: '', errorsOnly: true, sort: 'name', hideStopped: false }, of);
    expect(v.map((x) => x.sources.map((s) => s.name))).toEqual([['media']]);
  });
  it('searches source, stack and guest names', () => {
    expect(visibleHosts(hosts, { query: 'WEB', errorsOnly: false, sort: 'name', hideStopped: false }, of)[0].sources.map((s) => s.name)).toEqual(['web']);
    expect(visibleHosts(hosts, { query: 'win', errorsOnly: false, sort: 'name', hideStopped: false }, of).map((x) => x.host.name)).toEqual(['win-test']);
  });
  it('puts running guests first and stopped ones last, even with boxes', () => {
    const v = visibleHosts(
      [host('a-stopped', { status: 'stopped', sources: [src(5, 'old')] }), host('z-idle'), host('m-boxes', { sources: [src(6, 'app')] })],
      { query: '', errorsOnly: false, sort: 'name', hideStopped: false },
      of,
    );
    expect(v.map((x) => x.host.name)).toEqual(['m-boxes', 'z-idle', 'a-stopped']);
  });
  it('puts running containers first and exited ones last, in every sort', () => {
    const busy = { cpu_pct: 1, cpu_docker_pct: 2, mem_pct: 90, ts_ms: 1 };
    const h = host('d', {
      sources: [src(7, 'a-exited', { state: 'exited', metrics: null }), src(8, 'b-up'), src(9, 'c-up', { metrics: busy })],
    });
    for (const sort of ['name', 'cpu', 'ram', 'errors'] as const) {
      const names = visibleHosts([h], { query: '', errorsOnly: false, sort, hideStopped: false }, of)[0].sources.map((s) => s.name);
      expect(names.at(-1)).toBe('a-exited');
    }
    const byRam = visibleHosts([h], { query: '', errorsOnly: false, sort: 'ram', hideStopped: false }, of)[0].sources.map((s) => s.name);
    expect(byRam).toEqual(['c-up', 'b-up', 'a-exited']);
  });
  it('puts update logs first, before running containers, in every sort', () => {
    const busy = { cpu_pct: 90, cpu_docker_pct: 2, mem_pct: 90, ts_ms: 1 };
    const upd = src(10, 'alpine updates', { kind: 'file', key: 'file:/var/log/alpine-updates.log', metrics: null });
    const h = host('d', { sources: [src(11, 'a-app', { metrics: busy }), upd, src(12, 'b-gone', { state: 'exited' })] });
    for (const sort of ['name', 'cpu', 'ram', 'errors'] as const) {
      const names = visibleHosts([h], { query: '', errorsOnly: false, sort, hideStopped: false }, of)[0].sources.map((s) => s.name);
      expect(names).toEqual(['alpine updates', 'a-app', 'b-gone']);
    }
  });
  it('tags update logs and keeps other file sources apart', () => {
    expect(isUpdatesLog({ kind: 'file', key: 'file:/var/log/proxmox-updates.log' })).toBe(true);
    expect(isUpdatesLog({ kind: 'file', key: 'file:/var/log/syslog' })).toBe(false);
    expect(isUpdatesLog({ kind: 'container', key: 'docker:x-updates.log' })).toBe(false);
    expect(sourceTag({ kind: 'file', key: 'file:/var/log/proxmox-updates.log', stack: null })).toBe('updates');
    expect(sourceTag({ kind: 'container', key: 'docker:web', stack: 'media' })).toBe('media');
  });
  it('sorts boxes by errors, most first', () => {
    const v = visibleHosts(hosts, { query: '', errorsOnly: false, sort: 'errors', hideStopped: false }, of);
    expect(v[0].sources.map((s) => s.name)).toEqual(['media', 'web']);
  });
});

describe('hiding stopped guests and containers', () => {
  const on = { query: '', errorsOnly: false, sort: 'name' as const, hideStopped: true };
  const off = { ...on, hideStopped: false };
  const none = () => undefined;
  const upd = src(20, 'debian updates', { kind: 'file', key: 'file:/var/log/debian-updates.log', state: 'unknown', metrics: null });
  const docker = host('docker-main', {
    sources: [
      src(21, 'web'),
      src(22, 'old-job', { state: 'exited' }),
      src(23, 'never-run', { state: 'created' }),
      src(24, 'loop', { state: 'restarting' }),
      src(25, 'frozen', { state: 'paused' }),
      src(26, 'lost', { state: 'unknown' }),
      upd,
    ],
  });
  const names = (h: Host, f = on) => visibleSources(h, f, none).map((s) => s.name);

  it('counts only exited and created containers as stopped', () => {
    expect(isStoppedContainer({ kind: 'container', state: 'exited' })).toBe(true);
    expect(isStoppedContainer({ kind: 'container', state: 'created' })).toBe(true);
    for (const state of ['running', 'restarting', 'paused', 'unknown'] as const) {
      expect(isStoppedContainer({ kind: 'container', state })).toBe(false);
    }
    expect(isStoppedContainer({ kind: 'file', state: 'exited' })).toBe(false);
    expect(isStoppedContainer({ kind: 'journal', state: 'created' })).toBe(false);
  });
  it('drops exited and created containers, never update logs, restarting or paused ones', () => {
    expect(names(docker)).toEqual(['debian updates', 'web', 'frozen', 'loop', 'lost']);
    expect(names(docker, off)).toEqual(['debian updates', 'web', 'frozen', 'loop', 'lost', 'never-run', 'old-job']);
  });
  it('drops guests that are not running, removed ones too', () => {
    const hosts = [
      docker,
      host('stopped-vm', { status: 'stopped', metrics: null, sources: [src(30, 'x')] }),
      host('gone-lxc', { kind: 'lxc', status: 'removed', metrics: null }),
    ];
    expect(visibleHosts(hosts, on, none).map((r) => r.host.name)).toEqual(['docker-main']);
    expect(visibleHosts(hosts, off, none).map((r) => r.host.name)).toEqual(['docker-main', 'stopped-vm', 'gone-lxc']);
  });
  it('keeps a standalone host while its collector is online', () => {
    const lone = host('lone', { kind: 'standalone', status: null, vmid: null, metrics: null });
    expect(visibleHosts([lone], on, none).map((r) => r.host.name)).toEqual(['lone']);
  });
  it('keeps the tray of a running guest whose containers are all stopped, and counts them', () => {
    const idle = host('idle', { sources: [src(40, 'a', { state: 'exited' }), src(41, 'b', { state: 'created' })] });
    const [row] = visibleHosts([idle], on, none);
    expect(row.sources).toEqual([]);
    expect(row.stoppedHidden).toBe(2);
    expect(row.stoppedHidden).toBe(row.host.sources.length);
  });
  it('carries how many containers were hidden for being stopped, 0 when the option is off', () => {
    expect(visibleHosts([docker], on, none)[0].stoppedHidden).toBe(2);
    expect(visibleHosts([docker], off, none)[0].stoppedHidden).toBe(0);
  });
  it('counts only stopped containers that passed the search and "Errors only"', () => {
    // A guest-name hit keeps every box, so both stopped ones count.
    expect(visibleHosts([docker], { ...on, query: 'docker' }, none).map((r) => r.stoppedHidden)).toEqual([2]);
    // A box-name hit that is itself stopped leaves nothing to show: no tray.
    expect(visibleHosts([docker], { ...on, query: 'old' }, none)).toEqual([]);
    // One stopped container has errors, the other has none: only the first counts.
    const lines = new Map<number, LogRow[]>([[21, [line(1, 'error')]], [22, [line(2, 'error')]]]);
    const errs = visibleHosts([docker], { ...on, errorsOnly: true }, (id) => lines.get(id));
    expect(errs.map((r) => r.sources.map((s) => s.name))).toEqual([['web']]);
    expect(errs.map((r) => r.stoppedHidden)).toEqual([1]);
  });
  it('with the option off changes nothing', () => {
    const hosts = [docker, host('stopped-vm', { status: 'stopped', metrics: null, sources: [src(30, 'x', { state: 'exited' })] })];
    const rows = visibleHosts(hosts, off, none);
    expect(rows.map((r) => r.sources.length)).toEqual([7, 1]);
    expect(rows.every((r) => r.stoppedHidden === 0)).toBe(true);
  });

  it('counts hidden guests, and stopped containers on running guests only', () => {
    const hosts = [
      docker,
      host('stopped-vm', { status: 'stopped', metrics: null, sources: [src(30, 'x', { state: 'exited' })] }),
      host('gone-lxc', { kind: 'lxc', status: 'removed', metrics: null }),
    ];
    expect(hiddenCounts(hosts)).toEqual({ guests: 2, containers: 2 });
    expect(hiddenCounts([])).toEqual({ guests: 0, containers: 0 });
  });
  it('says what is hidden', () => {
    expect(hiddenText({ guests: 0, containers: 0 })).toBe('');
    expect(hiddenText({ guests: 2, containers: 5 })).toBe('2 stopped guests and 5 stopped containers are hidden.');
    expect(hiddenText({ guests: 1, containers: 1 })).toBe('1 stopped guest and 1 stopped container are hidden.');
    expect(hiddenText({ guests: 1, containers: 0 })).toBe('1 stopped guest is hidden.');
    expect(hiddenText({ guests: 0, containers: 3 })).toBe('3 stopped containers are hidden.');
    expect(hiddenText({ guests: 0, containers: 1 })).toBe('1 stopped container is hidden.');
  });
});

describe('summary', () => {
  it('leads with the worst finding', () => {
    const hosts = [
      host('docker-main', { metrics: { cpu_pct: 93, mem_pct: 40, origin: 'collector', ts_ms: 1 } }),
      host('win-test', { status: 'stopped', metrics: null, collector: null }),
    ];
    expect(summary(hosts, () => undefined)).toBe('docker-main is at 93% CPU, and win-test is stopped.');
  });
  it('joins CPU and RAM of one guest into one finding', () => {
    const hosts = [host('docker-main', { metrics: { cpu_pct: 100, mem_pct: 81, origin: 'collector', ts_ms: 1 } })];
    expect(summary(hosts, () => undefined)).toBe('docker-main is at 100% CPU and 81% RAM.');
  });
  it('counts recent errors and the rest', () => {
    const hosts = [
      host('a', { sources: [src(1, 'media')], collector: { id: 'c', online: false, version: null, cipher: null } }),
      host('b', { status: 'stopped' }),
      host('c', { status: 'paused' }),
    ];
    const s = summary(hosts, () => [line(1, 'error', 1000), line(2, 'error', 1000)], 2000);
    expect(s).toBe('b is stopped, and c is paused. 2 more things need a look.');
  });
  it('says when all is well', () => {
    expect(summary([host('a')], () => [])).toBe('1 guest, all running, no recent errors.');
    expect(summary([], () => [])).toBe('No guests yet.');
  });
});

describe('standalone hosts', () => {
  // Shaped like GET /api/v1/dashboard for a host added with "Add collector".
  const standalone = (status: string | null, online: boolean): Host =>
    JSON.parse(
      JSON.stringify({
        id: 'h1',
        name: 'nas',
        kind: 'standalone',
        node: null,
        vmid: null,
        status,
        color_tag: null,
        metrics: { cpu_pct: 12, mem_pct: 34, origin: 'collector', ts_ms: 1, stale: false },
        collector: { id: 'c1', online, version: '0.1.0', cipher: 'TLS13_AES_256_GCM_SHA384' },
        sources: [],
      }),
    );
  it('show gauges, not a stopped tray', () => {
    expect(isRunning(standalone(null, true))).toBe(true);
    expect(isRunning(standalone(null, false))).toBe(true);
    // Older hubs sent "unknown": running while the collector is online.
    expect(isRunning(standalone('unknown', true))).toBe(true);
    expect(summary([standalone('unknown', true)], () => [])).toBe('1 guest, all running, no recent errors.');
    expect(summary([standalone(null, true)], () => [])).toBe('1 guest, all running, no recent errors.');
  });
  it('a Proxmox guest still follows its status', () => {
    expect(isRunning(host('vm', { status: 'stopped' }))).toBe(false);
    expect(isRunning(host('vm', { status: 'unknown' }))).toBe(false);
  });
});

describe('removed guests', () => {
  it('are not running, are marked removed, and say so', () => {
    const h = host('old-vm', { status: 'removed', metrics: null, collector: null });
    expect(isRunning(h)).toBe(false);
    expect(isRemoved(h)).toBe(true);
    expect(isRemoved(host('vm'))).toBe(false);
    expect(summary([h], () => [])).toBe('old-vm was removed from Proxmox.');
  });
});

describe('stale figures', () => {
  const m = (stale: boolean, origin: 'collector' | 'proxmox' = 'collector') => ({
    cpu_pct: 5,
    mem_pct: 6,
    origin,
    ts_ms: 1,
    stale,
  });
  const online = { id: 'c', online: true, version: null, cipher: null };
  const offline = { ...online, online: false };
  it('follow the hub flag', () => {
    expect(hostStale(host('a', { metrics: m(true), collector: online }))).toBe(true);
    expect(hostStale(host('a', { metrics: m(false), collector: online }))).toBe(false);
  });
  it('collector figures are stale once the collector is offline', () => {
    expect(hostStale(host('a', { metrics: m(false), collector: offline }))).toBe(true);
    // Proxmox figures do not depend on the collector.
    expect(hostStale(host('a', { metrics: m(false, 'proxmox'), collector: offline }))).toBe(false);
    const s = src(1, 'web');
    expect(sourceStale(host('a', { collector: online }), s)).toBe(false);
    expect(sourceStale(host('a', { collector: offline }), s)).toBe(true);
    expect(sourceStale(host('a', { collector: online }), { metrics: { ...s.metrics!, stale: true } })).toBe(true);
    expect(sourceStale(host('a', { collector: offline }), { metrics: null })).toBe(false);
  });
});
