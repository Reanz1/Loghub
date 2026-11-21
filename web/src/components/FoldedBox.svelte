<script lang="ts">
  /*
   * A log source as a folded paper box. The front panel carries the name,
   * stack, CPU and RAM, and the last four lines; error lines get a highlighter
   * stroke. It is a button: click, Enter or Space unfolds it into the sheet.
   */
  import Gauge from './Gauge.svelte';
  import { errorCount, stockFor } from '../lib/board';
  import { pct, time } from '../lib/format';
  import { health, healthLabel, worst } from '../lib/health';
  import type { LogRow, Source } from '../lib/types';

  let {
    source,
    lines,
    skipped = 0,
    onopen,
  }: {
    source: Source;
    lines: LogRow[];
    skipped?: number;
    onopen: (el: HTMLElement) => void;
  } = $props();

  const SHOWN = 4;
  let el: HTMLButtonElement;
  const last = $derived(lines.slice(-SHOWN));
  const stock = $derived(stockFor(source.stack));
  const band = $derived(worst(health(source.metrics?.cpu_pct), health(source.metrics?.mem_pct)));
  const running = $derived(source.state === 'running');
  // A short name for screen readers; the full log is one press away.
  const label = $derived.by(() => {
    const usage = (what: string, v: number | undefined) => {
      const w = healthLabel(health(v));
      return `${what} ${pct(v)}${w ? ` ${w}` : ''}`;
    };
    const parts = [source.name];
    if (!running) parts.push(source.state);
    parts.push(usage('CPU', source.metrics?.cpu_pct), usage('RAM', source.metrics?.mem_pct));
    if (!source.logs_available) parts.push(`logs unavailable: ${source.unavailable_reason ?? 'unknown reason'}`);
    const errs = errorCount(lines);
    if (errs > 0) parts.push(`${errs} error ${errs === 1 ? 'line' : 'lines'}`);
    return parts.join(', ');
  });
  // Placed by hand: each box sits a fraction of a degree off square, always the same way.
  const tilt = $derived((((source.id * 7919) % 11) - 5) * 0.1);
</script>

<button
  type="button"
  class="fbox stock-{stock} band-{band}"
  class:is-idle={!running}
  data-box
  data-source={source.id}
  aria-label={label}
  aria-haspopup="dialog"
  aria-describedby="fbox-hint"
  style:--tilt="{tilt}deg"
  bind:this={el}
  onclick={() => onopen(el)}
>
  <span class="fbox-shadow" aria-hidden="true"></span>
  <span class="fbox-lift" data-lift-shadow aria-hidden="true"></span>
  <span class="fbox-lid" aria-hidden="true"><span class="fbox-notch"></span></span>
  <span class="fbox-side" aria-hidden="true"></span>
  <span class="fbox-front" data-front>
    <span class="fbox-head">
      <span class="fbox-name">{source.name}</span>
      {#if !running}<span class="stamp">{source.state}</span>
      {:else if source.stack}<span class="tag">{source.stack}</span>{/if}
    </span>
    <span class="fbox-meters">
      <Gauge label="CPU" value={source.metrics?.cpu_pct} />
      <Gauge label="RAM" value={source.metrics?.mem_pct} />
    </span>
    {#if !source.logs_available}
      <span class="fbox-note">logs unavailable: {source.unavailable_reason ?? 'unknown reason'}</span>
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
</button>
