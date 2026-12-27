import { ApiError, apiFetch, postJson, setCsrf, setUnauthorizedHandler } from '../api';
import { navigate } from '../router.svelte';
import { dashboard } from './dashboard.svelte';

interface AuthState {
  setup_required: boolean;
  logged_in: boolean;
  csrf: string | null;
  must_change?: boolean;
  username?: string | null;
}

export const RETRY_MS = 5000;

export class Session {
  /** `password_change`: signed in with a temporary password. */
  status = $state<'loading' | 'unreachable' | 'setup' | 'anonymous' | 'password_change' | 'authed'>('loading');
  /** The admin's username; empty while signed out. */
  username = $state('');
  private retry: ReturnType<typeof setTimeout> | null = null;

  constructor() {
    setUnauthorizedHandler(() => {
      if (this.status === 'authed' || this.status === 'password_change') {
        this.username = '';
        this.status = 'anonymous';
      }
    });
  }

  /** Reads /auth/state. */
  async load(): Promise<void> {
    if (this.retry) clearTimeout(this.retry);
    this.retry = null;
    try {
      const s = await apiFetch<AuthState>('/api/v1/auth/state');
      setCsrf(s.csrf);
      this.username = s.username?.trim() ?? '';
      this.status = s.setup_required
        ? 'setup'
        : !s.logged_in
          ? 'anonymous'
          : s.must_change
            ? 'password_change'
            : 'authed';
    } catch (e) {
      if (e instanceof ApiError) {
        this.status = 'anonymous';
      } else {
        this.status = 'unreachable';
        this.retry = setTimeout(() => void this.load(), RETRY_MS);
      }
    }
  }

  /** True while the session is valid (used by the live client). Network errors count as valid. */
  async check(): Promise<boolean> {
    try {
      const s = await apiFetch<AuthState>('/api/v1/auth/state');
      setCsrf(s.csrf);
      return s.logged_in;
    } catch {
      return true;
    }
  }

  private async enter(path: string, body: { username: string; [key: string]: string }): Promise<void> {
    const r = await postJson<{ csrf: string; must_change?: boolean }>(path, body);
    setCsrf(r.csrf);
    this.username = body.username.trim();
    this.status = r.must_change ? 'password_change' : 'authed';
    navigate('/');
  }

  login(username: string, password: string): Promise<void> {
    return this.enter('/api/v1/auth/login', { username, password });
  }

  setup(code: string, username: string, password: string): Promise<void> {
    return this.enter('/api/v1/setup', { code, username, password });
  }

  /** Has the hub write a temporary password to its log. */
  async forgotPassword(): Promise<void> {
    await postJson('/api/v1/auth/forgot', {});
  }

  /**
   * `current` is left out after a temporary-password sign-in. The hub replaces
   * the session; answers how many API tokens still work. The caller moves on
   * from `password_change` once the user has seen that.
   */
  async changePassword(next: string, current?: string): Promise<number> {
    const r = await postJson<{ csrf: string; api_tokens: number }>('/api/v1/auth/password', { current, new: next });
    setCsrf(r.csrf);
    return r.api_tokens;
  }

  async logout(): Promise<void> {
    try {
      await postJson('/api/v1/auth/logout', {});
    } finally {
      setCsrf(null);
      dashboard.reset();
      this.username = '';
      this.status = 'anonymous';
      navigate('/login');
    }
  }
}

export const session = new Session();
