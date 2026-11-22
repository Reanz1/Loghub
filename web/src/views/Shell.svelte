<script lang="ts">
  import Wordmark from '../components/Wordmark.svelte';
  import { router, navigate } from '../lib/router.svelte';
  import { session } from '../lib/stores/session.svelte';
  import Dashboard from './Dashboard.svelte';
  import SourcesSettings from './SourcesSettings.svelte';
  import AppearanceSettings from './AppearanceSettings.svelte';
  import SecuritySettings from './SecuritySettings.svelte';

  const settings = [
    { to: '/settings/sources', label: 'Sources' },
    { to: '/settings/appearance', label: 'Appearance' },
    { to: '/settings/security', label: 'Security' },
  ];
  let menuOpen = $state(false);

  function go(e: MouseEvent, to: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    menuOpen = false;
    navigate(to);
  }

  /** In-app links inside views (`<a data-nav>`) use the router too. */
  function onclick(e: MouseEvent) {
    const a = (e.target as Element | null)?.closest?.('a[data-nav]');
    if (a instanceof HTMLAnchorElement) go(e, a.pathname);
  }
</script>

<div class="shell">
  <nav class="side" aria-label="Main" class:is-open={menuOpen}>
    <div class="side-card">
      <a href="/" class="side-home" onclick={(e) => go(e, '/')} aria-label="Loghub, dashboard"><Wordmark /></a>
      <button type="button" class="btn side-menu" aria-expanded={menuOpen} aria-controls="side-links" onclick={() => (menuOpen = !menuOpen)}>
        Menu
      </button>
      <div class="side-links" id="side-links">
        <ul>
          <li><a href="/" aria-current={router.path === '/' ? 'page' : undefined} onclick={(e) => go(e, '/')}>Dashboard</a></li>
        </ul>
        <p class="side-group">Settings</p>
        <ul>
          {#each settings as l (l.to)}
            <li>
              <a href={l.to} aria-current={router.path === l.to ? 'page' : undefined} onclick={(e) => go(e, l.to)}>{l.label}</a>
            </li>
          {/each}
        </ul>
        <button type="button" class="btn btn-quiet side-out" onclick={() => session.logout()}>Sign out</button>
      </div>
    </div>
  </nav>
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
  <main class="felt" {onclick}>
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
