import { describe, expect, it } from 'vitest';
import { errorText, hostRemoveBlocked, pollStatusText, proxmoxSaveError } from './format';

describe('errorText', () => {
  it('explains a host that already has a collector', () => {
    expect(errorText('host_has_collector')).toBe('This host already has a collector — revoke it first.');
  });
  it('explains the host_in_proxmox 409 code', () => {
    expect(errorText('host_in_proxmox')).toMatch(/Proxmox still lists/);
  });
});

describe('hostRemoveBlocked', () => {
  const guest = { node: 'pve', vmid: 100, status: 'running' };
  it('blocks a guest Proxmox still reports', () => {
    expect(hostRemoveBlocked(guest, true)).toBe(errorText('host_in_proxmox'));
    expect(hostRemoveBlocked({ ...guest, status: 'stopped' }, true)).not.toBeNull();
  });
  it('allows other hosts', () => {
    expect(hostRemoveBlocked(guest, false)).toBeNull();
    expect(hostRemoveBlocked({ node: null, vmid: null, status: 'unknown' }, true)).toBeNull();
    expect(hostRemoveBlocked({ ...guest, status: 'removed' }, true)).toBeNull();
  });
});

describe('Proxmox poll status', () => {
  const at = new Date(2026, 10, 21, 12, 3, 0).getTime();
  it('reports the last good poll and the last failure', () => {
    expect(pollStatusText(null)).toBe('Not polled yet.');
    expect(pollStatusText({ ok: true, last_error: null, last_ok_ms: at })).toBe('Last poll OK at 12:03.');
    expect(
      pollStatusText({ ok: false, last_error: 'certificate fingerprint does not match the pinned one', last_ok_ms: at }),
    ).toBe('Last poll failed: certificate fingerprint does not match the pinned one. Last OK at 12:03.');
    expect(pollStatusText({ ok: false, last_error: 'HTTP status 500', last_ok_ms: null })).toBe(
      'Last poll failed: HTTP status 500.',
    );
  });
  it('refuses to save without a pinned fingerprint', () => {
    expect(proxmoxSaveError('')).toMatch(/Test/);
    expect(proxmoxSaveError('   ')).toMatch(/Test/);
    expect(proxmoxSaveError('sha256:ab')).toBeNull();
  });
});
