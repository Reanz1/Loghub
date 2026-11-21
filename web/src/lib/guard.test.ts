import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiFetch, setCsrf } from './api';
import { startGuard } from './guard.svelte';
import { router } from './router.svelte';
import { dashboard } from './stores/dashboard.svelte';
import { Session } from './stores/session.svelte';
import { FakeWebSocket, installFakeFetch, installFakeWebSocket } from './testutil';

let stop: () => void;
beforeEach(() => {
  vi.useFakeTimers();
  installFakeWebSocket();
  setCsrf(null);
  router.navigate('/', true);
});
afterEach(() => {
  stop?.();
  dashboard.reset();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('session guard', () => {
  it('401_routes_to_login', async () => {
    installFakeFetch((url) =>
      url === '/api/v1/dashboard'
        ? [401, { error: 'unauthorized' }]
        : [200, { type: 'x', style: 'minimal', reduce_motion: false, lines: [] }],
    );
    const session = new Session();
    session.status = 'authed';
    const stopSpy = vi.spyOn(dashboard, 'stop');
    stop = startGuard(session);
    flushSync();
    expect(FakeWebSocket.instances.length).toBe(1);
    stopSpy.mockClear();

    await apiFetch('/api/v1/dashboard').catch(() => {});
    flushSync();

    expect(session.status).toBe('anonymous');
    expect(router.path).toBe('/login');
    expect(stopSpy).toHaveBeenCalled();
    // stays on /login: the guard does not bounce back to /
    flushSync();
    expect(router.path).toBe('/login');
  });

  it('live socket dying with a dead session lands on login', async () => {
    installFakeFetch((url) =>
      url === '/api/v1/auth/state'
        ? [200, { setup_required: false, logged_in: false, csrf: null }]
        : [200, { style: 'minimal', reduce_motion: false, hosts: [] }],
    );
    const session = new Session();
    session.status = 'authed';
    stop = startGuard(session);
    flushSync();
    FakeWebSocket.instances[0].drop();
    await vi.advanceTimersByTimeAsync(0);
    flushSync();
    expect(session.status).toBe('anonymous');
    expect(router.path).toBe('/login');
    await vi.advanceTimersByTimeAsync(120_000);
    expect(FakeWebSocket.instances.length).toBe(1);
  });

  it('unreachable_state_retries_every_5s', async () => {
    let up = false;
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        if (!up) throw new TypeError('network');
        return new Response(JSON.stringify({ setup_required: false, logged_in: false, csrf: null }), { status: 200 });
      }),
    );
    const session = new Session();
    await session.load();
    expect(session.status).toBe('unreachable');
    await vi.advanceTimersByTimeAsync(5000);
    expect(session.status).toBe('unreachable');
    up = true;
    await vi.advanceTimersByTimeAsync(5000);
    expect(session.status).toBe('anonymous');
  });
});
