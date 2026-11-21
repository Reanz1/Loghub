import { ApiError } from './api';

export function pct(v: number | null | undefined): string {
  return v == null || !Number.isFinite(v) ? '–' : `${v.toFixed(0)}%`;
}

export function time(ts_ms: number): string {
  return new Date(ts_ms).toLocaleTimeString([], { hour12: false });
}

export function ago(ts_ms: number | null, now = Date.now()): string {
  if (ts_ms == null) return 'never';
  const s = Math.max(0, Math.round((now - ts_ms) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

/** Human text for an API error code. */
export function errorText(code: string): string {
  const map: Record<string, string> = {
    bad_setup_code: 'The setup code is wrong.',
    already_set_up: 'Loghub is already set up.',
    password_too_short: 'Password must be at least 12 characters.',
    password_too_long: 'Password is too long (max 1024 bytes).',
    invalid_username: 'Username must be 1 to 64 characters.',
    invalid_credentials: 'Wrong username or password.',
    rate_limited: 'Too many attempts.',
    bad_url: 'URL must be a valid https:// address.',
    bad_token_id: 'Token ID must look like user@realm!name.',
    bad_token_secret: 'Token secret is not valid.',
    bad_fingerprint: 'Fingerprint is not valid.',
    token_secret_required: 'Enter the token secret.',
    unauthorized: 'Your session expired.',
    csrf: 'Request rejected. Reload the page.',
  };
  return map[code] ?? `Request failed (${code}).`;
}

/** Text for any failure of an API call: the code's text, or a network fallback. */
export function apiErrorText(err: unknown): string {
  return err instanceof ApiError ? errorText(err.code) : 'Could not reach the hub.';
}

/** Like `apiErrorText`, plus the retry delay of a rate-limited sign-in. */
export function authErrorText(err: unknown): string {
  if (err instanceof ApiError && err.code === 'rate_limited' && err.retryAfter) {
    return `${errorText(err.code)} Try again in ${err.retryAfter} seconds.`;
  }
  return apiErrorText(err);
}
