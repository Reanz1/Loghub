import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import NewTokenDialog from './NewTokenDialog.svelte';

const SECRET = 'lht_' + 'A'.repeat(43);
const INFO = {
  id: 7,
  name: 'Kitchen dashboard',
  scopes: ['read:metrics'],
  created_ms: 1,
  expires_ms: null,
  last_used_ms: null,
  revoked: false,
};

describe('new token dialog', () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | null = null;

  beforeEach(() => {
    // jsdom has no modal dialogs: enough of one to open and close.
    const proto = HTMLDialogElement.prototype as HTMLDialogElement & Record<string, unknown>;
    proto.showModal = function (this: HTMLDialogElement) {
      this.setAttribute('open', '');
    };
    proto.close = function (this: HTMLDialogElement) {
      this.removeAttribute('open');
    };
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(JSON.stringify({ token: SECRET, info: INFO }), { status: 201 })),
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

  async function make() {
    const oncreated = vi.fn();
    app = mount(NewTokenDialog, { target, props: { oncreated, onclose: vi.fn() } });
    flushSync();
    const name = target.querySelector<HTMLInputElement>('#nt-name')!;
    name.value = 'Kitchen dashboard';
    name.dispatchEvent(new Event('input', { bubbles: true }));
    const submit = [...target.querySelectorAll('button')].find((b) => b.textContent === 'Make token')!;
    submit.focus();
    target.querySelector('form')!.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }));
    await vi.waitFor(() => expect(target.querySelector('#nt-secret')).not.toBeNull());
    await tick();
    return oncreated;
  }

  it('moves focus to the ticket once the token is made', async () => {
    await make();
    const ticket = target.querySelector('.ticket')!;
    expect(ticket.contains(document.activeElement)).toBe(true);
    expect(document.activeElement?.textContent).toBe('Copy');
    // The Copy button carries the warning as its description.
    const warn = document.getElementById(document.activeElement!.getAttribute('aria-describedby')!);
    expect(warn?.textContent).toMatch(/You will not see this again/);
  });

  it('announces the new token in a live region that was there before', async () => {
    app = mount(NewTokenDialog, { target, props: { oncreated: vi.fn(), onclose: vi.fn() } });
    flushSync();
    const status = target.querySelector('[role="status"]');
    expect(status).not.toBeNull();
    expect(status!.textContent).toBe('');
    unmount(app);
    app = null;
    await make();
    expect(target.querySelector('[role="status"]')!.textContent).toBe(
      'Token made. You will not see this again: copy it now.',
    );
  });

  it('hands the page the token and secret once', async () => {
    const oncreated = await make();
    expect(oncreated).toHaveBeenCalledTimes(1);
    expect(oncreated).toHaveBeenCalledWith(INFO, SECRET);
  });
});
