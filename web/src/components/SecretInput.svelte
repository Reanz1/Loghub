<script lang="ts">
  /*
   * For secrets that are not the Loghub login (API tokens). A
   * type="password" field makes browsers offer to save its value as the
   * password for this site, replacing the admin's. So this is a text field,
   * masked with -webkit-text-security (Firefox 114+, Chromium, Safari).
   */
  import type { HTMLInputAttributes } from 'svelte/elements';

  let { value = $bindable(''), disabled, ...rest }: HTMLInputAttributes = $props();
  let shown = $state(false);
</script>

<div class="secret">
  <input
    {...rest}
    {disabled}
    type="text"
    bind:value
    class:masked={!shown}
    autocomplete="off"
    autocapitalize="off"
    spellcheck="false"
    data-1p-ignore
    data-lpignore="true"
  />
  <button type="button" class="btn" {disabled} aria-pressed={shown} onclick={() => (shown = !shown)}>Show</button>
</div>

<style>
  .secret {
    display: flex;
    gap: 0.5rem;
    align-items: center;
  }
  input {
    flex: 1;
    min-width: 0;
  }
  .masked {
    -webkit-text-security: disc;
  }
</style>
