<script lang="ts">
  import GuestTray from '../components/GuestTray.svelte';
  import UnfoldedSheet from '../components/UnfoldedSheet.svelte';
  import { hiddenCounts, hiddenText, isRunning, isStoppedContainer, summary, visibleHosts, type SortKey } from '../lib/board';
  import { unpin } from '../lib/pinned';
  import { appearance } from '../lib/stores/appearance.svelte';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import type { Host, LogRow, Source } from '../lib/types';

  let query = $state('');
  let errorsOnly = $state(false);
  let sort = $state<SortKey>('name');
  let open = $state<{ source: Source; host: Host; box: HTMLElement } | null>(null);

  const NONE: LogRow[] = [];
  const linesOf = (id: number) => dashboard.linesBySource.get(id) ?? NONE;
  const skippedOf = (id: number) => dashboard.skippedBySource.get(id) ?? 0;
  const shown = $derived(
    visibleHosts(dashboard.hosts, { query, errorsOnly, sort, hideStopped: appearance.hideStopped }, linesOf),
  );
  const hidden = $derived(appearance.hideStopped ? hiddenText(hiddenCounts(dashboard.hosts)) : '');
  const finding = $derived.by(() => {
    // Hidden guests and containers are left out of the summary too.
    const hosts = appearance.hideStopped
      ? dashboard.hosts
          .filter(isRunning)
          .map((h) => ({ ...h, sources: h.sources.filter((s) => !isStoppedContainer(s)) }))
      : dashboard.hosts;
    // Every guest is hidden (the line under the trays says how many): not "No guests yet."
    if (hosts.length === 0 && dashboard.hosts.length > 0) return 'No guest is running.';
    return summary(hosts, linesOf);
  });
  const filtering = $derived(query.trim() !== '' || errorsOnly);
  const nodes = $derived([...new Set(dashboard.hosts.map((h) => h.node).filter(Boolean))]);

  function onopen(host: Host, source: Source, box: HTMLElement) {
    if (!open) open = { source, host, box };
  }

  function onclosed() {
    const box = open?.box;
    open = null;
    box?.focus();
  }
</script>

<div class="board">
  <header class="board-head">
    <div class="board-title">
      <h1>{nodes.length === 1 ? nodes[0] : 'All guests'}</h1>
      {#if dashboard.loaded}<p class="board-finding" aria-live="polite">{finding}</p>{/if}
    </div>
    <p class="live-state" class:is-live={dashboard.connected} role="status">
      {dashboard.connected ? 'Live' : 'Reconnecting…'}
    </p>
  </header>

  <form class="board-tools" role="search" onsubmit={(e) => e.preventDefault()}>
    <label class="tool tool-search">
      <span class="tool-label">Find</span>
      <input type="search" bind:value={query} placeholder="container, stack or guest" autocomplete="off" />
    </label>
    <label class="tool tool-check">
      <input type="checkbox" bind:checked={errorsOnly} />
      <span>Errors only</span>
    </label>
    <label class="tool tool-sort">
      <span class="tool-label">Sort by</span>
      <select bind:value={sort}>
        <option value="name">name</option>
        <option value="cpu">CPU</option>
        <option value="ram">RAM</option>
        <option value="errors">errors</option>
      </select>
    </label>
  </form>

  {#if dashboard.error}
    <p role="alert" class="board-error pinned-note" data-pin="0" out:unpin>
      <span class="note-pin" aria-hidden="true"></span>Could not load the board: {dashboard.error}
    </p>
  {/if}
  {#if dashboard.loaded && dashboard.hosts.length === 0}
    <p class="board-empty pinned-note" data-pin="2" out:unpin>
      <span class="note-pin" aria-hidden="true"></span>No guests yet.
      <a href="/settings/sources" data-nav>Connect Proxmox or add a collector</a>.
    </p>
  {:else if dashboard.loaded && shown.length === 0 && filtering}
    <p class="board-empty pinned-note" data-pin="1" out:unpin>
      <span class="note-pin" aria-hidden="true"></span>Nothing matches. Clear the search or turn off “Errors only”.
    </p>
  {/if}

  <!-- Wait for the hub's board options, so hidden guests and shut trays do not flash. -->
  <div class="trays">
    {#each appearance.loaded ? shown : [] as row (row.host.id)}
      <GuestTray
        host={row.host}
        sources={row.sources}
        {linesOf}
        {skippedOf}
        startClosed={appearance.traysClosed && !filtering}
        logsKnown={(s) => dashboard.logsKnown(s)}
        stoppedHidden={row.stoppedHidden}
        onopen={(s, el) => onopen(row.host, s, el)}
      />
    {/each}
  </div>
  {#if dashboard.loaded && appearance.loaded && hidden}
    <p class="board-hidden">{hidden} <a href="/settings/appearance" data-nav>Show them</a></p>
  {/if}
  <p id="fbox-hint" class="sr-only">Opens the full log.</p>
</div>

{#if open}
  <UnfoldedSheet source={open.source} host={open.host} box={open.box} {onclosed} />
{/if}
