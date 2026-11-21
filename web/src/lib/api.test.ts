import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError, apiFetch, setCsrf } from './api';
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

  it('401_routes_to_login', async () => {
    installFakeFetch(() => [401, { error: 'unauthorized' }]);
    const err = (await apiFetch('/api/v1/dashboard').catch((e) => e)) as ApiError;
    expect(err).toBeInstanceOf(ApiError);
    expect(err.status).toBe(401);
    expect(err.code).toBe('unauthorized');
    expect(router.path).toBe('/login');
  });

  it('exposes code and Retry-After', async () => {
    installFakeFetch(() => [429, { error: 'rate_limited' }, { 'Retry-After': '42' }]);
    const err = (await apiFetch('/api/v1/auth/login', { method: 'POST', body: '{}' }).catch((e) => e)) as ApiError;
    expect(err.code).toBe('rate_limited');
    expect(err.retryAfter).toBe(42);
    expect(router.path).toBe('/');
  });
});
