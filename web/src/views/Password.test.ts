import { flushSync, mount, unmount, type Component } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../App.svelte';
import { router } from '../lib/router.svelte';
import { dashboard } from '../lib/stores/dashboard.svelte';
import { session } from '../lib/stores/session.svelte';
import { installFakeFetch, installFakeWebSocket, type FakeReq } from '../lib/testutil';
import Login from './Login.svelte';
import SecuritySettings from './SecuritySettings.svelte';

const PASSWORD = '/api/v1/auth/password';

describe('forgotten and changed passwords', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;
  let calls: FakeReq[];
  let replies: Record<string, [number, unknown]>;

  beforeEach(() => {
    installFakeWebSocket();
    // jsdom has no Web Animations; the signed-in shell asks for them.
    Element.prototype.getAnimations ??= () => [];
    router.navigate('/', true);
    session.status = 'anonymous';
    session.username = '';
    replies = {
      '/api/v1/auth/forgot': [200, { ok: true }],
      [PASSWORD]: [200, { csrf: 'c2', api_tokens: 0 }],
      '/api/v1/auth/state': [
        200,
        { setup_required: false, logged_in: true, csrf: 'c', must_change: true, username: 'admin' },
      ],
    };
    calls = installFakeFetch((url) => replies[url] ?? [200, { strength: 'auto', hosts: [] }]);
    target = document.createElement('div');
    document.body.append(target);
  });

  afterEach(() => {
    if (app) unmount(app);
    app = null;
    target.remove();
    dashboard.reset();
    vi.unstubAllGlobals();
  });

  const settle = async () => {
    for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
    flushSync();
  };
  async function open(view: Component) {
    app = mount(view, { target });
    await settle();
  }
  const field = (id: string) => target.querySelector<HTMLInputElement>(`#${id}`);
  const click = async (label: string) => {
    [...target.querySelectorAll('button')].find((b) => b.textContent?.trim() === label)!.click();
    await settle();
  };
  const set = (id: string, value: string) => {
    const el = field(id)!;
    el.value = value;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
  };
  const posted = (url: string) => calls.filter((c) => c.url === url && c.init.method === 'POST');

  it('asks the hub to write a temporary password, then returns to sign in', async () => {
    await open(Login);
    await click('Forgot password?');
    expect(target.textContent).toContain('docker logs loghub-hub');
    expect(field('password')).toBeNull();
    await click('Write it to the log');
    expect(posted('/api/v1/auth/forgot')).toHaveLength(1);
    expect(target.textContent).toContain('Written to the log');
    expect(target.textContent).toMatch(/Don't let the browser save the\s+temporary password/);
    expect(field('password')!.autocomplete).toBe('current-password');
    expect(field('username')!.autocomplete).toBe('username');
  });

  it('forces a new password after a temporary-password sign-in', async () => {
    await open(App);
    expect(session.status).toBe('password_change');
    expect(target.textContent).toContain('Choose a new password');
    expect(target.querySelector('nav')).toBeNull();
    expect(field('cp-current')).toBeNull();
    expect(field('cp-username')!.value).toBe('admin');
    expect(field('cp-username')!.readOnly).toBe(true);
    expect(field('cp-new')!.autocomplete).toBe('new-password');

    set('cp-new', 'staple battery horse');
    set('cp-confirm', 'staple battery horse');
    await click('Set password');
    expect(JSON.parse(posted(PASSWORD)[0].init.body as string)).toEqual({ new: 'staple battery horse' });
    expect(session.status).toBe('authed');
  });

  it('changes the password only when the confirmation matches', async () => {
    session.status = 'authed';
    session.username = 'admin';
    await open(SecuritySettings);
    expect(field('cp-current')!.autocomplete).toBe('current-password');
    set('cp-current', 'correct horse battery');
    set('cp-new', 'staple battery horse');
    set('cp-confirm', 'staple battery house');
    await click('Change password');
    expect(target.textContent).toContain('The new passwords do not match.');
    expect(posted(PASSWORD)).toHaveLength(0);

    set('cp-confirm', 'staple battery horse');
    await click('Change password');
    expect(JSON.parse(posted(PASSWORD)[0].init.body as string)).toEqual({
      current: 'correct horse battery',
      new: 'staple battery horse',
    });
    expect(target.textContent).toContain('Password changed.');
    expect(field('cp-new')!.value).toBe('');
  });

  it('shows a wrong current password without signing out', async () => {
    session.status = 'authed';
    replies[PASSWORD] = [403, { error: 'wrong_password' }];
    await open(SecuritySettings);
    set('cp-current', 'nope');
    set('cp-new', 'staple battery horse');
    set('cp-confirm', 'staple battery horse');
    await click('Change password');
    expect(target.textContent).toContain('The current password is wrong.');
    expect(session.status).toBe('authed');
  });

  const fill = async () => {
    set('cp-new', 'staple battery horse');
    set('cp-confirm', 'staple battery horse');
    await click('Set password');
  };

  it('uses the new CSRF token after the change', async () => {
    await open(App);
    await fill();
    await session.logout();
    const headers = posted('/api/v1/auth/logout')[0].init.headers as Headers;
    expect(headers.get('X-CSRF-Token')).toBe('c2');
    expect(session.username).toBe('');
  });

  it('mentions API tokens before moving on from a forced change', async () => {
    replies[PASSWORD] = [200, { csrf: 'c2', api_tokens: 2 }];
    await open(App);
    await fill();
    expect(session.status).toBe('password_change');
    expect(target.textContent).toContain('You have 2 API tokens.');
    expect(target.querySelector('a[href="/connect"]')).not.toBeNull();
    await click('Continue');
    expect(session.status).toBe('authed');
  });

  it('mentions API tokens after a change under Security', async () => {
    session.status = 'authed';
    replies[PASSWORD] = [200, { csrf: 'c2', api_tokens: 1 }];
    await open(SecuritySettings);
    set('cp-current', 'correct horse battery');
    set('cp-new', 'staple battery horse');
    set('cp-confirm', 'staple battery horse');
    await click('Change password');
    expect(target.textContent).toContain('You have 1 API token. If someone else may have had access, revoke it');
  });

  it.each(['wrong_password', 'csrf'])('reads the session again in a stale tab (%s)', async (code) => {
    await open(App);
    replies[PASSWORD] = [403, { error: code }];
    replies['/api/v1/auth/state'] = [
      200,
      { setup_required: false, logged_in: true, csrf: 'c3', must_change: false, username: 'admin' },
    ];
    await fill();
    expect(session.status).toBe('authed');
    expect(target.textContent).not.toContain('The current password is wrong.');
  });
});
