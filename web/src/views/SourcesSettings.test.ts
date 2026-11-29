import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { dashboard } from '../lib/stores/dashboard.svelte';
import SourcesSettings from './SourcesSettings.svelte';

const host = (over: Record<string, unknown>) => ({
  id: 'h1',
  name: 'nas',
  kind: 'standalone',
  node: null,
  vmid: null,
  status: 'unknown',
  color_tag: null,
  metrics: null,
  collector: null,
  sources: [],
  ...over,
});
const unconfigured = {
  base_url: null,
  token_id: null,
  token_secret_set: false,
  fingerprint: null,
  status: null,
};
const guest = host({ id: 'g1', name: 'web', kind: 'qemu', node: 'pve', vmid: 100, status: 'running' });

describe('Sources settings: hosts and Disconnect', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;
  let hosts: unknown[];
  let proxmox: Record<string, unknown>;
  let calls: { path: string; method: string }[];
  let deleteHost: (path: string) => Response | Promise<Response>;
  let disconnectResult: { hosts_removed: number; hosts_detached: number };
  let heldGet: Promise<Response> | null;
  let confirmFn: ReturnType<typeof vi.fn>;

  const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });

  beforeEach(() => {
    hosts = [host({})];
    proxmox = { ...unconfigured };
    calls = [];
    heldGet = null;
    deleteHost = () => new Response(null, { status: 204 });
    disconnectResult = { hosts_removed: 2, hosts_detached: 1 };
    confirmFn = vi.fn(() => true);
    vi.stubGlobal('confirm', confirmFn);
    vi.stubGlobal(
      'fetch',
      vi.fn(async (path: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET';
        calls.push({ path, method });
        if (path === '/api/v1/dashboard') return json({ hosts });
        if (path === '/api/v1/collectors') return json({ collectors: [] });
        if (path === '/api/v1/settings/proxmox' && method === 'DELETE') {
          proxmox = { ...unconfigured };
          return json(disconnectResult);
        }
        if (path === '/api/v1/settings/proxmox') {
          const held = heldGet;
          heldGet = null;
          return held ?? json(proxmox);
        }
        if (path.startsWith('/api/v1/hosts/') && method === 'DELETE') return deleteHost(path);
        return json({});
      }),
    );
    target = document.createElement('div');
    document.body.append(target);
  });

  afterEach(() => {
    if (app) unmount(app);
    app = null;
    target.remove();
    vi.unstubAllGlobals();
  });

  async function open() {
    await dashboard.refresh(); // the store is shared; start from this test's hosts
    app = mount(SourcesSettings, { target });
    for (let i = 0; i < 5; i++) await tick();
    flushSync();
  }
  const settle = async () => {
    for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
    flushSync();
  };
  const button = (label: string) =>
    target.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`) ??
    [...target.querySelectorAll('button')].find((b) => b.textContent === label) ??
    null;
  const dashCalls = () => calls.filter((c) => c.path === '/api/v1/dashboard').length;
  const savedProxmox = () => {
    proxmox = {
      base_url: 'https://pve:8006',
      token_id: 'u@pam!t',
      token_secret_set: true,
      fingerprint: 'sha256:ab',
      status: null,
    };
  };

  it('lists hosts and removes a standalone one', async () => {
    await open();
    expect(target.textContent).toContain('nas');
    expect(target.textContent).toContain('standalone');
    const before = dashCalls();
    button('Remove host nas')!.click();
    await settle();
    expect(confirmFn).toHaveBeenCalledOnce();
    expect(calls).toContainEqual({ path: '/api/v1/hosts/h1', method: 'DELETE' });
    expect(dashCalls()).toBeGreaterThan(before);
  });

  it('sends nothing when the confirm is cancelled', async () => {
    confirmFn.mockReturnValue(false);
    await open();
    button('Remove host nas')!.click();
    await settle();
    expect(calls.some((c) => c.method === 'DELETE')).toBe(false);
  });

  it('blocks a guest Proxmox still lists, without confirm or request', async () => {
    hosts = [guest];
    savedProxmox();
    await open();
    button('Remove host web')!.click();
    await settle();
    expect(confirmFn).not.toHaveBeenCalled();
    expect(calls.some((c) => c.method === 'DELETE')).toBe(false);
    expect(target.querySelector('[role="alert"]')?.textContent).toMatch(/Proxmox still lists/);
  });

  it('shows the text of a 409', async () => {
    deleteHost = () => json({ error: 'host_in_proxmox' }, 409);
    await open();
    button('Remove host nas')!.click();
    await settle();
    expect(target.querySelector('[role="alert"]')?.textContent).toMatch(/Proxmox still lists/);
  });

  it('shows Disconnect only when Proxmox is configured', async () => {
    await open();
    expect(button('Disconnect')).toBeNull();
    unmount(app!);
    app = null;
    savedProxmox();
    await open();
    expect(button('Disconnect')).not.toBeNull();
  });

  it('Disconnect clears the form, reports, and refetches', async () => {
    hosts = [guest];
    savedProxmox();
    await open();
    expect(target.querySelector<HTMLInputElement>('#pm-url')!.value).toBe('https://pve:8006');
    const before = dashCalls();
    button('Disconnect')!.click();
    await settle();
    expect(confirmFn.mock.calls[0][0]).toMatch(/1 Proxmox guest/);
    expect(calls).toContainEqual({ path: '/api/v1/settings/proxmox', method: 'DELETE' });
    expect(target.querySelector<HTMLInputElement>('#pm-url')!.value).toBe('');
    expect(target.querySelector('[role="status"]')?.textContent).toBe(
      'Disconnected. Removed 2 guests; kept 1 host that has a collector.',
    );
    expect(button('Disconnect')).toBeNull();
    expect(dashCalls()).toBeGreaterThan(before);
  });

  it('says "1 guest" and "2 hosts" in the singular and plural', async () => {
    savedProxmox();
    disconnectResult = { hosts_removed: 1, hosts_detached: 2 };
    await open();
    button('Disconnect')!.click();
    await settle();
    expect(target.querySelector('[role="status"]')?.textContent).toBe(
      'Disconnected. Removed 1 guest; kept 2 hosts that have a collector.',
    );
  });

  it('keeps the second Remove disabled until its own request settles', async () => {
    hosts = [host({ id: 'h1', name: 'nas' }), host({ id: 'h2', name: 'pi' })];
    const releases: Record<string, () => void> = {};
    deleteHost = (path) =>
      new Promise<Response>((resolve) => {
        releases[path.split('/').pop()!] = () => resolve(new Response(null, { status: 204 }));
      });
    await open();
    button('Remove host nas')!.click();
    button('Remove host pi')!.click();
    await settle();
    expect(button('Remove host nas')!.disabled).toBe(true);
    expect(button('Remove host pi')!.disabled).toBe(true);
    releases.h1();
    await settle();
    expect(button('Remove host nas')!.disabled).toBe(false);
    expect(button('Remove host pi')!.disabled).toBe(true);
    releases.h2();
    await settle();
    expect(button('Remove host pi')!.disabled).toBe(false);
  });

  it('ignores a poll-status response that started before Disconnect', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    try {
      savedProxmox();
      await open();
      const stale = { ...proxmox };
      let release!: () => void;
      heldGet = new Promise<Response>((resolve) => {
        release = () => resolve(json(stale));
      });
      vi.advanceTimersByTime(10_000); // poll starts; its GET is held
      button('Disconnect')!.click();
      await settle();
      expect(button('Disconnect')).toBeNull();
      release();
      await settle();
      expect(button('Disconnect')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('clears an old blocked message when a later confirm is cancelled', async () => {
    hosts = [guest, host({})];
    savedProxmox();
    await open();
    button('Remove host web')!.click();
    await settle();
    expect(target.querySelector('[role="alert"]')).not.toBeNull();
    confirmFn.mockReturnValue(false);
    button('Remove host nas')!.click();
    await settle();
    expect(target.querySelector('[role="alert"]')).toBeNull();
  });

  it('Disconnect with a cancelled confirm sends nothing', async () => {
    confirmFn.mockReturnValue(false);
    savedProxmox();
    await open();
    button('Disconnect')!.click();
    await settle();
    expect(calls.some((c) => c.method === 'DELETE')).toBe(false);
  });
});
