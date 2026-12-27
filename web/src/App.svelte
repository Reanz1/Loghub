<script lang="ts">
  import { onMount } from 'svelte';
  import Board from './components/Board.svelte';
  import { startGuard } from './lib/guard.svelte';
  import { session } from './lib/stores/session.svelte';
  import { appearance } from './lib/stores/appearance.svelte';
  import Setup from './views/Setup.svelte';
  import Login from './views/Login.svelte';
  import ChoosePassword from './views/ChoosePassword.svelte';
  import Shell from './views/Shell.svelte';

  onMount(() => {
    appearance.apply();
    void session.load();
    return startGuard(session);
  });
</script>

<Board>
  {#if session.status === 'loading'}
    <p role="status" class="card card-status">Loading…</p>
  {:else if session.status === 'unreachable'}
    <p role="status" class="card card-status">Cannot reach the hub. Retrying…</p>
  {:else if session.status === 'setup'}
    <Setup />
  {:else if session.status === 'anonymous'}
    <Login />
  {:else if session.status === 'password_change'}
    <ChoosePassword />
  {:else}
    <Shell />
  {/if}
</Board>
