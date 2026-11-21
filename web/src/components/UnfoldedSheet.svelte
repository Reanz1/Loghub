<script lang="ts">
  /*
   * The full log of one source: the box unfolded into a sheet. A modal
   * dialog, so the board behind is inert; Tab stays inside; Esc or Close
   * folds it back into its slot and focus returns to the box.
   */
  import { onMount, untrack } from 'svelte';
  import BoxFace from './BoxFace.svelte';
  import Gauge from './Gauge.svelte';
  import LogList from './LogList.svelte';
  import { apiFetch } from '../lib/api';
  import { kindLabel, sourceStale, stockFor } from '../lib/board';
  import { done, fold, release, unfold, PANEL_ORDER } from '../lib/fold';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import { mergeRows } from '../lib/virtual';
  import type { Host, LogRow, Source } from '../lib/types';

  let { source, host, box, onclosed }: { source: Source; host: Host; box: HTMLElement; onclosed: () => void } =
    $props();

  const PAGE = 200;
  const CAP = 20_000;

  let dlg: HTMLDialogElement;
  let phase = $state<'unfolding' | 'open' | 'folding' | 'closed'>('unfolding');
  let closeWanted = false;
  let running: Animation[] = [];
  let rows = $state.raw<LogRow[]>(untrack(() => dashboard.linesBySource.get(source.id) ?? []));
  let follow = $state(true);
  let older = $state<'idle' | 'loading' | 'done' | 'error'>('idle');
  const skipped = $derived(dashboard.skippedBySource.get(source.id) ?? 0);
  const stock = $derived(stockFor(source.stack));
  const stale = $derived(sourceStale(host, source));
  const titleId = $derived(`sheet-title-${source.id}`);

  // Live lines from the store join the sheet's own, longer buffer.
  $effect(() => {
    const live = dashboard.linesBySource.get(source.id) ?? [];
    rows = mergeRows(
      untrack(() => rows),
      live,
      CAP,
    );
  });

  async function fetchLines(before?: number): Promise<LogRow[]> {
    const q = before === undefined ? '' : `&before=${before}`;
    const r = await apiFetch<{ lines: LogRow[] }>(`/api/v1/sources/${source.id}/logs?limit=${PAGE}${q}`);
    return r.lines;
  }

  // After a reconnect or resync, lines may have been missed: refetch the
  // newest page (merge drops duplicates).
  const resyncsAtOpen = untrack(() => dashboard.resyncs);
  $effect(() => {
    if (dashboard.resyncs === resyncsAtOpen) return;
    void fetchLines()
      .then((got) => (rows = mergeRows(untrack(() => rows), got, CAP)))
      .catch(() => {
        /* best effort; live lines still arrive */
      });
  });

  async function loadOlder() {
    older = 'loading';
    try {
      const got = await fetchLines(rows[0]?.id);
      rows = mergeRows(got, rows, CAP);
      older = got.length < PAGE ? 'done' : 'idle';
    } catch {
      older = 'error';
    }
  }

  async function showSkipped() {
    try {
      rows = mergeRows(rows, await fetchLines(), CAP);
      dashboard.clearSkipped(source.id);
    } catch {
      /* the count stays; the owner can try again */
    }
  }

  function restoreBox() {
    release(running);
    delete box.dataset.out;
    document.documentElement.classList.remove('sheet-open');
  }

  function finish() {
    if (phase === 'closed') return;
    phase = 'closed';
    restoreBox();
    running = [];
    onclosed();
  }

  async function close() {
    if (phase !== 'open') {
      closeWanted = phase === 'unfolding';
      return;
    }
    phase = 'folding';
    box.scrollIntoView({ block: 'nearest' });
    running = fold(box, dlg);
    await done(running);
    if (dlg.open) dlg.close();
    finish();
  }

  onMount(() => {
    document.documentElement.classList.add('sheet-open');
    dlg.showModal();
    running = unfold(box, dlg);
    void done(running).then(() => {
      if (phase !== 'unfolding') return;
      box.dataset.out = '';
      release(running);
      running = [];
      phase = 'open';
      if (closeWanted) void close();
    });
    return () => {
      // Unmounted mid-move (e.g. logged out): never leave the box hidden.
      const wasOpen = phase !== 'closed';
      phase = 'closed';
      if (dlg.open) dlg.close();
      if (wasOpen) restoreBox();
    };
  });

  const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), select, [tabindex]:not([tabindex="-1"])';

  function onkeydown(e: KeyboardEvent) {
    if (e.key !== 'Tab') return;
    const items = [...dlg.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((n) => n.offsetParent !== null);
    if (items.length === 0) return;
    const first = items[0];
    const last = items[items.length - 1];
    const at = document.activeElement;
    if (e.shiftKey && (at === first || !dlg.contains(at))) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && (at === last || !dlg.contains(at))) {
      e.preventDefault();
      first.focus();
    }
  }
