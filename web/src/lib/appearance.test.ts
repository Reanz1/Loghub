import { afterEach, describe, expect, it, vi } from 'vitest';
import { Appearance } from './stores/appearance.svelte';
import { installFakeFetch } from './testutil';

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe('Appearance', () => {
  it('follows prefers-reduced-motion changes', () => {
    let cb: () => void = () => {};
    const mq = {
      matches: false,
      addEventListener: (_: string, f: () => void) => (cb = f),
    };
    vi.stubGlobal('matchMedia', () => mq);
    const a = new Appearance();
    a.apply();
    expect(document.documentElement.dataset.motion).toBe('full');
    mq.matches = true;
    cb();
    expect(document.documentElement.dataset.motion).toBe('reduce');
  });

  it('remembers the last style and motion in this browser', () => {
    const a = new Appearance();
    a.style = 'minimal';
    a.reduceMotion = true;
    a.apply();
    const b = new Appearance();
    expect(b.style).toBe('minimal');
    expect(b.reduceMotion).toBe(true);
    b.apply();
    expect(document.documentElement.dataset.style).toBe('minimal');
    expect(document.documentElement.dataset.motion).toBe('reduce');
  });

  it('ignores a damaged stored value', () => {
    localStorage.setItem('loghub.appearance', '{not json');
    const a = new Appearance();
    expect(a.style).toBe('papercraft');
    expect(a.hideStopped).toBe(true);
    expect(a.traysClosed).toBe(true);
  });

  it('starts with both board options on', () => {
    const a = new Appearance();
    expect(a.hideStopped).toBe(true);
    expect(a.traysClosed).toBe(true);
  });

  it('remembers the board options in this browser', () => {
    const a = new Appearance();
    a.hideStopped = false;
    a.traysClosed = false;
    a.apply();
    const b = new Appearance();
    expect(b.hideStopped).toBe(false);
    expect(b.traysClosed).toBe(false);
  });

  it('treats a missing or invalid stored board option as on', () => {
    localStorage.setItem('loghub.appearance', JSON.stringify({ style: 'minimal', reduce_motion: true }));
    const a = new Appearance();
    expect(a.style).toBe('minimal');
    expect(a.hideStopped).toBe(true);
    expect(a.traysClosed).toBe(true);
    localStorage.setItem('loghub.appearance', JSON.stringify({ hide_stopped: 'no', trays_closed: 0 }));
    const b = new Appearance();
    expect(b.hideStopped).toBe(true);
    expect(b.traysClosed).toBe(true);
  });

  it('loads the board options from the hub, on when an older hub omits them', async () => {
    let body: Record<string, unknown> = { style: 'minimal', reduce_motion: false, hide_stopped: false, trays_closed: false };
    installFakeFetch(() => [200, body]);
    const a = new Appearance();
    await a.load();
    expect(a.hideStopped).toBe(false);
    expect(a.traysClosed).toBe(false);
    body = { style: 'papercraft', reduce_motion: true };
    await a.load();
    expect(a.hideStopped).toBe(true);
    expect(a.traysClosed).toBe(true);
  });

  it('is loaded after the hub answers, and after a failed load too', async () => {
    installFakeFetch(() => [200, { style: 'minimal', reduce_motion: false, hide_stopped: false, trays_closed: false }]);
    const a = new Appearance();
    expect(a.loaded).toBe(false);
    await a.load();
    expect(a.loaded).toBe(true);
    installFakeFetch(() => [500, { error: 'boom' }]);
    const b = new Appearance();
    await expect(b.load()).rejects.toBeTruthy();
    expect(b.loaded).toBe(true);
  });

  it('saves all four values in one request', async () => {
    const calls = installFakeFetch((_, init) => [200, JSON.parse(String(init.body))]);
    const a = new Appearance();
    await a.save({ style: 'minimal', reduceMotion: true, hideStopped: false, traysClosed: false });
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toBe('/api/v1/settings/appearance');
    expect(calls[0].init.method).toBe('PUT');
    expect(JSON.parse(String(calls[0].init.body))).toEqual({
      style: 'minimal',
      reduce_motion: true,
      hide_stopped: false,
      trays_closed: false,
    });
    expect(a.style).toBe('minimal');
    expect(a.reduceMotion).toBe(true);
    expect(a.hideStopped).toBe(false);
    expect(a.traysClosed).toBe(false);
    expect(JSON.parse(localStorage.getItem('loghub.appearance')!)).toMatchObject({ hide_stopped: false, trays_closed: false });
  });
});
