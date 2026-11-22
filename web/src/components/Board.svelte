<script lang="ts">
  /*
   * Camera stage: the table top (the only blurred layer, blur baked into its
   * texture), the app on top of it, then vignette and film grain. The table
   * drifts up to 6 px against the pointer, eased, like a hand-held camera
   * slowly following the eye. No drift in Minimal or with reduced motion.
   */
  import { onMount, type Snippet } from 'svelte';
  import { appearance } from '../lib/stores/appearance.svelte';
  import { applyTextures } from '../lib/textures';

  let { children }: { children: Snippet } = $props();

  const MAX = 6;
  let table: HTMLDivElement;

  $effect(() => {
    if (appearance.style === 'papercraft') void applyTextures();
  });

  onMount(() => {
    let tx = 0;
    let ty = 0;
    let x = 0;
    let y = 0;
    let raf = 0;
    const step = () => {
      if (!driftNow()) {
        raf = 0;
        return;
      }
      x += (tx - x) * 0.06;
      y += (ty - y) * 0.06;
      const settled = Math.abs(tx - x) < 0.05 && Math.abs(ty - y) < 0.05;
      if (settled) {
        x = tx;
        y = ty;
      }
      table.style.transform = `translate3d(${x.toFixed(2)}px, ${y.toFixed(2)}px, 0)`;
      if (settled) {
        raf = 0;
        table.style.willChange = '';
      } else raf = requestAnimationFrame(step);
    };
    const move = (e: PointerEvent) => {
      if (!driftNow()) {
        if (table.style.transform) table.style.transform = '';
        return;
      }
      tx = -((e.clientX / innerWidth) * 2 - 1) * MAX;
      ty = -((e.clientY / innerHeight) * 2 - 1) * MAX;
      if (!raf) {
        table.style.willChange = 'transform';
        raf = requestAnimationFrame(step);
      }
    };
    // Read from the root so the OS reduced-motion setting counts as well.
    const driftNow = () => {
      const d = document.documentElement.dataset;
      return d.style === 'papercraft' && d.motion !== 'reduce';
    };
    addEventListener('pointermove', move, { passive: true });
    return () => {
      removeEventListener('pointermove', move);
      if (raf) cancelAnimationFrame(raf);
    };
  });
</script>

<div class="stage">
  <div class="stage-table" data-camera bind:this={table} aria-hidden="true"></div>
  {@render children()}
  <div class="stage-vignette" aria-hidden="true"></div>
  <div class="stage-grain" aria-hidden="true"></div>
</div>
