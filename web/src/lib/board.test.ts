import { describe, expect, it } from 'vitest';
import { kindLabel, stockFor, STOCKS, summary, visibleHosts } from './board';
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
    const v = visibleHosts([hosts[1], hosts[0]], { query: '', errorsOnly: false, sort: 'name' }, of);
    expect(v.map((x) => x.host.name)).toEqual(['docker-main', 'win-test']);
  });
  it('errors only keeps boxes with errors', () => {
    const v = visibleHosts(hosts, { query: '', errorsOnly: true, sort: 'name' }, of);
    expect(v.map((x) => x.sources.map((s) => s.name))).toEqual([['media']]);
  });
  it('searches source, stack and guest names', () => {
    expect(visibleHosts(hosts, { query: 'WEB', errorsOnly: false, sort: 'name' }, of)[0].sources.map((s) => s.name)).toEqual(['web']);
    expect(visibleHosts(hosts, { query: 'win', errorsOnly: false, sort: 'name' }, of).map((x) => x.host.name)).toEqual(['win-test']);
  });
  it('sorts boxes by errors, most first', () => {
    const v = visibleHosts(hosts, { query: '', errorsOnly: false, sort: 'errors' }, of);
    expect(v[0].sources.map((s) => s.name)).toEqual(['media', 'web']);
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
