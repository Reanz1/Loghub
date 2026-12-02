import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AddCollectorDialog from './AddCollectorDialog.svelte';

describe('Add collector dialog', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;
  let posts: { path: string; body: Record<string, unknown> }[];
  let reply: Record<string, unknown>;

  const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
  const enrol = (over: Record<string, unknown> = {}) => ({
    collector_id: 'c1',
    host_id: 'h1',
    token: 'tok',
    fingerprint: 'sha256:ab',
    hub_url: 'https://hub.lan:8443',
    mode: 'dial',
    address: null,
    allow_from: null,
    commands: { systemd: 'sys', openrc: 'orc', docker_compose: 'dc' },
    ...over,
  });

  beforeEach(() => {
    posts = [];
    reply = enrol();
    HTMLDialogElement.prototype.showModal ??= function () {};
    HTMLDialogElement.prototype.close ??= function () {};
    vi.stubGlobal(
      'fetch',
      vi.fn(async (path: string, init?: RequestInit) => {
        if (init?.method === 'POST') {
          posts.push({ path, body: JSON.parse(init.body as string) });
          return json(reply);
        }
        return json({});
      }),
    );
    target = document.createElement('div');
    document.body.append(target);
    app = mount(AddCollectorDialog, { target, props: { onclose: () => {} } });
    flushSync();
  });

  afterEach(() => {
    if (app) unmount(app);
    app = null;
    target.remove();
    vi.unstubAllGlobals();
  });

  const input = (id: string) => target.querySelector<HTMLInputElement>(`#${id}`)!;
  const type = (id: string, v: string) => {
    const el = input(id);
    el.value = v;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
  };
  const radio = (label: string) =>
    [...target.querySelectorAll<HTMLLabelElement>('label')].find((l) => l.textContent?.includes(label))!.querySelector('input')!;
  const listen = () => {
    radio('Hub connects to the collector').click();
    flushSync();
  };
  const submit = async () => {
    target.querySelector('form')!.requestSubmit();
    for (let i = 0; i < 5; i++) await tick();
    flushSync();
  };

  it('links the help texts to their inputs', () => {
    listen();
    const help = (el: HTMLInputElement) => document.getElementById(el.getAttribute('aria-describedby') ?? '')?.textContent;
    expect(help(radio('Hub connects to the collector'))).toContain('For networks that must not reach the hub.');
    expect(help(input('ac-address'))).toBe('Port 8444 if you give none.');
    expect(help(input('ac-fp'))).toContain('Leave empty to trust the certificate');
  });

  it('dial mode posts no address', async () => {
    type('ac-name', 'n');
    await submit();
    expect(posts[0].path).toBe('/api/v1/collectors');
    expect(posts[0].body).toEqual({ new_host_name: 'n' });
  });

  it('listen mode requires the address', async () => {
    type('ac-name', 'n');
    listen();
    expect(input('ac-address').required).toBe(true);
    type('ac-address', '192.0.2.50');
    await submit();
    expect(posts[0].body).toEqual({ new_host_name: 'n', address: '192.0.2.50' });
  });

  it('an empty fingerprint is not sent, a filled one is', async () => {
    type('ac-name', 'n');
    listen();
    type('ac-address', '192.0.2.50');
    await submit();
    expect(posts[0].body).not.toHaveProperty('peer_fingerprint');
    unmount(app!);
    app = mount(AddCollectorDialog, { target, props: { onclose: () => {} } });
    flushSync();
    type('ac-name', 'n');
    listen();
    type('ac-address', '192.0.2.50');
    type('ac-fp', 'sha256:ab');
    await submit();
    expect(posts[1].body).toEqual({ new_host_name: 'n', address: '192.0.2.50', peer_fingerprint: 'sha256:ab' });
  });

  it('listen result shows the connect note', async () => {
    reply = enrol({ mode: 'listen', address: '192.0.2.50:8444', allow_from: '192.0.2.9' });
    type('ac-name', 'n');
    listen();
    type('ac-address', '192.0.2.50');
    await submit();
    expect(target.textContent).toContain(
      'The hub starts connecting to 192.0.2.50:8444 now. The collector appears under Settings → Sources once it answers.',
    );
    expect(target.textContent).not.toContain('--allow-from');
  });

  it('a null allow_from shows the --allow-from hint', async () => {
    reply = enrol({ mode: 'listen', address: '192.0.2.50:8444', allow_from: null });
    type('ac-name', 'n');
    listen();
    type('ac-address', '192.0.2.50');
    await submit();
    expect(target.textContent).toContain("Add --allow-from <this hub's IP> so that only the hub may connect.");
  });
});
