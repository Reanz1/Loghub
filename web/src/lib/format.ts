import { ApiError } from './api';
import type { CollectorRow, Host, ProxmoxStatus } from './types';

export function pct(v: number | null | undefined): string {
  return v == null || !Number.isFinite(v) ? '–' : `${v.toFixed(0)}%`;
}

export function time(ts_ms: number): string {
  return new Date(ts_ms).toLocaleTimeString([], { hour12: false });
}

/** Date and time, short: for when an update log last wrote. */
export function dateTime(ts_ms: number): string {
  return new Date(ts_ms).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short', hour12: false });
}

export function ago(ts_ms: number | null, now = Date.now()): string {
  if (ts_ms == null) return 'never';
  const s = Math.max(0, Math.round((now - ts_ms) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

/** Human text for an API error code. */
export function errorText(code: string): string {
  const map: Record<string, string> = {
    bad_setup_code: 'The setup code is wrong.',
    already_set_up: 'Loghub is already set up.',
    password_too_short: 'Password must be at least 12 characters.',
    password_too_long: 'Password is too long (max 1024 bytes).',
    invalid_username: 'Username must be 1 to 64 characters.',
    invalid_credentials: 'Wrong username or password.',
    rate_limited: 'Too many attempts.',
    bad_url: 'URL must be a valid https:// address.',
    bad_token_id: 'Token ID must look like user@realm!name.',
    bad_token_secret: 'Token secret is not valid.',
    bad_fingerprint: 'Fingerprint is not valid.',
    token_secret_required: 'Enter the token secret.',
    unauthorized: 'Your session expired.',
    csrf: 'Request rejected. Reload the page.',
    host_in_proxmox:
      'Proxmox still lists this guest, so the next poll would add it back. Remove the guest in Proxmox, or disconnect Proxmox, first.',
    host_has_collector: 'This host already has a collector — revoke it first.',
    bad_address: 'Enter an IP address or host name, with an optional port (for example 192.0.2.50:8444).',
    address_in_use: 'Another collector already uses this address.',
  };
  return map[code] ?? `Request failed (${code}).`;
}

/** Hours and minutes, for "last poll" lines. */
function hm(ts_ms: number): string {
  return new Date(ts_ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false });
}

/** One line about the Proxmox poller's last run. */
export function pollStatusText(s: ProxmoxStatus | null): string {
  if (!s) return 'Not polled yet.';
  if (s.ok && s.last_ok_ms != null) return `Last poll OK at ${hm(s.last_ok_ms)}.`;
  const okPart = s.last_ok_ms != null ? ` Last OK at ${hm(s.last_ok_ms)}.` : '';
  return `Last poll failed: ${s.last_error ?? 'unknown error'}.${okPart}`;
}

/** Why the Proxmox settings cannot be saved yet, or null. */
export function proxmoxSaveError(fingerprint: string): string | null {
  return fingerprint.trim()
    ? null
    : 'Press Test first, then trust the certificate it shows. Loghub only connects to a pinned certificate.';
}

/** Why a host cannot be removed yet (Proxmox still reports it), or null. */
export function hostRemoveBlocked(h: Pick<Host, 'node' | 'vmid' | 'status'>, proxmoxSaved: boolean): string | null {
  return proxmoxSaved && h.node !== null && h.vmid !== null && h.status !== 'removed' ? errorText('host_in_proxmox') : null;
}

/** Text for any failure of an API call: the code's text, or a network fallback. */
export function apiErrorText(err: unknown): string {
  return err instanceof ApiError ? errorText(err.code) : 'Could not reach the hub.';
}

/** Like `apiErrorText`, plus the retry delay of a rate-limited sign-in. */
export function authErrorText(err: unknown): string {
  if (err instanceof ApiError && err.code === 'rate_limited' && err.retryAfter) {
    return `${errorText(err.code)} Try again in ${err.retryAfter} seconds.`;
  }
  return apiErrorText(err);
}

/** `1 guest`, `2 guests`. */
export function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? '' : 's'}`;
}

export function connectionText(c: Pick<CollectorRow, 'mode' | 'address'>): string {
  return c.mode === 'listen' ? `hub → ${c.address}` : 'collector → hub';
}

export function linkText(c: Pick<CollectorRow, 'online' | 'link'>): string {
  const l = c.link;
  if (!l) return c.online ? 'online' : 'offline';
  switch (l.state) {
    case 'connected':
      return 'online';
    case 'connecting':
      return 'connecting…';
    case 'unreachable':
      return `unreachable: ${l.detail}`;
    case 'handshake_failed':
      return `handshake failed: ${l.detail}`;
    case 'cert_changed':
      return 'certificate changed';
    case 'rejected':
      return `refused: ${l.detail}`;
  }
}
