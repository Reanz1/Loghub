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

describe('Sources settings: collector connection', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;
  let collectors: unknown[];
  let calls: { path: string; method: string; body: unknown }[];
  let patchReply: () => Response;
  let confirmFn: ReturnType<typeof vi.fn>;
  const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
  const row = (over: Record<string, unknown> = {}) => ({
    id: 'c1',
    host_id: 'h1',
    host_name: 'nas',
    online: false,
    version: null,
    cipher: null,
    last_seen_ms: null,
    mode: 'listen',
    address: '192.0.2.50:8444',
    peer_fingerprint: null,
    link: { state: 'unreachable', detail: 'connection refused', since_ms: 1 },
    ...over,
  });

  beforeEach(() => {
    collectors = [row()];
    calls = [];
    patchReply = () => json({});
    confirmFn = vi.fn(() => true);
    vi.stubGlobal('confirm', confirmFn);
    vi.stubGlobal(
      'fetch',
      vi.fn(async (path: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET';
        calls.push({ path, method, body: init?.body ? JSON.parse(init.body as string) : undefined });
        if (path === '/api/v1/dashboard') return json({ hosts: [] });
        if (path === '/api/v1/collectors' && method === 'GET') return json({ collectors });
        if (path === '/api/v1/settings/proxmox') return json(unconfigured);
        if (method === 'PATCH') return patchReply();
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

  const settle = async () => {
    for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
    flushSync();
  };
  async function open() {
    app = mount(SourcesSettings, { target });
    await settle();
  }
  const button = (label: string) => [...target.querySelectorAll('button')].find((b) => b.textContent === label) ?? null;
  const editor = () => target.querySelector<HTMLInputElement>('input[aria-label="Collector address"]');
  const save = () => [...editor()!.form!.querySelectorAll('button')].find((b) => b.textContent === 'Save')!.click();
  const patches = () => calls.filter((c) => c.method === 'PATCH');
  const edit = (v: string) => {
    const el = editor()!;
    el.value = v;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
  };

  it('listen row shows direction and status', async () => {
    await open();
    expect(target.textContent).toContain('hub → 192.0.2.50:8444');
    expect(target.textContent).toContain('unreachable: connection refused');
  });

  it('shows the pinned certificate, or that none is pinned yet', async () => {
    const fp = 'sha256:' + 'ab'.repeat(32);
    collectors = [
      row({ peer_fingerprint: fp }),
      row({ id: 'c2', host_name: 'pi', address: '192.0.2.52:8444', peer_fingerprint: null }),
      row({ id: 'c3', host_name: 'web', mode: 'dial', address: null, peer_fingerprint: null, link: null }),
    ];
    await open();
    expect(target.textContent).toContain(`cert ${fp}`);
    expect(target.textContent).toContain('cert not pinned yet');
    expect(target.textContent?.match(/cert /g)).toHaveLength(2);
  });

  it('shows the cipher under the version, with no Cipher column', async () => {
    collectors = [row({ version: '0.2.0', cipher: 'TLS13_AES_256_GCM_SHA384' })];
    await open();
    const heads = [...target.querySelectorAll('th')].map((h) => h.textContent);
    expect(heads).not.toContain('Cipher');
    expect(target.textContent).toContain('0.2.0');
    expect(target.textContent).toContain('TLS13_AES_256_GCM_SHA384');
  });

  it('Forget certificate only when the certificate changed', async () => {
    await open();
    expect(button('Forget certificate')).toBeNull();
    unmount(app!);
    collectors = [row({ link: { state: 'cert_changed', detail: '', since_ms: 1 } })];
    await open();
    const gets = calls.filter((c) => c.path === '/api/v1/collectors' && c.method === 'GET').length;
    button('Forget certificate')!.click();
    await settle();
    expect(patches()[0]).toMatchObject({ path: '/api/v1/collectors/c1', body: { forget_fingerprint: true } });
    expect(calls.filter((c) => c.path === '/api/v1/collectors' && c.method === 'GET').length).toBeGreaterThan(gets);
  });

  it('Address… patches the new address', async () => {
    await open();
    button('Address…')!.click();
    flushSync();
    expect(editor()!.value).toBe('192.0.2.50:8444');
    edit('192.0.2.51:8444');
    save();
    await settle();
    expect(patches()[0].body).toEqual({ address: '192.0.2.51:8444' });
    expect(editor()).toBeNull();
  });

  it('Address… shows the error and stays open', async () => {
    patchReply = () => json({ error: 'address_in_use' }, 409);
    await open();
    button('Address…')!.click();
    flushSync();
    edit('192.0.2.51:8444');
    save();
    await settle();
    expect(target.textContent).toContain('Another collector already uses this address.');
    expect(editor()).not.toBeNull();
  });

  it('an empty address switches to dial after confirm', async () => {
    await open();
    button('Address…')!.click();
    flushSync();
    edit('');
    confirmFn.mockReturnValue(false);
    save();
    await settle();
    expect(confirmFn).toHaveBeenCalledWith('Switch nas to "collector connects to the hub"? The hub stops connecting to it.');
    expect(patches()).toHaveLength(0);
    confirmFn.mockReturnValue(true);
    save();
    await settle();
    expect(patches()[0].body).toEqual({ address: null });
  });

  it('an empty save on a dial row only closes the editor', async () => {
    collectors = [row({ mode: 'dial', address: null, link: null })];
    await open();
    button('Address…')!.click();
    flushSync();
    edit('');
    save();
    await settle();
    expect(confirmFn).not.toHaveBeenCalled();
    expect(patches()).toHaveLength(0);
    expect(editor()).toBeNull();
  });

  it('an address on a dial row confirms the switch to listen mode first', async () => {
    collectors = [row({ mode: 'dial', address: null, link: null })];
    await open();
    button('Address…')!.click();
    flushSync();
    edit('192.0.2.51:8444');
    confirmFn.mockReturnValue(false);
    save();
    await settle();
    expect(confirmFn).toHaveBeenCalledWith(
      'Switch nas to "hub connects to the collector"? Reinstall the collector in listen mode, or it stops sending.',
    );
    expect(patches()).toHaveLength(0);
    confirmFn.mockReturnValue(true);
    save();
    await settle();
    expect(patches()[0].body).toEqual({ address: '192.0.2.51:8444' });
  });

  it('a new address on a listen row needs no confirm', async () => {
    await open();
    button('Address…')!.click();
    flushSync();
    edit('192.0.2.51:8444');
    save();
    await settle();
    expect(confirmFn).not.toHaveBeenCalled();
    expect(patches()).toHaveLength(1);
  });

  it('Forget certificate asks first', async () => {
    collectors = [row({ link: { state: 'cert_changed', detail: '', since_ms: 1 } })];
    await open();
    confirmFn.mockReturnValue(false);
    button('Forget certificate')!.click();
    await settle();
    expect(confirmFn).toHaveBeenCalledWith(
      "Forget the pinned certificate of nas? The next connection that presents this collector's token is trusted.",
    );
    expect(patches()).toHaveLength(0);
  });

  it("a failed Forget leaves another row's editor alone", async () => {
    collectors = [
      row({ link: { state: 'cert_changed', detail: '', since_ms: 1 } }),
      row({ id: 'c2', host_name: 'pi', address: '192.0.2.52:8444' }),
    ];
    patchReply = () => json({ error: 'address_in_use' }, 409);
    await open();
    // Open pi's editor and get an error there.
    [...target.querySelectorAll('button')].filter((b) => b.textContent === 'Address…')[1].click();
    flushSync();
    edit('192.0.2.50:8444');
    save();
    await settle();
    const inUse = 'Another collector already uses this address.';
    expect(editor()!.form!.textContent).toContain(inUse);
    // Forget on nas fails: its error shows above the table only.
    patchReply = () => json({ error: 'internal' }, 500);
    button('Forget certificate')!.click();
    await settle();
    expect(editor()).not.toBeNull();
    expect(editor()!.form!.textContent).toContain(inUse);
    expect(target.querySelectorAll('[role="alert"]').length).toBe(2);
  });
});
