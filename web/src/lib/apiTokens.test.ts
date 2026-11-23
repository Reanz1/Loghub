import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import {
  EXPIRY_OPTIONS,
  SCOPES,
  cleanOrigin,
  expiresInDays,
  newTokenBody,
  relTime,
  SCOPE_HELP,
  scopeClass,
  sortTokens,
  splitTokens,
  tagTilt,
  tokenErrorText,
  tokenSerial,
  tokenState,
  whenText,
  type ApiToken,
} from './apiTokens';

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;
const NOW = Date.UTC(2026, 10, 22, 12, 0, 0);

const tok = (o: Partial<ApiToken> = {}): ApiToken => ({
  id: 1,
  name: 'kde widget',
  scopes: ['read:metrics'],
  created_ms: NOW - DAY,
  expires_ms: null,
  last_used_ms: null,
  revoked: false,
  ...o,
});

describe('scopes', () => {
  it('are exactly the four the hub knows, in a fixed order', () => {
    expect(SCOPES).toEqual(['read:metrics', 'read:logs', 'read:integrations', 'admin']);
  });

  it('each has a one-line plain explanation', () => {
    expect(SCOPE_HELP['read:metrics']).toBe('counts, CPU and RAM; safe for widgets');
    expect(SCOPE_HELP['read:logs']).toBe('log lines; keep private');
    expect(SCOPE_HELP.admin).toBe('everything, including tokens');
    expect(SCOPE_HELP['read:integrations']).toMatch(/^\S/);
    for (const s of SCOPES) expect(SCOPE_HELP[s]).not.toMatch(/\n/);
  });

  it('stamp classes and serials', () => {
    expect(SCOPES.map(scopeClass)).toEqual(['scope-read-metrics', 'scope-read-logs', 'scope-read-integrations', 'scope-admin']);
    expect(tokenSerial(7)).toBe('No. 0007');
    expect(tokenSerial(12345)).toBe('No. 12345');
  });
});

describe('expiry', () => {
  it('offers never, 30, 90 and 365 days', () => {
    expect(EXPIRY_OPTIONS.map((o) => o.label)).toEqual(['Never', '30 days', '90 days', '365 days']);
  });

  it('maps an option to expires_in_days (none for never)', () => {
    expect(expiresInDays('never')).toBeUndefined();
    expect(expiresInDays('30')).toBe(30);
    expect(expiresInDays('90')).toBe(90);
    expect(expiresInDays('365')).toBe(365);
  });
});

describe('newTokenBody', () => {
  it('trims the name, keeps scopes in the fixed order without duplicates', () => {
    expect(newTokenBody('  grafana ', ['read:logs', 'read:metrics', 'read:logs'], '90')).toEqual({
      name: 'grafana',
      scopes: ['read:metrics', 'read:logs'],
      expires_in_days: 90,
    });
  });

  it('leaves expires_in_days out for a token that never expires', () => {
    const b = newTokenBody('ha', ['read:metrics'], 'never');
    expect(b).toEqual({ name: 'ha', scopes: ['read:metrics'] });
    expect('expires_in_days' in b).toBe(false);
  });

  it('sends admin alone: it already includes every other scope', () => {
    expect(newTokenBody('ops', ['read:logs', 'admin'], 'never').scopes).toEqual(['admin']);
  });
});

describe('relative time', () => {
  it('reads past and future times in words', () => {
    expect(relTime(NOW, NOW)).toBe('just now');
    expect(relTime(NOW - 20_000, NOW)).toBe('just now');
    expect(relTime(NOW - MIN, NOW)).toBe('1 minute ago');
    expect(relTime(NOW - 5 * MIN, NOW)).toBe('5 minutes ago');
    expect(relTime(NOW - HOUR, NOW)).toBe('1 hour ago');
    expect(relTime(NOW - 3 * HOUR, NOW)).toBe('3 hours ago');
    expect(relTime(NOW - DAY, NOW)).toBe('1 day ago');
    expect(relTime(NOW - 12 * DAY, NOW)).toBe('12 days ago');
    expect(relTime(NOW + 30 * DAY, NOW)).toBe('in 30 days');
    expect(relTime(NOW + 2 * HOUR, NOW)).toBe('in 2 hours');
  });

  it('rounds, so a token made a moment ago for 30 days expires "in 30 days"', () => {
    expect(relTime(NOW + 30 * DAY - 1500, NOW)).toBe('in 30 days');
    expect(relTime(NOW - 59.6 * MIN, NOW)).toBe('1 hour ago');
  });

  it('counts years past two years', () => {
    expect(relTime(NOW + 365 * DAY, NOW)).toBe('in 365 days');
    expect(relTime(NOW - 3 * 365 * DAY, NOW)).toBe('3 years ago');
  });

  it('says what a missing time means', () => {
    expect(whenText(null, NOW, 'never')).toBe('never');
    expect(whenText(NOW - 2 * DAY, NOW, 'never')).toBe('2 days ago');
  });
});

