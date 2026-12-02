/** Pure helpers behind the dashboard: labels, filtering, sorting, the summary line. */
import { health } from './health';
import type { Host, LogRow, Source } from './types';
import { plural } from './words';

export type SortKey = 'name' | 'cpu' | 'ram' | 'errors';
export interface Filters {
  query: string;
  errorsOnly: boolean;
  sort: SortKey;
  /** Keep stopped and removed guests, and exited containers, off the board. */
  hideStopped: boolean;
}
export type LinesOf = (sourceId: number) => LogRow[] | undefined;

/** Paper stocks a box can be made of; picked from its stack so a stack shares one. */
export const STOCKS = ['white', 'sky', 'mint', 'butter', 'rose'] as const;
export type Stock = (typeof STOCKS)[number];

export function stockFor(key: string | null | undefined): Stock {
  if (!key) return 'white';
  let h = 0;
  for (const ch of key) h = (h * 33 + ch.charCodeAt(0)) >>> 0;
  return STOCKS[1 + (h % (STOCKS.length - 1))];
}

/** "VM 101", "LXC 203" or "Host". */
export function kindLabel(h: Pick<Host, 'kind' | 'vmid'>): string {
  if (h.kind === 'qemu') return h.vmid != null ? `VM ${h.vmid}` : 'VM';
  if (h.kind === 'lxc') return h.vmid != null ? `LXC ${h.vmid}` : 'LXC';
  return 'Host';
}

/**
 * True unless Proxmox says the guest is not running. A standalone host has
 * no inventory (status null); older hubs sent "unknown", which counts as
 * running while its collector is online.
 */
export function isRunning(h: Pick<Host, 'status' | 'kind' | 'collector'>): boolean {
  if (h.status == null || h.status === 'running') return true;
  return h.kind === 'standalone' && h.collector?.online === true;
}

/** The guest was deleted in Proxmox: the last poll no longer lists it. */
export const isRemoved = (h: Pick<Host, 'status'>): boolean => h.status === 'removed';

/** Host figures to dim: flagged old by the hub, or from a collector that is offline. */
export function hostStale(h: Pick<Host, 'metrics' | 'collector'>): boolean {
  const m = h.metrics;
  if (!m) return false;
  return m.stale === true || (m.origin === 'collector' && h.collector?.online !== true);
}

/** Container figures always come from the collector. */
export function sourceStale(h: Pick<Host, 'collector'>, s: Pick<Source, 'metrics'>): boolean {
  const m = s.metrics;
  if (!m) return false;
  return m.stale === true || h.collector?.online !== true;
}

export function collectorLabel(h: Pick<Host, 'collector'>): string {
  if (!h.collector) return 'no collector';
  return h.collector.online ? 'collector online' : 'collector offline';
}

/** An OS update log (`/var/log/<os>-updates.log`) followed as a file source. */
export const isUpdatesLog = (s: Pick<Source, 'kind' | 'key'>): boolean =>
  s.kind === 'file' && s.key.endsWith('-updates.log');

/**
 * An exited or never-started container. Restarting, paused and unknown ones
 * are not stopped: a restart loop is a problem to see.
 */
export const isStoppedContainer = (s: Pick<Source, 'kind' | 'state'>): boolean =>
  s.kind === 'container' && (s.state === 'exited' || s.state === 'created');

/** The tag a box shows: "updates" for an update log, else its stack. */
export const sourceTag = (s: Pick<Source, 'kind' | 'key' | 'stack'>): string | null =>
  isUpdatesLog(s) ? 'updates' : s.stack;

/** What a box and its sheet say when the logs cannot be read. */
export const unavailableText = (s: Pick<Source, 'unavailable_reason'>): string =>
  `logs unavailable: ${s.unavailable_reason ?? 'unknown reason'}`;

export const errorCount = (lines: LogRow[] | undefined): number =>
  lines ? lines.reduce((n, l) => n + (l.level === 'error' ? 1 : 0), 0) : 0;

const byName = (a: { name: string }, b: { name: string }) =>
  a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });

function sourceKey(s: Source, sort: SortKey, linesOf: LinesOf): number {
  if (sort === 'cpu') return s.metrics?.cpu_pct ?? -1;
  if (sort === 'ram') return s.metrics?.mem_pct ?? -1;
  if (sort === 'errors') return errorCount(linesOf(s.id));
  return 0;
}

/** True when the source matches the search and "Errors only", before the stopped rule. */
function matchesFilters(host: Host, s: Source, f: Filters, linesOf: LinesOf): boolean {
  const q = f.query.trim().toLowerCase();
  const hostHit = q !== '' && host.name.toLowerCase().includes(q);
  if (q && !hostHit && !s.name.toLowerCase().includes(q) && !(s.stack ?? '').toLowerCase().includes(q)) {
    return false;
  }
  return !f.errorsOnly || errorCount(linesOf(s.id)) > 0;
}

/** The sources of `host` that pass the filters, in the chosen order. */
export function visibleSources(host: Host, f: Filters, linesOf: LinesOf): Source[] {
  let list = host.sources.filter((s) => matchesFilters(host, s, f, linesOf) && !(f.hideStopped && isStoppedContainer(s)));
  // Update logs always first, then running containers, exited and other
  // stopped ones last; within each, the chosen order.
  list = [...list].sort(
    (a, b) =>
      Number(isUpdatesLog(b)) - Number(isUpdatesLog(a)) ||
      Number(b.state === 'running') - Number(a.state === 'running') ||
      (f.sort === 'name' ? 0 : sourceKey(b, f.sort, linesOf) - sourceKey(a, f.sort, linesOf)) ||
      byName(a, b),
  );
  return list;
}

