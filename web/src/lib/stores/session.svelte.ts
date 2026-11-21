import { apiFetch, postJson, setCsrf } from '../api';
import { navigate } from '../router.svelte';
import { dashboard } from './dashboard.svelte';

interface AuthState {
  setup_required: boolean;
  logged_in: boolean;
  csrf: string | null;
}

class Session {
  status = $state<'loading' | 'setup' | 'anonymous' | 'authed'>('loading');

  async load(): Promise<void> {
    try {
      const s = await apiFetch<AuthState>('/api/v1/auth/state');
      setCsrf(s.csrf);
      this.status = s.setup_required ? 'setup' : s.logged_in ? 'authed' : 'anonymous';
    } catch {
      this.status = 'anonymous';
    }
  }

  async login(username: string, password: string): Promise<void> {
    const r = await postJson<{ csrf: string }>('/api/v1/auth/login', { username, password });
    setCsrf(r.csrf);
    this.status = 'authed';
    navigate('/');
  }

  async setup(code: string, username: string, password: string): Promise<void> {
    const r = await postJson<{ csrf: string }>('/api/v1/setup', { code, username, password });
    setCsrf(r.csrf);
    this.status = 'authed';
    navigate('/');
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
