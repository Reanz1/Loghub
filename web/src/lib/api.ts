import { navigate } from './router.svelte';

export class ApiError extends Error {
  constructor(
    public status: number,
    public code: string,
    /** Seconds from `Retry-After`, when sent. */
    public retryAfter: number | null = null,
  ) {
    super(`${status} ${code}`);
    this.name = 'ApiError';
  }
}

let csrf: string | null = null;
export const setCsrf = (t: string | null): void => {
  csrf = t;
};
let onUnauthorized: (() => void) | null = null;
/** Registered by the session store: called on any 401 other than a failed login. */
export const setUnauthorizedHandler = (fn: (() => void) | null): void => {
  onUnauthorized = fn;
};

const LOGIN_PATH = '/api/v1/auth/login';

/**
 * Request to the hub with the session, answered as it came (any status, any
 * body). Non-GET requests carry `X-CSRF-Token` and a JSON content type. A 401
 * sends the router to `/login`.
 */
export async function apiResponse(path: string, init: RequestInit = {}): Promise<Response> {
  const method = (init.method ?? 'GET').toUpperCase();
  const headers = new Headers(init.headers);
  if (method !== 'GET' && method !== 'HEAD') {
    if (csrf) headers.set('X-CSRF-Token', csrf);
    if (init.body != null && !headers.has('Content-Type')) {
      headers.set('Content-Type', 'application/json');
    }
  }
  const res = await fetch(path, { ...init, method, headers, credentials: 'same-origin' });
  if (res.status === 401 && path !== LOGIN_PATH) {
    csrf = null;
    onUnauthorized?.();
    navigate('/login');
  }
  return res;
}

/** JSON request to the hub (see `apiResponse`); a non-2xx answer throws `ApiError`. */
export async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
  const res = await apiResponse(path, init);
  if (!res.ok) {
    let code = 'error';
    try {
      const body = await res.json();
      if (body && typeof body.error === 'string') code = body.error;
    } catch {
      /* non-JSON error body */
    }
    const ra = Number(res.headers.get('Retry-After'));
    throw new ApiError(res.status, code, Number.isFinite(ra) && ra > 0 ? ra : null);
  }
  if (res.status === 204) return undefined as T;
  return (await res.json()) as T;
}

export const postJson = <T>(path: string, body: unknown, method = 'POST') =>
  apiFetch<T>(path, { method, body: JSON.stringify(body) });
