import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError, apiFetch, apiResponse, setCsrf } from './api';
import { router } from './router.svelte';
import { installFakeFetch } from './testutil';

beforeEach(() => {
  setCsrf(null);
  router.navigate('/', true);
});
afterEach(() => vi.unstubAllGlobals());

describe('apiFetch', () => {
  it('csrf_header_on_post', async () => {
    const calls = installFakeFetch(() => [204, null]);
    setCsrf('tok123');
    await apiFetch('/api/v1/auth/logout', { method: 'POST' });
    await apiFetch('/api/v1/dashboard');
    const post = new Headers(calls[0].init.headers);
    expect(post.get('X-CSRF-Token')).toBe('tok123');
    expect(new Headers(calls[1].init.headers).get('X-CSRF-Token')).toBeNull();
  });

  it('sends json content type with a body', async () => {
    const calls = installFakeFetch(() => [200, {}]);
    setCsrf('t');
    await apiFetch('/api/v1/x', { method: 'PUT', body: '{}' });
    expect(new Headers(calls[0].init.headers).get('Content-Type')).toBe('application/json');
  });

  it('exposes code and Retry-After', async () => {
    installFakeFetch(() => [429, { error: 'rate_limited' }, { 'Retry-After': '42' }]);
    const err = (await apiFetch('/api/v1/auth/login', { method: 'POST', body: '{}' }).catch((e) => e)) as ApiError;
    expect(err.code).toBe('rate_limited');
    expect(err.retryAfter).toBe(42);
    expect(router.path).toBe('/');
  });
});

describe('apiResponse', () => {
  it('returns any status as it came, with the session', async () => {
    const calls = installFakeFetch(() => [400, { error: 'bad_query' }]);
    const res = await apiResponse('/api/v1/metrics/history');
    expect(res.status).toBe(400);
    expect(await res.json()).toEqual({ error: 'bad_query' });
    expect(calls[0].init.credentials).toBe('same-origin');
    expect(router.path).toBe('/');
  });

  it('sends the router to /login on 401', async () => {
    installFakeFetch(() => [401, { error: 'unauthorized' }]);
    const res = await apiResponse('/api/v1/summary');
    expect(res.status).toBe(401);
    expect(router.path).toBe('/login');
  });
});
