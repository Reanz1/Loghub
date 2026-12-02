<script lang="ts">
  /*
   * A guest as a corrugated cardboard tray with its name on a postage stamp
   * glued to it (lib/stamp.ts): name, kind and VMID, CPU and RAM, collector
   * state; a stopped guest's stamp is postmarked. Stopped and
   * offline guests stay on the board and say so on a note pinned in the tray
   * until that changes (lib/pinned.ts). The stamp folds the tray shut:
   * its flaps close over the contents and are taped down (lib/tray.ts).
   * A tray can start shut (Settings, Appearance); shut with nothing to read,
   * it says so in a few words of paint marker on the tape.
   */
  import { flushSync, untrack, type Snippet } from 'svelte';
  import FoldedBox from './FoldedBox.svelte';
  import Gauge from './Gauge.svelte';
  import StampArt from './StampArt.svelte';
  import { collectorLabel, hostStale, isRemoved, isRunning, kindLabel, sourceStale } from '../lib/board';
  import { lookOf, unpin } from '../lib/pinned';
  import { stampLook } from '../lib/stamp';
  import { canAnimate, heights, modeFor, readState, release, run, settled, trayEls } from '../lib/tray';
  import type { Host, LogRow, Source } from '../lib/types';

  let {
    host,
    sources,
    linesOf,
    skippedOf,
    onopen,
    startClosed = false,
    logsKnown = () => true,
    stoppedHidden = 0,
  }: {
    host: Host;
    sources: Source[];
    linesOf: (id: number) => LogRow[];
    skippedOf: (id: number) => number;
    onopen: (source: Source, el: HTMLElement) => void;
    /** Folded shut or open, until the reader toggles this tray. */
    startClosed?: boolean;
    /** The source's history has arrived, so "no lines" really means none. */
    logsKnown?: (s: Source) => boolean;
    /** Containers kept off this tray for being stopped. */
    stoppedHidden?: number;
  } = $props();

  /** Where the tray is going (the label's state). */
  let collapsed = $state(untrack(() => startClosed));
  /** Closed and at rest: the floor is out of the layout and the lid shows. */
  let shut = $state(untrack(() => startClosed));
  /** A fold or unfold is running. */
  let moving = $state(false);
  let root: HTMLElement;
  let anims: Animation[] = [];
  let run_id = 0;
  /** The reader has toggled this tray; from then on startClosed no longer moves it. */
  let touched = false;

  // Follow startClosed (the hub's setting arriving, a search opening the
  // trays) until the reader takes over; no animation for these.
  $effect(() => {
    const want = startClosed;
    untrack(() => {
      if (touched || collapsed === want) return;
      release(anims);
      anims = [];
      run_id++;
      collapsed = want;
      shut = want;
      moving = false;
    });
  });

  const running = $derived(isRunning(host));
  const removed = $derived(isRemoved(host));
  const stale = $derived(hostStale(host));
  const collector = $derived(collectorLabel(host));
  const look = $derived(lookOf(host.id));
  const stamp = $derived(stampLook(host));
  /** No log lines on any of the guest's sources, hidden ones included (true with none), once known. */
  const noLogs = $derived(host.sources.every((s) => logsKnown(s) && linesOf(s.id).length === 0));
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
    touched = true;
    const els = trayEls(root);
    const closing = !collapsed;
    // Mid-move: read where every part is before letting go of it.
    const from = els && anims.length > 0 ? readState(els, heights(els)) : null;
    release(anims);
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
    release(anims);
    anims = [];
  }
</script>

{#snippet note(body: Snippet)}
  <p class="tray-note pinned-note" style:--tilt="{look.note}deg" data-pin={look.pin} out:unpin>
    <span class="note-pin" aria-hidden="true"></span>
    {@render body()}
  </p>
{/snippet}
{#snippet removedNote()}Removed from Proxmox. Its stored logs stay until they age out.{/snippet}
{#snippet stoppedNote()}Stopped. Its figures and logs come back when it starts.{/snippet}
{#snippet stoppedContainersNote()}Its containers are all stopped.{/snippet}
{#snippet filterNote()}No boxes match the filter.{/snippet}
{#snippet collectorNote()}
  Proxmox reports its CPU and RAM. For logs, <a href="/settings/sources" data-nav>add a collector</a>.
{/snippet}
{#snippet emptyNote()}The collector found no log sources yet.{/snippet}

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
        class="tray-label"
        aria-expanded={!collapsed}
        aria-controls="tray-floor-{host.id}"
        style:--stamp-tilt="{stamp.tilt}deg"
        style:--frame={stamp.palette.frame}
        style:--sky-ink={stamp.palette.skyInk}
        onclick={toggle}
      >
        <span class="stamp-paper">
          <span class="stamp-frame">
            <span class="stamp-picture">
              <StampArt look={stamp} />
              {#if host.vmid != null}<span class="stamp-value" aria-hidden="true">{host.vmid}</span>{/if}
              {#if host.node}<span class="stamp-country" aria-hidden="true">{host.node}</span>{/if}
            </span>
            <span class="stamp-band">
              <span class="tray-label-name">{host.name}</span>
              <svg class="tray-label-fold" viewBox="0 0 8 5" aria-hidden="true" focusable="false"><path d="M0 0h8L4 5z" /></svg>
            </span>
          </span>
          {#if !running}
            <!-- the cancellation: a round date stamp and wavy lines, struck over the stamp -->
            <svg class="postmark" viewBox="0 0 120 56" aria-hidden="true" focusable="false">
              <g fill="none" stroke="currentColor">
                <circle cx="30" cy="31" r="20" stroke-width="2" />
                <circle cx="30" cy="31" r="16" stroke-width="0.9" />
                <path d="M14.5 25.5 h31 M14.5 36.5 h31" stroke-width="1.1" />
                <path
                  d="M54 22 q7 -3.6 14 0 t14 0 t14 0 t14 0 t14 0 M54 30 q7 -3.6 14 0 t14 0 t14 0 t14 0 t14 0 M54 38 q7 -3.6 14 0 t14 0 t14 0 t14 0 t14 0 M54 46 q7 -3.6 14 0 t14 0 t14 0 t14 0 t14 0"
                  stroke-width="2.2"
                />
              </g>
              <text x="30" y="34" fill="currentColor" text-anchor="middle" font-size="8.5" font-weight="800" letter-spacing="0.3">
                {(host.status ?? '').toUpperCase()}
              </text>
            </svg>
          {/if}
        </span>
        <span class="sr-only">{collapsed ? ', folded shut' : ''}{collapsed && noLogs ? ', no logs' : ''}</span>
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
    {#if shut && noLogs}<span class="tray-nologs" aria-hidden="true">no logs</span>{/if}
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
          {@render note(removedNote)}
        {:else if !running}
          {@render note(stoppedNote)}
        {:else if stoppedHidden > 0 && stoppedHidden === host.sources.length}
          {@render note(stoppedContainersNote)}
        {:else if host.sources.length > 0}
          {@render note(filterNote)}
        {:else if !host.collector}
          {@render note(collectorNote)}
        {:else}
          {@render note(emptyNote)}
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
