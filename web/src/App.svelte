<script lang="ts">
  import { onMount } from 'svelte';
  import { startGuard } from './lib/guard.svelte';
  import { session } from './lib/stores/session.svelte';
  import { appearance } from './lib/stores/appearance.svelte';
  import Setup from './views/Setup.svelte';
  import Login from './views/Login.svelte';
  import Shell from './views/Shell.svelte';

  onMount(() => {
    appearance.apply();
    void session.load();
    return startGuard(session);
  });
</script>

{#if session.status === 'loading'}
  <p role="status" class="narrow">Loading…</p>
{:else if session.status === 'unreachable'}
  <p role="status" class="narrow">Cannot reach the hub. Retrying…</p>
{:else if session.status === 'setup'}
  <Setup />
{:else if session.status === 'anonymous'}
  <Login />
{:else}
  <Shell />
{/if}
