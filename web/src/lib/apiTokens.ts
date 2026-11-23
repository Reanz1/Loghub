/**
 * The API page's pure helpers: token scopes and their plain explanations,
 * the new-token request body, relative times, token state and order, and the
 * error texts for the token and API settings endpoints.
 *
 * A token's secret never passes through here: it lives only in the new-token
 * dialog's state until the dialog closes.
 */
import { ApiError } from './api';
import { apiErrorText } from './format';

export const SCOPES = ['read:metrics', 'read:logs', 'read:integrations', 'admin'] as const;
export type Scope = (typeof SCOPES)[number];

/** One line each, plain words: what a token with the scope can read. */
export const SCOPE_HELP: Record<Scope, string> = {
  'read:metrics': 'counts, CPU and RAM; safe for widgets',
  'read:logs': 'log lines; keep private',
  'read:integrations': 'integration data; for a later version, nothing uses it yet',
  admin: 'everything, including tokens',
};

/** CSS class of a scope's rubber stamp, e.g. `scope-read-metrics`. */
export const scopeClass = (s: string): string => `scope-${s.replace(/[^a-z]+/g, '-')}`;

/** A token's serial as printed on its tag and ticket stub, e.g. `No. 0007`. */
export const tokenSerial = (id: number): string => `No. ${String(id).padStart(4, '0')}`;

/** A token as `GET /api/v1/tokens` lists it (never with its secret). */
export interface ApiToken {
  id: number;
  name: string;
  scopes: string[];
  created_ms: number;
  expires_ms: number | null;
  last_used_ms: number | null;
  revoked: boolean;
}

export interface ApiSettings {
  prometheus_enabled: boolean;
  allowed_origins: string[];
}

export type Expiry = 'never' | '30' | '90' | '365';
export const EXPIRY_OPTIONS: readonly { value: Expiry; label: string }[] = [
  { value: 'never', label: 'Never' },
  { value: '30', label: '30 days' },
  { value: '90', label: '90 days' },
  { value: '365', label: '365 days' },
];

/** `expires_in_days` for an expiry option; none for a token that never expires. */
export function expiresInDays(e: Expiry): number | undefined {
  return e === 'never' ? undefined : Number(e);
}

export interface NewTokenBody {
  name: string;
  scopes: Scope[];
  expires_in_days?: number;
}

/**
 * The `POST /api/v1/tokens` body: the name trimmed, scopes in the fixed order
 * without duplicates (`admin` alone, as it includes the others).
 */
export function newTokenBody(name: string, scopes: Iterable<Scope>, expiry: Expiry): NewTokenBody {
  const picked = new Set(scopes);
  const body: NewTokenBody = {
    name: name.trim(),
    scopes: picked.has('admin') ? ['admin'] : SCOPES.filter((s) => picked.has(s)),
  };
  const days = expiresInDays(expiry);
  if (days !== undefined) body.expires_in_days = days;
  return body;
}

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'}`;

/** "just now", "5 minutes ago", "in 30 days", "3 years ago". Units are rounded. */
export function relTime(ts_ms: number, now = Date.now()): string {
  const d = ts_ms - now;
  const s = Math.round(Math.abs(d) / 1000);
  if (s < 60) return 'just now';
  const m = Math.round(s / 60);
  const h = Math.round(s / 3600);
  const days = Math.round(s / 86400);
  const span =
    m < 60 ? plural(m, 'minute') : h < 24 ? plural(h, 'hour') : days < 730 ? plural(days, 'day') : plural(Math.round(days / 365), 'year');
  return d > 0 ? `in ${span}` : `${span} ago`;
}

/** `relTime`, or `none` for a time that is not set. */
export const whenText = (ts_ms: number | null, now: number, none: string): string =>
  ts_ms == null ? none : relTime(ts_ms, now);

export type TokenState = 'active' | 'expired' | 'revoked';

export function tokenState(t: ApiToken, now = Date.now()): TokenState {
  if (t.revoked) return 'revoked';
  return t.expires_ms != null && t.expires_ms <= now ? 'expired' : 'active';
}

const RANK: Record<TokenState, number> = { active: 0, expired: 1, revoked: 2 };

/** Active tokens first, then expired, then revoked; newest first within each. A new array. */
export function sortTokens(list: readonly ApiToken[], now = Date.now()): ApiToken[] {
  return [...list].sort((a, b) => RANK[tokenState(a, now)] - RANK[tokenState(b, now)] || b.created_ms - a.created_ms);
}

/**
 * The tokens on the board (active and expired: those can still be revoked)
 * and the revoked ones, which go in a pile of their own. List order is kept.
 */
export function splitTokens(list: readonly ApiToken[]): { board: ApiToken[]; revoked: ApiToken[] } {
  return { board: list.filter((t) => !t.revoked), revoked: list.filter((t) => t.revoked) };
}

/** How far a tag hangs askew on its pin, degrees (-3..3), the same for a token every time. */
export function tagTilt(id: number): number {
  let x = Math.imul(id ^ 0x9e3779b9, 0x85ebca6b);
  x = Math.imul(x ^ (x >>> 13), 0xc2b2ae35);
  x ^= x >>> 16;
  const u = (x >>> 0) / 4294967296;
  // Never quite straight: at least half a degree either way.
  const t = (u - 0.5) * 5;
  return +(t + Math.sign(t || 1) * 0.5).toFixed(2);
}

/** An origin as typed or pasted: no surrounding space, no trailing slash (the hub refuses one). */
export const cleanOrigin = (raw: string): string => raw.trim().replace(/\/+$/, '');

const TEXTS: Record<string, string> = {
  invalid_name: 'Give the token a name of 1 to 64 characters.',
  invalid_scope: 'Pick at least one scope.',
  invalid_expiry: 'Pick an expiry from the list.',
  invalid_origin:
    'An origin is scheme://host[:port]: http or https, a host, an optional port, no path. At most 32 origins.',
  not_found: 'That token is already revoked or gone.',
};

/** Text for a failed token or API settings call. */
export function tokenErrorText(err: unknown): string {
  return err instanceof ApiError && TEXTS[err.code] ? TEXTS[err.code] : apiErrorText(err);
}