</script>

<dialog
  bind:this={dlg}
  class="sheet-dialog"
  aria-labelledby={titleId}
  aria-modal="true"
  data-phase={phase}
  oncancel={(e) => {
    e.preventDefault();
    void close();
  }}
  onclose={finish}
  {onkeydown}
>
  <div class="sheet-scrim" data-scrim aria-hidden="true"></div>
  <div class="sheet stock-{stock}" data-sheet>
    <div class="sheet-cast" data-cast aria-hidden="true"></div>
    <div class="sheet-panels" aria-hidden="true">
      <div class="panel panel-mid" data-panel="mid">
        <span class="fbox-front box-print" data-print><BoxFace {source} lines={rows} {skipped} {stale} /></span>
      </div>
      {#each PANEL_ORDER as p (p)}
        <div class="panel panel-{p}" data-panel={p}>
          {#if p === 'left'}<span class="flap-print">{host.name}, {kindLabel(host)}</span>{/if}
          <i class="panel-shade" data-shade></i>
        </div>
      {/each}
      <span class="crease crease-top"></span>
      <span class="crease crease-bottom"></span>
      <span class="crease crease-left"></span>
      <span class="crease crease-right"></span>
    </div>
    <div class="sheet-content" data-content>
      <header class="sheet-head">
        <div class="sheet-id">
          <h2 id={titleId} class="sheet-title">{source.name}</h2>
          <p class="sheet-meta">
            {#if source.stack}<span class="tag">{source.stack}</span>{/if}
            <span>{source.state}</span>
            <span>in {host.name}, {kindLabel(host)}</span>
          </p>
        </div>
        <div class="sheet-meters">
          <Gauge label="CPU" value={source.metrics?.cpu_pct} size="large" {stale} />
          <Gauge label="RAM" value={source.metrics?.mem_pct} size="large" {stale} />
        </div>
        <div class="sheet-actions">
          {#if source.logs_available}
            <button type="button" class="btn btn-toggle" aria-pressed={follow} onclick={() => (follow = !follow)}>
              Follow
            </button>
          {/if}
          <button type="button" class="btn btn-primary" onclick={() => void close()}>Close</button>
        </div>
      </header>
      <div class="sheet-body">
        {#if source.logs_available}
          <LogList {rows} label="Log of {source.name}" bind:follow {older} onolder={loadOlder} />
        {:else}
          <p class="sheet-note">logs unavailable: {source.unavailable_reason ?? 'unknown reason'}</p>
        {/if}
      </div>
      <footer class="sheet-foot">
        <span class="num">{rows.length} {rows.length === 1 ? 'line' : 'lines'} loaded</span>
        {#if skipped > 0}
          <span class="sheet-more">
            +{skipped} more, logged faster than the live view sends.
            <button type="button" class="btn btn-quiet" onclick={showSkipped}>Show them</button>
          </span>
        {/if}
        <span class="sheet-hint">{follow ? 'Following new lines' : 'Paused at this position'}</span>
      </footer>
    </div>
  </div>
  <div class="sheet-grain" aria-hidden="true"></div>
</dialog>
