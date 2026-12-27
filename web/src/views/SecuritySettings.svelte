<script lang="ts">
  import { onMount } from 'svelte';
  import { apiFetch, postJson } from '../lib/api';
  import type { Strength } from '../lib/types';
  import ChangePasswordForm from '../components/ChangePasswordForm.svelte';

  const options: { value: Strength; label: string; help: string }[] = [
    { value: 'auto', label: 'Auto', help: 'Recommended. Picks AES-256 on CPUs with AES hardware support, otherwise ChaCha20.' },
    { value: 'aes256', label: '256-bit AES', help: 'Strongest. Best on CPUs with AES hardware support.' },
    { value: 'chacha20', label: '256-bit ChaCha20', help: 'Same strength, fast on low-end CPUs without AES hardware support.' },
    { value: 'aes128', label: '128-bit AES', help: 'Lightest AES option. Still beyond practical attack.' },
  ];

  let strength = $state<Strength>('auto');
  let msg = $state<string | null>(null);
  let failed = $state(false);

  onMount(async () => {
    try {
      strength = (await apiFetch<{ strength: Strength }>('/api/v1/settings/security/strength')).strength;
    } catch {
      failed = true;
      msg = 'Could not load the current setting.';
    }
  });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    msg = null;
    failed = false;
    try {
      await postJson('/api/v1/settings/security/strength', { strength }, 'PUT');
      msg = 'Saved.';
    } catch {
      failed = true;
      msg = 'Could not save.';
    }
  }
</script>

<div class="page">
<h1>Security</h1>
<p class="page-lede">Your password, and how collectors encrypt their link to the hub.</p>
<form class="paper" onsubmit={save}>
  <fieldset>
    <legend>Encryption strength</legend>
    {#each options as o (o.value)}
      <div>
        <label>
          <input type="radio" name="strength" value={o.value} bind:group={strength} aria-describedby="help-{o.value}" />
          {o.label}
        </label>
        <p id="help-{o.value}" class="muted">{o.help}</p>
      </div>
    {/each}
  </fieldset>
  <p class="muted">There is no 512-bit option: TLS has no 512-bit cipher. Changing this reconnects every collector.</p>
  <p><button type="submit" class="btn btn-primary">Save</button></p>
  {#if msg}<p role={failed ? 'alert' : 'status'} class:error={failed}>{msg}</p>{/if}
</form>
<ChangePasswordForm class="paper" needsCurrent submitLabel="Change password">
  <h2>Change password</h2>
</ChangePasswordForm>
</div>
