<script lang="ts">
  import { onMount } from 'svelte';
  import { router, navigate } from './lib/router.svelte';
  import { session } from './lib/stores/session.svelte';
  import { appearance } from './lib/stores/appearance.svelte';
  import { dashboard } from './lib/stores/dashboard.svelte';
  import Setup from './views/Setup.svelte';
  import Login from './views/Login.svelte';
  import Shell from './views/Shell.svelte';

  onMount(() => {
    appearance.apply();
    void session.load();
  });

  // Route guard: send the user to the screen their session state allows.
  $effect(() => {
    const s = session.status;
    const p = router.path;
    if (s === 'loading') return;
    if (s === 'setup' && p !== '/setup') navigate('/setup', true);
    else if (s === 'anonymous' && p !== '/login') navigate('/login', true);
    else if (s === 'authed' && (p === '/login' || p === '/setup')) navigate('/', true);
  });

  // Live data and appearance only while signed in.
  $effect(() => {
    if (session.status !== 'authed') return;
    void appearance.load().catch(() => {});
    dashboard.start();
    return () => dashboard.stop();
  });
</script>

{#if session.status === 'loading'}
  <p role="status" class="narrow">Loading…</p>
{:else if session.status === 'setup'}
  <Setup />
{:else if session.status === 'anonymous'}
  <Login />
{:else}
  <Shell />
{/if}
