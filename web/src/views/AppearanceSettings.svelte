<script lang="ts">
  import { appearance, type Style } from '../lib/stores/appearance.svelte';

  let style = $state<Style>(appearance.style);
  let reduce = $state(appearance.reduceMotion);
  let msg = $state<string | null>(null);
  let failed = $state(false);

  $effect(() => {
    style = appearance.style;
    reduce = appearance.reduceMotion;
  });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    msg = null;
    failed = false;
    try {
      await appearance.save(style, reduce);
      msg = 'Saved.';
    } catch {
      failed = true;
      msg = 'Could not save.';
    }
  }
</script>

<div class="page">
<h1>Appearance</h1>
<p class="page-lede">How the board looks and moves. Saved on the hub, so it follows you to any browser.</p>
<form class="paper" onsubmit={save}>
  <fieldset class="style-pick">
    <legend>Style</legend>
    <label class="style-opt">
      <input type="radio" name="style" value="papercraft" bind:group={style} />
      <span class="style-swatch swatch-papercraft" aria-hidden="true"><i></i><i></i></span>
      <span class="style-text">
        <strong>Papercraft</strong>
        <span class="opt-help">Folded paper boxes in cardboard trays on a felt board. A box unfolds when you open it.</span>
      </span>
    </label>
    <label class="style-opt">
      <input type="radio" name="style" value="minimal" bind:group={style} />
      <span class="style-swatch swatch-minimal" aria-hidden="true"><i></i><i></i></span>
      <span class="style-text">
        <strong>Minimal</strong>
        <span class="opt-help">Flat white panels with the same layout and figures. A box expands when you open it.</span>
      </span>
    </label>
  </fieldset>
  <label class="check">
    <input type="checkbox" bind:checked={reduce} />
    <span class="style-text">
      <strong>Reduce motion</strong>
      <span class="opt-help">Boxes fade open and the camera stays still. Your system setting turns this on as well.</span>
    </span>
  </label>
  <p><button type="submit" class="btn btn-primary">Save</button></p>
  {#if msg}<p role={failed ? 'alert' : 'status'} class:error={failed}>{msg}</p>{/if}
</form>
</div>
