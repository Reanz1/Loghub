<script lang="ts">
  /*
   * For secrets that are not the Loghub login (API tokens). A
   * type="password" field makes browsers offer to save its value as the
   * password for this site, replacing the admin's. So this is a text field,
   * masked with -webkit-text-security (Firefox 114+, Chromium, Safari).
   * The mask is visual only: screen readers can read the value. Accepted,
   * as the price of keeping password managers off it.
   */
  import type { HTMLInputAttributes } from 'svelte/elements';

  type Props = HTMLInputAttributes & {
    id: string;
    /** What the field holds, for the toggle's name: "token". */
    name: string;
  };
  let { value = $bindable(''), disabled, id, name, ...rest }: Props = $props();
  let shown = $state(false);
</script>

<div class="secret">
  <input
    {...rest}
    {id}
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
  <button
    type="button"
    class="btn"
    {disabled}
    aria-controls={id}
    aria-label="Show {name}"
    aria-pressed={shown}
    onclick={() => (shown = !shown)}>Show</button
  >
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
