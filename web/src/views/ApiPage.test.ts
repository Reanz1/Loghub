import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import ApiPage from './ApiPage.svelte';

const SECRET = 'lht_' + 'B'.repeat(43);

const info = (scopes: string[]) => ({
  id: 3,
  name: 'Kitchen dashboard',
  scopes,
  created_ms: 1,
  expires_ms: null,
  last_used_ms: null,
  revoked: false,
});

describe('API page examples', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;
  let scopes: string[] = [];

  beforeEach(() => {
    const proto = HTMLDialogElement.prototype as HTMLDialogElement & Record<string, unknown>;
    proto.showModal = function (this: HTMLDialogElement) {
      this.setAttribute('open', '');
    };
    proto.close = function (this: HTMLDialogElement) {
      this.removeAttribute('open');
    };
    const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
    vi.stubGlobal(
      'fetch',
      vi.fn(async (path: string, init?: RequestInit) => {
        if (path === '/api/v1/tokens' && init?.method === 'POST') return json({ token: SECRET, info: info(scopes) }, 201);
        if (path === '/api/v1/tokens') return json({ tokens: [] });
        if (path === '/api/v1/settings/api') return json({ prometheus_enabled: true, allowed_origins: [] });
        return json({ openapi: '3.1.0', info: { title: 'Loghub', version: '1' }, paths: {} });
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

  const codes = () => [...target.querySelectorAll('.ex-code')].map((c) => c.textContent).join('\n');

  /** Makes a token with `s` through the dialog, then closes the dialog. */
  async function makeToken(s: string[]) {
    scopes = s;
    app = mount(ApiPage, { target });
    flushSync();
    [...target.querySelectorAll('button')].find((b) => b.textContent === 'New token')!.click();
    flushSync();
    const name = target.querySelector<HTMLInputElement>('#nt-name')!;
    name.value = 'Kitchen dashboard';
    name.dispatchEvent(new Event('input', { bubbles: true }));
    target.querySelector('.token-dialog form')!.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }));
    await vi.waitFor(() => expect(target.querySelector('#nt-secret')).not.toBeNull());
    [...target.querySelectorAll('button')].find((b) => b.textContent === 'Done')!.click();
    await tick();
    expect(target.querySelector('#nt-secret')).toBeNull();
  }

  it('fills a read:metrics-only token into the examples', async () => {
    await makeToken(['read:metrics']);
    expect(target.querySelector('.ex-intro')!.textContent).toMatch(/carry the token you just made, “Kitchen dashboard”/);
    expect(codes()).toContain(SECRET);
  });

  it('keeps a broader token out of the examples and the page', async () => {
    await makeToken(['admin']);
    expect(target.querySelector('.ex-intro')!.textContent).toMatch(/make a separate token for them/);
    expect(codes()).toContain('Bearer YOUR_TOKEN');
    expect(target.innerHTML).not.toContain(SECRET);
  });
});
