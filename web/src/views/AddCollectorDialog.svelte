<script lang="ts">
  import { onMount } from 'svelte';
  import { postJson } from '../lib/api';
  import { copyText } from '../lib/clipboard';
  import { apiErrorText } from '../lib/format';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import type { EnrolResponse } from '../lib/types';

  let { onclose }: { onclose: () => void } = $props();

  let dlg: HTMLDialogElement;
  let hostId = $state('');
  let newName = $state('');
  let direction = $state<'dial' | 'listen'>('dial');
  let address = $state('');
  let peerFp = $state('');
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
      const body: Record<string, string> = hostId ? { host_id: hostId } : { new_host_name: newName.trim() };
      if (direction === 'listen') {
        body.address = address.trim();
        if (peerFp.trim()) body.peer_fingerprint = peerFp.trim();
      }
      result = await postJson<EnrolResponse>('/api/v1/collectors', body);
    } catch (err) {
      error = apiErrorText(err);
    } finally {
      busy = false;
    }
  }

  async function copy(id: string, text: string) {
    if (await copyText(text, id)) {
      copied = id;
    } else {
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
      <fieldset>
        <legend>Connection</legend>
        <label><input type="radio" name="ac-dir" value="dial" bind:group={direction} /> Collector connects to the hub (default)</label>
        <label><input type="radio" name="ac-dir" value="listen" bind:group={direction} aria-describedby="ac-dir-help" /> Hub connects to the collector</label>
        <p id="ac-dir-help" class="muted">For networks that must not reach the hub. The collector listens on a port; this hub must be able to reach it.</p>
      </fieldset>
      {#if direction === 'listen'}
        <label for="ac-address">Collector address</label>
        <input id="ac-address" type="text" bind:value={address} autocomplete="off" required aria-describedby="ac-address-help" />
        <p id="ac-address-help" class="muted">Port 8444 if you give none.</p>
        <label for="ac-fp">Collector certificate fingerprint (optional)</label>
        <input id="ac-fp" type="text" bind:value={peerFp} autocomplete="off" aria-describedby="ac-fp-help" />
        <p id="ac-fp-help" class="muted">Leave empty to trust the certificate of the first connection that presents this token.</p>
      {/if}
      {#if error}<p role="alert" class="error">{error}</p>{/if}
      <p>
        <button type="submit" class="btn btn-primary" disabled={busy}>Create token</button>
        <button type="button" class="btn" onclick={close}>Cancel</button>
      </p>
    </form>
  {:else}
    {#if result.mode === 'listen'}
      <p>The hub starts connecting to {result.address} now. The collector appears under Settings → Sources once it answers.</p>
      {#if result.allow_from === null}
        <p>Add --allow-from &lt;this hub's IP&gt; so that only the hub may connect.</p>
      {/if}
    {/if}
    <p><strong>This token is shown once.</strong> Run one of these on the host.</p>
    {#each [
      { id: 'cmd-systemd', title: 'systemd', text: result.commands.systemd },
      { id: 'cmd-openrc', title: 'OpenRC (Alpine, Gentoo), as root', text: result.commands.openrc },
      { id: 'cmd-compose', title: 'Docker Compose', text: result.commands.docker_compose },
    ] as c (c.id)}
      <h3>{c.title}</h3>
      <pre id={c.id}>{c.text}</pre>
      <button type="button" class="btn" onclick={() => copy(c.id, c.text)}>Copy</button>
    {/each}
    <p role="status">{copied ? 'Copied.' : ''}</p>
    {#if error}<p role="alert" class="error">{error}</p>{/if}
    <p><button type="button" class="btn btn-primary" onclick={close}>Done</button></p>
  {/if}
</dialog>