/** A tray to show, its visible sources, and how many sources the stopped rule alone hid. */
export interface TrayRow {
  host: Host;
  sources: Source[];
  stoppedHidden: number;
}

/**
 * Hosts to show as trays, with their visible sources. Filters hide trays with
 * nothing left. Hiding stopped drops guests that are not running, but a
 * running guest whose containers are all stopped keeps its tray.
 */
export function visibleHosts(hosts: Host[], f: Filters, linesOf: LinesOf): TrayRow[] {
  const q = f.query.trim().toLowerCase();
  const filtering = q !== '' || f.errorsOnly;
  const rows = hosts
    .filter((host) => !f.hideStopped || isRunning(host))
    .map((host) => ({
      host,
      sources: visibleSources(host, f, linesOf),
      // Dropped only for being stopped: they passed the search and "Errors only".
      stoppedHidden: f.hideStopped
        ? host.sources.filter((s) => isStoppedContainer(s) && matchesFilters(host, s, f, linesOf)).length
        : 0,
    }))
    .filter(({ host, sources }) => !filtering || sources.length > 0 || (q !== '' && !f.errorsOnly && host.name.toLowerCase().includes(q)));
  const key = (h: Host, sources: Source[]) => {
    if (f.sort === 'cpu') return h.metrics?.cpu_pct ?? -1;
    if (f.sort === 'ram') return h.metrics?.mem_pct ?? -1;
    if (f.sort === 'errors') return sources.reduce((n, s) => n + errorCount(linesOf(s.id)), 0);
    return 0;
  };
  // Running guests first, stopped ones last; then guests with log boxes
  // before the rest; within each, the chosen order.
  return rows.sort(
    (a, b) =>
      Number(isRunning(b.host)) - Number(isRunning(a.host)) ||
      Number(b.host.sources.length > 0) - Number(a.host.sources.length > 0) ||
      (f.sort === 'name' ? 0 : key(b.host, b.sources) - key(a.host, a.sources)) ||
      byName(a.host, b.host),
  );
}

/** What the stopped rule hides, whatever the search says: guests not running, and stopped containers on running guests. */
export function hiddenCounts(hosts: Host[]): { guests: number; containers: number } {
  let guests = 0;
  let containers = 0;
  for (const h of hosts) {
    if (!isRunning(h)) guests++;
    else containers += h.sources.filter(isStoppedContainer).length;
  }
  return { guests, containers };
}

/** "2 stopped guests and 5 stopped containers are hidden."; '' when nothing is hidden. */
export function hiddenText(c: { guests: number; containers: number }): string {
  const parts: string[] = [];
  if (c.guests > 0) parts.push(plural(c.guests, 'stopped guest'));
  if (c.containers > 0) parts.push(plural(c.containers, 'stopped container'));
  if (parts.length === 0) return '';
  const verb = c.guests + c.containers === 1 ? 'is' : 'are';
  return `${parts.join(' and ')} ${verb} hidden.`;
}

const RECENT_MS = 15 * 60_000;

/**
 * One sentence that states what most needs attention, worst first:
 * critical or high usage, stopped guests, offline collectors, recent errors.
 */
export function summary(hosts: Host[], linesOf: LinesOf, now = Date.now()): string {
  if (hosts.length === 0) return 'No guests yet.';
  const found: { rank: number; text: string }[] = [];
  // CPU and RAM of one guest or container share one finding: "x is at 95% CPU and 81% RAM".
  const usage = (name: string, cpu: number | undefined, ram: number | undefined) => {
    const parts: string[] = [];
    let rank = 2;
    for (const [what, v] of [['CPU', cpu], ['RAM', ram]] as const) {
      const h = health(v);
      if (h === 'critical' || h === 'high') {
        parts.push(`${Math.round(v!)}% ${what}`);
        rank = Math.min(rank, h === 'critical' ? 0 : 1);
      }
    }
    if (parts.length) found.push({ rank, text: `${name} is at ${parts.join(' and ')}` });
  };
  for (const h of hosts) {
    if (!isRunning(h)) {
      found.push({ rank: 2, text: isRemoved(h) ? `${h.name} was removed from Proxmox` : `${h.name} is ${h.status}` });
      continue;
    }
    usage(h.name, h.metrics?.cpu_pct, h.metrics?.mem_pct);
    if (h.collector && !h.collector.online) found.push({ rank: 3, text: `${h.name} has lost its collector` });
    for (const s of h.sources) {
      usage(s.name, s.metrics?.cpu_pct, s.metrics?.mem_pct);
      const errs = (linesOf(s.id) ?? []).filter((l) => l.level === 'error' && now - l.ts_ms <= RECENT_MS).length;
      if (errs > 0) found.push({ rank: 4, text: `${s.name} logged ${plural(errs, 'error')} in 15 minutes` });
    }
  }
  const guests = plural(hosts.length, 'guest');
  if (found.length === 0) return `${guests}, all running, no recent errors.`;
  found.sort((a, b) => a.rank - b.rank);
  const shown = found.slice(0, 2).map((f) => f.text);
  const rest = found.length - shown.length;
  // Every finding starts with a guest or container name, kept as written.
  return `${shown.join(', and ')}.${rest > 0 ? ` ${rest} more ${rest === 1 ? 'thing needs' : 'things need'} a look.` : ''}`;
}
