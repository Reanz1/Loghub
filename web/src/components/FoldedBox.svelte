<script lang="ts">
  /*
   * A log source as a sheet of paper folded into a flat packet. The top layer
   * is the outside of the sheet and carries the name, stack, CPU and RAM, and
   * the last four lines; error lines get a highlighter stroke. Its top and
   * right edges are folds, the bottom is the free edge of the top flap with
   * the lower layers showing under it. It is a button: click, Enter or Space
   * unfolds it into the sheet.
   */
  import BoxFace from './BoxFace.svelte';
  import { errorCount, stockFor } from '../lib/board';
  import { pct } from '../lib/format';
  import { gaugeWord, health, worst } from '../lib/health';
  import { crinkleUrl, packetVars } from '../lib/textures';
  import type { LogRow, Source } from '../lib/types';

  let {
    source,
    lines,
    skipped = 0,
    stale = false,
    onopen,
  }: {
    source: Source;
    lines: LogRow[];
    skipped?: number;
    stale?: boolean;
    onopen: (el: HTMLElement) => void;
  } = $props();

  let el: HTMLButtonElement;
  const stock = $derived(stockFor(source.stack));
  const band = $derived(worst(health(source.metrics?.cpu_pct), health(source.metrics?.mem_pct)));
  const running = $derived(source.state === 'running');
  // A short name for screen readers; the full log is one press away.
  const label = $derived.by(() => {
    const usage = (what: string, v: number | undefined) => {
      const w = gaugeWord(health(v), stale);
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
  // Folded by hand: the layers under the top flap never line up exactly, and
  // the paper has picked up a few creases of its own.
  const crinkle = $derived(crinkleUrl(source.id, { w: 340, h: 210, count: 6, strength: 2.4 }));
  const fold = $derived(packetVars(source.id));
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
  style={fold}
  style:--tilt="{tilt}deg"
  style:--crinkle={crinkle}
  bind:this={el}
  onclick={() => onopen(el)}
>
  <span class="fbox-shadow" aria-hidden="true"></span>
  <span class="fbox-lift" data-lift-shadow aria-hidden="true"></span>
  <span class="fbox-ply fbox-ply-2" aria-hidden="true"></span>
  <span class="fbox-ply fbox-ply-1" aria-hidden="true"></span>
  <span class="fbox-front" data-front>
    <BoxFace {source} {lines} {skipped} {stale} />
  </span>
</button>
