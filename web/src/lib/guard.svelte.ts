import { navigate, router } from './router.svelte';
import { appearance } from './stores/appearance.svelte';
import { dashboard } from './stores/dashboard.svelte';
import type { Session } from './stores/session.svelte';

/**
 * Route guard and live-data lifecycle, driven by the session state.
 * Returns a disposer.
 */
export function startGuard(session: Session): () => void {
  return $effect.root(() => {
    $effect(() => {
      const s = session.status;
      const p = router.path;
      if (s === 'loading' || s === 'unreachable') return;
      if (s === 'setup' && p !== '/setup') navigate('/setup', true);
      else if (s === 'anonymous' && p !== '/login') navigate('/login', true);
      else if ((s === 'authed' || s === 'password_change') && (p === '/login' || p === '/setup')) navigate('/', true);
    });

    // Live data and appearance only while signed in.
    $effect(() => {
      if (session.status !== 'authed') return;
      void appearance.load().catch(() => {});
      dashboard.start(undefined, {
        checkSession: () => session.check(),
        onLoggedOut: () => {
          session.status = 'anonymous';
        },
      });
      return () => dashboard.stop();
    });
  });
}
