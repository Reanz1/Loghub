<script lang="ts">
  /*
   * Usage gauge. Papercraft draws the fill as a strip of coloured tape in a
   * pencil outline; Minimal as a flat bar. The number is always printed, and
   * `high` / `critical` are written out next to it, so colour is never alone.
   */
  import { health, healthLabel } from '../lib/health';
  import { pct } from '../lib/format';

  let { label, value, size = 'small' }: { label: string; value: number | null | undefined; size?: 'small' | 'large' } =
    $props();

  const h = $derived(health(value));
  const word = $derived(healthLabel(h));
  const fill = $derived(value == null || !Number.isFinite(value) ? 0 : Math.max(0, Math.min(100, value)) / 100);
  const text = $derived(pct(value));
</script>

<span
  class="gauge gauge-{size} h-{h}"
  role="meter"
  aria-label={label}
  aria-valuemin={0}
  aria-valuemax={100}
  aria-valuenow={value == null || !Number.isFinite(value) ? undefined : Math.round(value)}
  aria-valuetext={h === 'none' ? 'no figure' : `${text}${word ? `, ${word}` : ''}`}
>
  <span class="g-label">{label}</span>
  <span class="g-track" aria-hidden="true"><span class="g-fill" style:transform="scaleX({fill})"></span></span>
  <span class="g-num num">{text}</span>
  {#if word}<span class="g-word">{word}</span>{/if}
</span>
