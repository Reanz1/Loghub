<script lang="ts">
  /*
   * Virtualised log: fixed 20 px rows, only the visible window in the DOM, so
   * thousands of lines scroll smoothly. "Follow" keeps the newest line in
   * view; scrolling up turns it off and scrolling back to the end turns it on.
   */
  import { tick } from 'svelte';
  import { time } from '../lib/format';
  import { windowFor } from '../lib/virtual';
  import type { LogRow } from '../lib/types';

  type Older = 'idle' | 'loading' | 'done' | 'error';
  let {
    rows,
    label,
    follow = $bindable(true),
    older = 'idle',
    onolder,
  }: { rows: LogRow[]; label: string; follow?: boolean; older?: Older; onolder?: () => void } = $props();

  const ROW = 20;
  const OLDER = 40; // height of the "load older" strip above the first row

  let el: HTMLDivElement;
  let scrollTop = $state(0);
  let height = $state(480);
  const win = $derived(windowFor(scrollTop - OLDER, height, ROW, rows.length));
  const shown = $derived(rows.slice(win.start, win.end));

  // Keep the reading position when older lines are prepended.
  let firstId: number | undefined;
  let count = 0;
  $effect.pre(() => {
    const id = rows[0]?.id;
    const n = rows.length;
    if (el && firstId !== undefined && id !== undefined && id < firstId && n > count && !follow) {
      const added = rows.findIndex((r) => r.id === firstId);
      if (added > 0) {
        void tick().then(() => {
          if (el) el.scrollTop += added * ROW;
        });
      }
    }
    firstId = id;
    count = n;
  });

  $effect(() => {
    void rows.length;
    void height; // also once the sheet is laid out and the list has its real size
    if (follow) void tick().then(() => el && (el.scrollTop = el.scrollHeight));
  });

  // Only the reader's own scrolling changes "follow": scrolling up stops it,
  // scrolling down to the end resumes it. A scroll event alone (content
  // growing, the sheet opening) never turns back on what the toggle turned off.
  // Reads the event's own element: a scroll event can still arrive after unmount.
  let lastTop = 0;
  function onscroll(e: Event) {
    const t = e.currentTarget as HTMLDivElement;
    scrollTop = t.scrollTop;
    const atEnd = t.scrollHeight - t.clientHeight - t.scrollTop < ROW;
    if (t.scrollTop < lastTop - 1 && !atEnd) follow = false;
    else if (t.scrollTop > lastTop + 1 && atEnd) follow = true;
    lastTop = t.scrollTop;
  }
</script>

<!-- Focusable so the log scrolls from the keyboard (WCAG 2.1.1). -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="ll" bind:this={el} bind:clientHeight={height} {onscroll} tabindex="0" role="region" aria-label={label}>
  <div class="ll-older">
    {#if older === 'done'}
      <span>Start of the stored log</span>
    {:else}
      <button type="button" class="btn btn-quiet" disabled={older === 'loading'} onclick={() => onolder?.()}>
        {older === 'loading' ? 'Loading older lines…' : older === 'error' ? 'Could not load. Try again' : 'Load older lines'}
      </button>
    {/if}
  </div>
  {#if rows.length === 0}
    <p class="ll-empty">No lines yet. New lines appear here as they are logged.</p>
  {/if}
  <ol class="ll-rows" style:padding-top="{win.padTop}px" style:padding-bottom="{win.padBottom}px">
    {#each shown as l (l.id)}
      <li class="line lvl-{l.level}" data-line={l.id}>
        <time class="num">{time(l.ts_ms)}</time><span class="lvl">{l.level === 'unknown' ? '' : l.level}</span><span
          class="txt">{l.text}</span>
      </li>
    {/each}
  </ol>
</div>
