<script lang="ts">
  /*
   * What is printed on a box's front: the tuck flap with the name and stack,
   * then CPU and RAM and the last four lines. Used on the folded box and,
   * printed large, on the sheet while it unfolds, so the moving paper is
   * visibly the same box.
   */
  import Gauge from './Gauge.svelte';
  import { isUpdatesLog, sourceTag, unavailableText } from '../lib/board';
  import { dateTime, time } from '../lib/format';
  import type { LogRow, Source } from '../lib/types';

  let {
    source,
    lines,
    skipped = 0,
    stale = false,
  }: { source: Source; lines: LogRow[]; skipped?: number; stale?: boolean } = $props();
  const last = $derived(lines.slice(-4));
  const running = $derived(source.state === 'running');
  const updates = $derived(isUpdatesLog(source));
  const tag = $derived(sourceTag(source));
  const lastTs = $derived(lines.at(-1)?.ts_ms ?? null);
</script>

<span class="face-flap">
  <span class="fbox-name">{source.name}</span>
  {#if !running}<span class="stamp">{source.state}</span>
  {:else if tag}<span class="tag">{tag}</span>{/if}
  <span class="flap-notch" aria-hidden="true"></span>
</span>
<span class="face-body">
  {#if updates}
    <span class="fbox-meters fbox-when">{lastTs == null ? 'No update run yet' : `Last line ${dateTime(lastTs)}`}</span>
  {:else}
    <span class="fbox-meters">
      <Gauge label="CPU" value={source.metrics?.cpu_pct} {stale} />
      <Gauge label="RAM" value={source.metrics?.mem_pct} {stale} />
    </span>
  {/if}
  {#if !source.logs_available}
    <span class="fbox-note">{unavailableText(source)}</span>
  {:else if last.length === 0}
    <span class="fbox-note">No lines yet.</span>
  {:else}
    <span class="fbox-log">
      {#each last as l (l.id)}
        <span class="line lvl-{l.level}" data-line><time class="num">{time(l.ts_ms)}</time> <span class="txt">{l.text}</span></span>
      {/each}
    </span>
  {/if}
  {#if skipped > 0}<span class="fbox-more">+{skipped} more</span>{/if}
</span>
