<script lang="ts">
  import { router, navigate } from '../lib/router.svelte';
  import { session } from '../lib/stores/session.svelte';
  import Dashboard from './Dashboard.svelte';
  import SourcesSettings from './SourcesSettings.svelte';
  import AppearanceSettings from './AppearanceSettings.svelte';
  import SecuritySettings from './SecuritySettings.svelte';

  const links = [
    { to: '/', label: 'Dashboard' },
    { to: '/settings/sources', label: 'Sources' },
    { to: '/settings/appearance', label: 'Appearance' },
    { to: '/settings/security', label: 'Security' },
  ];

  function go(e: MouseEvent, to: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    navigate(to);
  }
</script>

<div class="shell">
  <nav aria-label="Main">
    <p><strong>Loghub</strong></p>
    <ul>
      <li><a href="/" aria-current={router.path === '/' ? 'page' : undefined} onclick={(e) => go(e, '/')}>Dashboard</a></li>
    </ul>
    <p class="muted">Settings</p>
    <ul>
      {#each links.slice(1) as l (l.to)}
        <li>
          <a href={l.to} aria-current={router.path === l.to ? 'page' : undefined} onclick={(e) => go(e, l.to)}>{l.label}</a>
        </li>
      {/each}
    </ul>
    <p><button type="button" onclick={() => session.logout()}>Sign out</button></p>
  </nav>
  <main>
    {#if router.path === '/settings/sources'}
      <SourcesSettings />
    {:else if router.path === '/settings/appearance'}
      <AppearanceSettings />
    {:else if router.path === '/settings/security'}
      <SecuritySettings />
    {:else}
      <Dashboard />
    {/if}
  </main>
</div>
