import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LiveClient, type LiveHandlers, type VisibilitySource } from './live';
import { FakeWebSocket, installFakeWebSocket } from './testutil';

function handlers(): LiveHandlers {
  return {
    onLines: vi.fn(),
    onMetrics: vi.fn(),
    onInventoryChanged: vi.fn(),
    onResync: vi.fn(),
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  installFakeWebSocket();
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('LiveClient', () => {
  it('live_reconnects_with_backoff', () => {
    const c = new LiveClient('wss://x/api/v1/live', handlers());
    const n = () => FakeWebSocket.instances.length;
    expect(n()).toBe(1);
    FakeWebSocket.instances[0].drop();
    vi.advanceTimersByTime(999);
    expect(n()).toBe(1);
    vi.advanceTimersByTime(1);
    expect(n()).toBe(2);
    // never opened: delay doubles 2s, 4s, 8s, 16s, then caps at 30s
    for (const ms of [2000, 4000, 8000, 16000, 30000, 30000]) {
      FakeWebSocket.instances.at(-1)!.drop();
      const before = n();
      vi.advanceTimersByTime(ms - 1);
      expect(n()).toBe(before);
      vi.advanceTimersByTime(1);
      expect(n()).toBe(before + 1);
    }
    // a successful open resets the delay to 1 s
    FakeWebSocket.instances.at(-1)!.open();
    FakeWebSocket.instances.at(-1)!.drop();
    const before = n();
    vi.advanceTimersByTime(1000);
    expect(n()).toBe(before + 1);
    c.close();
  });

  it('live_resubscribes_after_reconnect', () => {
    const h = handlers();
    const c = new LiveClient('wss://x/api/v1/live', h);
    const a = FakeWebSocket.instances[0];
    a.open();
    c.subscribe([3, 4]);
    expect(a.sent).toContain(JSON.stringify({ subscribe: [3, 4] }));
    a.drop();
    vi.advanceTimersByTime(1000);
    const b = FakeWebSocket.instances[1];
    b.open();
    expect(b.sent).toEqual([JSON.stringify({ subscribe: [3, 4] })]);
    expect(h.onResync).toHaveBeenCalledTimes(2);
    c.close();
  });

  it('does not reconnect after close', () => {
    const c = new LiveClient('wss://x/api/v1/live', handlers());
    c.close();
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances.length).toBe(1);
  });

  it('visibility_pauses_and_resumes_reconnects', () => {
    let hidden = false;
    let fire: () => void = () => {};
    const visibility: VisibilitySource = {
      hidden: () => hidden,
      subscribe: (cb) => {
        fire = cb;
        return () => {};
      },
    };
    const c = new LiveClient('wss://x/api/v1/live', handlers(), { visibility });
    const n = () => FakeWebSocket.instances.length;
    // grow the backoff
    FakeWebSocket.instances[0].drop();
    vi.advanceTimersByTime(1000);
    hidden = true;
    FakeWebSocket.instances[1].drop();
    expect(n()).toBe(2);
    vi.advanceTimersByTime(60_000);
    expect(n()).toBe(2); // paused
    hidden = false;
    fire();
    expect(n()).toBe(3); // immediate
    // backoff was reset: next retry after 1 s
    FakeWebSocket.instances[2].drop();
    vi.advanceTimersByTime(1000);
    expect(n()).toBe(4);
    c.close();
  });

  it('hidden while a reconnect timer is pending does not reconnect in the background', () => {
    let hidden = false;
    const visibility: VisibilitySource = { hidden: () => hidden, subscribe: () => () => {} };
    const c = new LiveClient('wss://x/api/v1/live', handlers(), { visibility });
    hidden = true;
    FakeWebSocket.instances[0].drop();
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances.length).toBe(1);
    c.close();
  });

  it('close_before_open_checks_session_and_stops_when_logged_out', async () => {
    const checkSession = vi.fn(async () => false);
    const onLoggedOut = vi.fn();
    const c = new LiveClient('wss://x/api/v1/live', handlers(), { checkSession, onLoggedOut });
    FakeWebSocket.instances[0].drop();
    await vi.advanceTimersByTimeAsync(0);
    expect(checkSession).toHaveBeenCalledTimes(1);
    expect(onLoggedOut).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(120_000);
    expect(FakeWebSocket.instances.length).toBe(1);
    c.close();
  });

  it('close_before_open_reconnects_when_session_still_valid', async () => {
    const checkSession = vi.fn(async () => true);
    const c = new LiveClient('wss://x/api/v1/live', handlers(), { checkSession });
    FakeWebSocket.instances[0].drop();
    await vi.advanceTimersByTimeAsync(1000);
    expect(FakeWebSocket.instances.length).toBe(2);
    c.close();
  });
});
