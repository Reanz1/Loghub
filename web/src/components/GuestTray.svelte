<script lang="ts">
  /*
   * A guest as a corrugated cardboard tray with a label-maker strip: name,
   * kind and VMID, CPU and RAM, collector state. Stopped and offline guests
   * stay on the board and say so. The label folds the tray shut: its flaps
   * close over the contents and are taped down (lib/tray.ts).
   */
  import { flushSync } from 'svelte';
  import FoldedBox from './FoldedBox.svelte';
  import Gauge from './Gauge.svelte';
  import { collectorLabel, hostStale, isRemoved, isRunning, kindLabel, sourceStale } from '../lib/board';
  import { canAnimate, heights, modeFor, readState, run, settled, trayEls } from '../lib/tray';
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

  /** Where the tray is going (the label's state). */
  let collapsed = $state(false);
  /** Closed and at rest: the floor is out of the layout and the lid shows. */
  let shut = $state(false);
  /** A fold or unfold is running. */
  let moving = $state(false);
  let root: HTMLElement;
  let anims: Animation[] = [];
  let run_id = 0;

  const running = $derived(isRunning(host));
  const removed = $derived(isRemoved(host));
  const stale = $derived(hostStale(host));
  const collector = $derived(collectorLabel(host));
  const collectorState = $derived(!host.collector ? 'none' : host.collector.online ? 'online' : 'offline');

  // The back flap is hinged at the back rim, above the header row, so the lid
  // needs the header's height; it only changes when the header reflows.
  $effect(() => {
    const head = root.querySelector<HTMLElement>('.tray-head');
    if (!head || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(([e]) => {
      const h = e.borderBoxSize?.[0]?.blockSize ?? head.offsetHeight;
      root.style.setProperty('--head-h', `${h}px`);
    });
    ro.observe(head);
    return () => ro.disconnect();
  });

  function toggle() {
    const els = trayEls(root);
    const closing = !collapsed;
    // Mid-move: read where every part is before letting go of it.
    const from = els && anims.length > 0 ? readState(els, heights(els)) : null;
    for (const a of anims) a.cancel();
    anims = [];
    const id = ++run_id;
    collapsed = closing;
    shut = false;
    moving = true;
    flushSync();
    if (!els || !canAnimate()) return finish(id);
    anims = run(els, modeFor(), closing ? 'close' : 'open', from, heights(els));
    void settled(anims).then(() => finish(id));
  }

  function finish(id: number) {
    if (id !== run_id) return;
    shut = collapsed;
    moving = false;
    flushSync();
    for (const a of anims) a.cancel();
    anims = [];
  }
</script>

<section
  bind:this={root}
  class="tray"
  class:is-stopped={!running}
  class:is-removed={removed}
  class:is-collapsed={collapsed}
  class:is-shut={shut}
  class:is-moving={moving}
  class:is-small={sources.length === 0}
  aria-labelledby="tray-{host.id}"
>
  <header class="tray-head">
    <h2 class="tray-title" id="tray-{host.id}">
      <button
        type="button"
        class="dymo"
        aria-expanded={!collapsed}
        aria-controls="tray-floor-{host.id}"
        onclick={toggle}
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
  <div class="tray-body" data-tray-body>
    <div class="tray-well" data-tray-well>
      <div class="tray-floor" id="tray-floor-{host.id}" data-floor hidden={shut} inert={collapsed}>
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
    </div>
    <div class="tray-dark" data-dark aria-hidden="true"></div>
    <div class="tray-lid" data-lid aria-hidden="true">
      <div class="tray-cast" data-cast></div>
      <div class="tray-flap" data-flap="back"><span data-shade></span><span data-shine></span></div>
      <div class="tray-flap" data-flap="front"><span data-shade></span><span data-shine></span></div>
      <div class="tray-tape" data-tape></div>
    </div>
  </div>
</section>
