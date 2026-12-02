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
  import { errorCount, isUpdatesLog, kindLabel, sourceStale, sourceTag, stockFor, unavailableText } from '../lib/board';
  import { done, fold, release, unfold, type PanelId } from '../lib/fold';
  import { boxCrinkle, crinkleUrl, packetVars } from '../lib/paper';
  import { time } from '../lib/format';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import { mergeRows } from '../lib/virtual';
  import { plural } from '../lib/words';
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
  const stock = $derived(stockFor(sourceTag(source)));
  const updates = $derived(isUpdatesLog(source));
  const tag = $derived(sourceTag(source));
  const stateText = $derived(updates ? 'update log' : source.state);
  const stale = $derived(sourceStale(host, source));
  const titleId = $derived(`sheet-title-${source.id}`);
  // The same creases as the box on the board (its outside), and the sheet's
  // own across the inside, continuous over the panels.
  const crinkle = $derived(boxCrinkle(source.id));
  const crinkleIn = $derived(crinkleUrl(source.id + 7919, { w: 1040, h: 840, count: 15, strength: 0.9 }));
  const packetStyle = $derived(packetVars(source.id));
  const tail = $derived(rows.slice(-9));
  const errors = $derived(errorCount(rows));
  // Which edges of each face are creases (t r b l, as the face is drawn), so
  // the folds show along them while the sheet opens. The outside faces are
  // turned over, so their edges swap.
  const CREASED: Record<PanelId, { in: string; out: string }> = {
    l0: { in: 'b r', out: '' },
    r0: { in: 'b l', out: 'b r' },
    l1: { in: 't b r', out: '' },
    r1: { in: 't b l', out: 't b r' },
    l2: { in: 't r', out: 'b r' },
    r2: { in: 't l', out: 't r' },
  };
  const edges = (list: string) => list.split(' ').filter(Boolean).map((e) => `c-${e}`).join(' ');
  // A turning fold throws a shadow on the paper it opens from.
  const SHADOWED: Partial<Record<string, 'top' | 'bottom' | 'right'>> = {
    'l2-out': 'top',
    'r1-out': 'bottom',
    'l0-in': 'right',
    'l1-in': 'right',
    'l2-in': 'right',
  };
  const crinkleOut = $derived(crinkleUrl(source.id + 104729, { w: 1040, h: 840, count: 16, strength: 1.35 }));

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

{#snippet leaf(id: PanelId)}
  <div class="leaf leaf-{id}" data-base={id === 'l1' ? '' : undefined}>
    {@render face(id, 'in')}
    {#if id !== 'l1'}{@render face(id, 'out')}{/if}
  </div>
{/snippet}

{#snippet face(id: PanelId, side: 'in' | 'out')}
  {@const key = `${id}-${side}`}
  <div class="face face-{side} {edges(CREASED[id][side])}" data-face={key}>
    {#if side === 'out'}
      <!-- The outside of the sheet is printed like a leaflet, so the paper
           never turns up blank while it opens. -->
      {#if id === 'l0'}
        <span class="fbox-front box-print" data-print><BoxFace {source} lines={rows} {skipped} {stale} /></span>
      {:else if id === 'r0'}
        <span class="leaflet leaflet-title">
          <span class="leaflet-name">{source.name}</span>
          <span class="leaflet-meta">
            {#if tag}<span class="tag">{tag}</span>{/if}
            <span>{stateText}</span>
          </span>
        </span>
      {:else if id === 'r1'}
        <span class="leaflet leaflet-meters">
          {#if !updates}
            <Gauge label="CPU" value={source.metrics?.cpu_pct} size="large" {stale} />
            <Gauge label="RAM" value={source.metrics?.mem_pct} size="large" {stale} />
          {/if}
          <span class="flap-print">{host.name}, {kindLabel(host)}</span>
        </span>
      {:else if id === 'r2'}
        <span class="leaflet leaflet-tail">
          {#each tail as l (l.id)}
            <span class="line lvl-{l.level}"><time class="num">{time(l.ts_ms)}</time> <span class="txt">{l.text}</span></span>
          {/each}
        </span>
      {:else if id === 'l2'}
        <span class="leaflet leaflet-back">
          <span class="leaflet-host">{host.name}</span>
          <span class="leaflet-kind">{kindLabel(host)}</span>
          <span class="stamp">{errors > 0 ? plural(errors, 'error') : 'all clear'}</span>
        </span>
      {/if}
    {/if}
    {#if SHADOWED[key]}<i class="cast-on cast-on-{SHADOWED[key]}" data-cast-on={SHADOWED[key]}></i>{/if}
    <i class="shade" data-shade></i><i class="shine" data-shine></i>
  </div>
{/snippet}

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
  <div
    class="sheet stock-{stock}"
    data-sheet
    style={packetStyle}
    style:--crinkle={crinkle}
    style:--crinkle-in={crinkleIn}
    style:--crinkle-out={crinkleOut}
  >
    <div class="sheet-cast" data-cast aria-hidden="true"></div>
    <div class="sheet-air" data-air aria-hidden="true"></div>
    <!-- A map fold, two columns by three rows. Folded: the right column over
         the left, then the bottom row up and the top row down over the middle
         left panel, which stays put. -->
    <div class="sheet-panels" aria-hidden="true">
      <div class="fold">
        {@render leaf('l1')}
        <div class="hinge hinge-col hinge-mid" data-hinge="right">{@render leaf('r1')}</div>
        <div class="hinge hinge-row hinge-top" data-hinge="top">
          {@render leaf('l0')}
          <div class="hinge hinge-col" data-hinge="right">{@render leaf('r0')}</div>
        </div>
        <div class="hinge hinge-row hinge-bottom" data-hinge="bottom">
          {@render leaf('l2')}
          <div class="hinge hinge-col" data-hinge="right">{@render leaf('r2')}</div>
        </div>
      </div>
    </div>
    <!-- What the folds left in the paper: a valley and a ridge line each. The
         rows were folded as a double layer, so their creases turn from valley
         to ridge where they cross the column crease. -->
    <div class="sheet-creases" data-creases aria-hidden="true">
      <i class="crease crease-v"></i>
      <i class="crease crease-h crease-h1 is-valley"></i>
      <i class="crease crease-h crease-h1 is-ridge"></i>
      <i class="crease crease-h crease-h2 is-valley"></i>
      <i class="crease crease-h crease-h2 is-ridge"></i>
      <i class="crease-x crease-x1"></i>
      <i class="crease-x crease-x2"></i>
    </div>
    <div class="sheet-content" data-content>
      <header class="sheet-head">
        <div class="sheet-id">
          <h2 id={titleId} class="sheet-title">{source.name}</h2>
          <p class="sheet-meta">
            {#if tag}<span class="tag">{tag}</span>{/if}
            <span>{stateText}</span>
            <span>in {host.name}, {kindLabel(host)}</span>
          </p>
        </div>
        {#if !updates}
          <div class="sheet-meters">
            <Gauge label="CPU" value={source.metrics?.cpu_pct} size="large" {stale} />
            <Gauge label="RAM" value={source.metrics?.mem_pct} size="large" {stale} />
          </div>
        {/if}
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
          <p class="sheet-note">{unavailableText(source)}</p>
        {/if}
      </div>
      <footer class="sheet-foot">
        <span class="num">{plural(rows.length, 'line')} loaded</span>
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