describe('token state and order', () => {
  it('is revoked, expired or active', () => {
    expect(tokenState(tok(), NOW)).toBe('active');
    expect(tokenState(tok({ expires_ms: NOW + DAY }), NOW)).toBe('active');
    expect(tokenState(tok({ expires_ms: NOW - 1 }), NOW)).toBe('expired');
    expect(tokenState(tok({ revoked: true, expires_ms: NOW - 1 }), NOW)).toBe('revoked');
  });

  it('lists active tokens first, newest first; expired, then revoked ones last', () => {
    const list = [
      tok({ id: 1, revoked: true, created_ms: NOW - 1 }),
      tok({ id: 2, created_ms: NOW - 5 * DAY }),
      tok({ id: 3, expires_ms: NOW - DAY, created_ms: NOW - 2 }),
      tok({ id: 4, created_ms: NOW - DAY }),
    ];
    expect(sortTokens(list, NOW).map((t) => t.id)).toEqual([4, 2, 3, 1]);
    // The input is left alone.
    expect(list.map((t) => t.id)).toEqual([1, 2, 3, 4]);
  });
});

describe('the revoked pile', () => {
  it('keeps active and expired tokens on the board and piles the revoked ones, each in list order', () => {
    const list = [
      tok({ id: 4 }),
      tok({ id: 3, expires_ms: NOW - DAY }),
      tok({ id: 2, revoked: true }),
      tok({ id: 1, revoked: true, expires_ms: NOW - DAY }),
    ];
    const { board, revoked } = splitTokens(list);
    expect(board.map((t) => t.id)).toEqual([4, 3]);
    expect(revoked.map((t) => t.id)).toEqual([2, 1]);
  });

  it('is empty when nothing is revoked', () => {
    expect(splitTokens([tok()]).revoked).toEqual([]);
  });
});

describe('tag tilt', () => {
  it('is small, stable per token and not the same for neighbours', () => {
    const tilts = [1, 2, 3, 4, 5, 6].map(tagTilt);
    for (const t of tilts) expect(Math.abs(t)).toBeLessThanOrEqual(3);
    expect(tagTilt(7)).toBe(tagTilt(7));
    for (let i = 1; i < tilts.length; i++) expect(tilts[i]).not.toBe(tilts[i - 1]);
  });
});

describe('allowed origins', () => {
  it('trims and drops trailing slashes the hub would refuse', () => {
    expect(cleanOrigin('  https://dash.example:3000/ ')).toBe('https://dash.example:3000');
    expect(cleanOrigin('http://192.0.2.5//')).toBe('http://192.0.2.5');
    expect(cleanOrigin('https://dash.example/app')).toBe('https://dash.example/app');
  });
});

describe('error text', () => {
  it('explains the API page error codes', () => {
    expect(tokenErrorText(new ApiError(400, 'invalid_name'))).toBe('Give the token a name of 1 to 64 characters.');
    expect(tokenErrorText(new ApiError(400, 'invalid_scope'))).toBe('Pick at least one scope.');
    expect(tokenErrorText(new ApiError(400, 'invalid_expiry'))).toMatch(/expiry/i);
    expect(tokenErrorText(new ApiError(400, 'invalid_origin'))).toMatch(/scheme:\/\/host\[:port\]/);
    expect(tokenErrorText(new ApiError(404, 'not_found'))).toMatch(/already/);
  });

  it('falls back to the shared texts', () => {
    expect(tokenErrorText(new ApiError(403, 'csrf'))).toBe('Request rejected. Reload the page.');
    expect(tokenErrorText(new TypeError('fetch failed'))).toBe('Could not reach the hub.');
  });
});
