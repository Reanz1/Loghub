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

<h1>Appearance</h1>
<form onsubmit={save}>
  <fieldset>
    <legend>Style</legend>
    <label><input type="radio" name="style" value="papercraft" bind:group={style} /> Papercraft</label>
    <label><input type="radio" name="style" value="minimal" bind:group={style} /> Minimal</label>
  </fieldset>
  <label><input type="checkbox" bind:checked={reduce} /> Reduce motion</label>
  <p><button type="submit">Save</button></p>
  {#if msg}<p role={failed ? 'alert' : 'status'} class:error={failed}>{msg}</p>{/if}
</form>
