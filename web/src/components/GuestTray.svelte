<script lang="ts">
  /*
   * A guest as a corrugated cardboard tray with a label-maker strip: name,
   * kind and VMID, CPU and RAM, collector state. Stopped and offline guests
   * stay on the board and say so. The label folds the tray shut.
   */
  import FoldedBox from './FoldedBox.svelte';
  import Gauge from './Gauge.svelte';
  import { collectorLabel, hostStale, isRemoved, isRunning, kindLabel, sourceStale } from '../lib/board';
  import type { Host, LogRow, Source } from '../lib/types';

  let {
    host,
    sources,
    linesOf,
    skippedOf,
    onopen,
  }: {
    host: Host;
    sources: Source[];
    linesOf: (id: number) => LogRow[];
    skippedOf: (id: number) => number;
    onopen: (source: Source, el: HTMLElement) => void;
  } = $props();

  let collapsed = $state(false);
  const running = $derived(isRunning(host));
  const removed = $derived(isRemoved(host));
  const stale = $derived(hostStale(host));
  const collector = $derived(collectorLabel(host));
  const collectorState = $derived(!host.collector ? 'none' : host.collector.online ? 'online' : 'offline');
</script>

<section class="tray" class:is-stopped={!running} class:is-removed={removed} class:is-collapsed={collapsed} class:is-small={sources.length === 0} aria-labelledby="tray-{host.id}">
  <header class="tray-head">
    <h2 class="tray-title" id="tray-{host.id}">
      <button
        type="button"
        class="dymo"
        aria-expanded={!collapsed}
        aria-controls="tray-floor-{host.id}"
        onclick={() => (collapsed = !collapsed)}
      >
        <span class="dymo-name">{host.name}</span>
        <span class="sr-only">{collapsed ? ', folded shut' : ''}</span>
      </button>
    </h2>
    <span class="tray-kind">{kindLabel(host)}{host.node ? ` on ${host.node}` : ''}</span>
    {#if running}
      <span class="tray-meters">
        <Gauge label="CPU" value={host.metrics?.cpu_pct} {stale} />
        <Gauge label="RAM" value={host.metrics?.mem_pct} {stale} />
      </span>
    {:else}
      <span class="stamp tray-stamp">{host.status}</span>
    {/if}
    <span class="sticker sticker-{collectorState}">{collector}</span>
  </header>
  {#if !collapsed}
    <div class="tray-floor" id="tray-floor-{host.id}">
      {#if sources.length > 0}
        <div class="tray-boxes">
          {#each sources as s (s.id)}
            <FoldedBox
              source={s}
              lines={linesOf(s.id)}
              skipped={skippedOf(s.id)}
              stale={sourceStale(host, s)}
              onopen={(el) => onopen(s, el)}
            />
          {/each}
        </div>
      {:else if removed}
        <p class="tray-note">Removed from Proxmox. Its stored logs stay until they age out.</p>
      {:else if !running}
        <p class="tray-note">Stopped. Its figures and logs come back when it starts.</p>
      {:else if host.sources.length > 0}
        <p class="tray-note">No boxes match the filter.</p>
      {:else if !host.collector}
        <p class="tray-note">
          Proxmox reports its CPU and RAM. For logs, <a href="/settings/sources" data-nav>add a collector</a>.
        </p>
      {:else}
        <p class="tray-note">The collector found no log sources yet.</p>
      {/if}
    </div>
  {/if}
</section>
