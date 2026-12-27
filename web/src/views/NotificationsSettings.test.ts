import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installFakeFetch, type FakeReq } from '../lib/testutil';
import NotificationsSettings from './NotificationsSettings.svelte';

const URI = '/api/v1/settings/notifications';

describe('Notification settings', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;
  let stored: Record<string, unknown>;
  let testReply: [number, unknown];
  let calls: FakeReq[];

  beforeEach(() => {
    stored = {
      enabled: true,
      service: 'ntfy',
      url: 'https://ntfy.example.com',
      topic: 'updates',
      token_set: true,
      fingerprint: null,
      quiet_secs: 60,
      os_updates: true,
      container_updates: true,
    };
    testReply = [200, { ok: true }];
    calls = installFakeFetch((url, init) => {
      if (url === `${URI}/test`) return testReply;
      if (init.method === 'PUT') {
        const { token, clear_token, ...rest } = JSON.parse(init.body as string);
        stored = { ...stored, ...rest, token_set: !clear_token && (Boolean(token) || stored.token_set === true) };
      }
      return [200, stored];
    });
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
    app = mount(NotificationsSettings, { target });
    await settle();
  }
  const field = <T extends HTMLElement = HTMLInputElement>(id: string) => target.querySelector<T>(`#${id}`);
  const button = (label: string) => [...target.querySelectorAll('button')].find((b) => b.textContent === label)!;
  const set = (id: string, value: string) => {
    const el = field(id)!;
    el.value = value;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
  };
  const saved = () => JSON.parse(calls.filter((c) => c.init.method === 'PUT').at(-1)!.init.body as string);

  it('never fills the token field, and omits a blank token', async () => {
    await open();
    expect(field('nt-token')!.type).toBe('text');
    expect(field('nt-token')!.value).toBe('');
    expect(target.textContent).toContain('A token is saved. Leave blank to keep it.');
    button('Save').click();
    await settle();
    expect(saved()).not.toHaveProperty('token');
    expect(saved()).toMatchObject({ clear_token: false, topic: 'updates', quiet_secs: 60 });
  });

  it('empties the token field after saving and does not echo it', async () => {
    stored.token_set = false;
    await open();
    set('nt-token', 'tk_typed');
    button('Save').click();
    await settle();
    expect(saved().token).toBe('tk_typed');
    expect(field('nt-token')!.value).toBe('');
    expect(target.innerHTML).not.toContain('tk_typed');
    expect(target.textContent).toContain('A token is saved.');
  });

  it('saves and loads what to send messages for', async () => {
    const box = (label: string) =>
      [...target.querySelectorAll('label')].find((l) => l.textContent?.includes(label))!.querySelector('input')!;
    stored.os_updates = false;
    await open();
    expect(target.querySelector('h2')?.textContent).toBe('Send a message for');
    expect(box('OS update runs').checked).toBe(false);
    expect(box('Container image updates').checked).toBe(true);

    box('OS update runs').click();
    box('Container image updates').click();
    flushSync();
    expect(button('Send test').disabled).toBe(true);
    button('Save').click();
    await settle();
    expect(saved()).toMatchObject({ os_updates: true, container_updates: false });
    expect(box('OS update runs').checked).toBe(true);
    expect(box('Container image updates').checked).toBe(false);
  });

  it('can forget the saved token', async () => {
    await open();
    const box = [...target.querySelectorAll('label')]
      .find((l) => l.textContent?.includes('Forget the saved token'))!
      .querySelector('input')!;
    box.click();
    flushSync();
    button('Save').click();
    await settle();
    expect(saved().clear_token).toBe(true);
    expect(target.textContent).not.toContain('A token is saved.');
  });

  it('shows the topic for ntfy only', async () => {
    await open();
    expect(field('nt-topic')).not.toBeNull();
    const select = field<HTMLSelectElement>('nt-service')!;
    select.value = 'gotify';
    select.dispatchEvent(new Event('change', { bubbles: true }));
    flushSync();
    expect(field('nt-topic')).toBeNull();
  });

  it('shows the result of a test send', async () => {
    await open();
    button('Send test').click();
    await settle();
    expect(calls.some((c) => c.url === `${URI}/test` && c.init.method === 'POST')).toBe(true);
    expect(target.querySelector('[role="status"]')?.textContent).toBe('Test message sent.');

    testReply = [502, { error: 'notify_http_401' }];
    button('Send test').click();
    await settle();
    expect(target.querySelector('[role="alert"]')?.textContent).toBe('Test failed. The server answered HTTP 401.');
  });

  it('warns about a token over http, and about an open ntfy topic', async () => {
    const http = 'The token is sent unencrypted over http.';
    const openTopic = 'the topic works as a password';
    stored.token_set = false;
    await open();
    expect(target.textContent).toContain(openTopic);
    set('nt-url', 'http://192.0.2.7');
    expect(target.textContent).not.toContain(http);
    set('nt-token', 'tk_typed');
    expect(target.textContent).toContain(http);
    expect(target.textContent).not.toContain(openTopic);
    set('nt-url', 'https://ntfy.example.com');
    expect(target.textContent).not.toContain(http);
  });

  it('keeps password managers off the token', async () => {
    await open();
    const input = field('nt-token')!;
    // A password field would be saved as the Loghub login.
    expect(target.querySelector('input[type="password"]')).toBeNull();
    expect(input.getAttribute('autocomplete')).toBe('off');
    expect(input.getAttribute('spellcheck')).toBe('false');
    expect(input.hasAttribute('data-1p-ignore')).toBe(true);
    expect(input.getAttribute('data-lpignore')).toBe('true');
    expect(input.classList.contains('masked')).toBe(true);
    expect(button('Show').getAttribute('aria-controls')).toBe('nt-token');
    expect(button('Show').getAttribute('aria-label')).toBe('Show token');
    button('Show').click();
    flushSync();
    expect(input.classList.contains('masked')).toBe(false);
    expect(button('Show').getAttribute('aria-pressed')).toBe('true');
  });

  it('holds Send test until the changes are saved', async () => {
    await open();
    expect(button('Send test').disabled).toBe(false);
    set('nt-topic', 'other');
    expect(button('Send test').disabled).toBe(true);
    expect(target.textContent).toContain('Save first');
    button('Save').click();
    await settle();
    expect(button('Send test').disabled).toBe(false);
    expect(target.textContent).not.toContain('Save first');
  });

  it('cannot save before the stored settings are read', async () => {
    calls = installFakeFetch(() => [500, { error: 'internal' }]);
    await open();
    expect(button('Save').disabled).toBe(true);
    expect(target.querySelector('[role="alert"]')).not.toBeNull();
  });
});
