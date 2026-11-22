<script lang="ts">
  /*
   * Usage gauge. Papercraft draws the fill as a strip of coloured tape in a
   * pencil outline; Minimal as a flat bar. The number is always printed, and
   * `high` / `critical` are written out next to it, so colour is never alone.
   * A stale figure (old sample or collector offline) is dimmed and says
   * "stale" instead.
   */
  import { gaugeValueText, gaugeWord, health } from '../lib/health';
  import { pct } from '../lib/format';

  let {
    label,
    value,
    size = 'small',
    stale = false,
  }: { label: string; value: number | null | undefined; size?: 'small' | 'large'; stale?: boolean } = $props();

  const h = $derived(health(value));
  const word = $derived(gaugeWord(h, stale));
  const fill = $derived(value == null || !Number.isFinite(value) ? 0 : Math.max(0, Math.min(100, value)) / 100);
  const text = $derived(pct(value));
</script>

<span
  class="gauge gauge-{size} h-{h}"
  class:is-stale={stale && h !== 'none'}
  role="meter"
  aria-label={label}
  aria-valuemin={0}
  aria-valuemax={100}
  aria-valuenow={value == null || !Number.isFinite(value) ? undefined : Math.round(value)}
  aria-valuetext={gaugeValueText(text, h, stale)}
>
  <span class="g-label">{label}</span>
  <span class="g-track" aria-hidden="true"><span class="g-fill" style:transform="scaleX({fill})"></span></span>
  <span class="g-num num">{text}</span>
  {#if word}<span class="g-word">{word}</span>{/if}
</span>
