<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, postJson } from '../lib/api';
  import { errorText } from '../lib/format';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import type { EnrolResponse } from '../lib/types';

  let { onclose }: { onclose: () => void } = $props();

  let dlg: HTMLDialogElement;
  let hostId = $state('');
  let newName = $state('');
  let result = $state<EnrolResponse | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let copied = $state<string | null>(null);

  onMount(() => {
    dlg.showModal();
    // The token must not outlive the dialog.
    return () => {
      result = null;
    };
  });

  async function create(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    busy = true;
    try {
      const body = hostId ? { host_id: hostId } : { new_host_name: newName.trim() };
      result = await postJson<EnrolResponse>('/api/v1/collectors', body);
    } catch (err) {
      error = err instanceof ApiError ? errorText(err.code) : 'Could not reach the hub.';
    } finally {
      busy = false;
    }
  }

  async function copy(id: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = id;
    } catch {
      // Fallback: select the text so Ctrl+C works.
      const el = document.getElementById(id);
      if (el) {
        const range = document.createRange();
        range.selectNodeContents(el);
        const sel = getSelection();
        sel?.removeAllRanges();
        sel?.addRange(range);
      }
      copied = null;
      error = 'Copy is not available here. The text is selected: press Ctrl+C.';
    }
  }

  function close() {
    result = null;
    dlg.close();
    onclose();
  }
</script>

<dialog bind:this={dlg} class="paper modal" aria-labelledby="ac-h" oncancel={(e) => { e.preventDefault(); close(); }}>
  <h2 id="ac-h">Add collector</h2>
  {#if !result}
    <form onsubmit={create}>
      <label for="ac-host">Existing host</label>
      <select id="ac-host" bind:value={hostId}>
        <option value="">New host…</option>
        {#each dashboard.hosts as h (h.id)}
          <option value={h.id}>{h.name}</option>
        {/each}
      </select>
      {#if !hostId}
        <label for="ac-name">New host name</label>
        <input id="ac-name" type="text" bind:value={newName} maxlength="64" required />
      {/if}
      {#if error}<p role="alert" class="error">{error}</p>{/if}
      <p>
        <button type="submit" class="btn btn-primary" disabled={busy}>Create token</button>
        <button type="button" class="btn" onclick={close}>Cancel</button>
      </p>
    </form>
  {:else}
    <p><strong>This token is shown once.</strong> Run one of these on the host.</p>
    <h3>systemd</h3>
    <pre id="cmd-systemd">{result.commands.systemd}</pre>
    <button type="button" class="btn" onclick={() => copy('cmd-systemd', result!.commands.systemd)}>Copy</button>
    <h3>Docker Compose</h3>
    <pre id="cmd-compose">{result.commands.docker_compose}</pre>
    <button type="button" class="btn" onclick={() => copy('cmd-compose', result!.commands.docker_compose)}>Copy</button>
    <p role="status">{copied ? 'Copied.' : ''}</p>
    {#if error}<p role="alert" class="error">{error}</p>{/if}
    <p><button type="button" class="btn btn-primary" onclick={close}>Done</button></p>
  {/if}
</dialog>
