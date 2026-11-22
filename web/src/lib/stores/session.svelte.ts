import { ApiError, apiFetch, postJson, setCsrf, setUnauthorizedHandler } from '../api';
import { navigate } from '../router.svelte';
import { dashboard } from './dashboard.svelte';

interface AuthState {
  setup_required: boolean;
  logged_in: boolean;
  csrf: string | null;
}

export const RETRY_MS = 5000;

export class Session {
  status = $state<'loading' | 'unreachable' | 'setup' | 'anonymous' | 'authed'>('loading');
  private retry: ReturnType<typeof setTimeout> | null = null;

  constructor() {
    setUnauthorizedHandler(() => {
      if (this.status === 'authed') this.status = 'anonymous';
    });
  }

  /** Reads /auth/state. */
  async load(): Promise<void> {
    if (this.retry) clearTimeout(this.retry);
    this.retry = null;
    try {
      const s = await apiFetch<AuthState>('/api/v1/auth/state');
      setCsrf(s.csrf);
      this.status = s.setup_required ? 'setup' : s.logged_in ? 'authed' : 'anonymous';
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

  private async enter(path: string, body: object): Promise<void> {
    const r = await postJson<{ csrf: string }>(path, body);
    setCsrf(r.csrf);
    this.status = 'authed';
    navigate('/');
  }

  login(username: string, password: string): Promise<void> {
    return this.enter('/api/v1/auth/login', { username, password });
  }

  setup(code: string, username: string, password: string): Promise<void> {
    return this.enter('/api/v1/setup', { code, username, password });
  }

  async logout(): Promise<void> {
    try {
      await postJson('/api/v1/auth/logout', {});
    } finally {
      setCsrf(null);
      dashboard.reset();
      this.status = 'anonymous';
      navigate('/login');
    }
  }
}

export const session = new Session();
