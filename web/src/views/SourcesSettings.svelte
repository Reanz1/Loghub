<script lang="ts">
  import { onMount } from 'svelte';
  import { apiFetch, postJson } from '../lib/api';
  import { ago, apiErrorText, pollStatusText, proxmoxSaveError } from '../lib/format';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import type { CollectorRow, ProxmoxSettings, ProxmoxStatus, ProxmoxTestResult } from '../lib/types';
  import AddCollectorDialog from './AddCollectorDialog.svelte';

  // Proxmox form. The stored secret is never shown or prefilled.
  let baseUrl = $state('');
  let tokenId = $state('');
  let tokenSecret = $state('');
  let secretSet = $state(false);
  let fingerprint = $state('');
  let pinned = $state<string | null>(null);
  let pollStatus = $state<ProxmoxStatus | null>(null);
  let seen = $state<string | null>(null);
  let testResult = $state<ProxmoxTestResult | null>(null);
  let pmMsg = $state<string | null>(null);
  let pmFailed = $state(false);
  let busy = $state(false);

  let collectors = $state<CollectorRow[]>([]);
  let collectorsError = $state<string | null>(null);
  let adding = $state(false);

  async function loadProxmox() {
    try {
      const p = await apiFetch<ProxmoxSettings>('/api/v1/settings/proxmox');
      baseUrl = p.base_url ?? '';
      tokenId = p.token_id ?? '';
      secretSet = p.token_secret_set;
      fingerprint = p.fingerprint ?? '';
      pinned = p.fingerprint;
      pollStatus = p.status;
    } catch (e) {
      pmFailed = true;
      pmMsg = apiErrorText(e);
    }
  }

  async function loadCollectors() {
    try {
      collectors = (await apiFetch<{ collectors: CollectorRow[] }>('/api/v1/collectors')).collectors;
      collectorsError = null;
    } catch (e) {
      collectorsError = apiErrorText(e);
    }
  }

  async function loadPollStatus() {
    try {
      pollStatus = (await apiFetch<ProxmoxSettings>('/api/v1/settings/proxmox')).status;
    } catch {
      /* the form's own load reports errors */
    }
  }

  onMount(() => {
    void loadProxmox();
    void loadCollectors();
    if (!dashboard.loaded) void dashboard.refresh();
    const t = setInterval(() => {
      void loadCollectors();
      void loadPollStatus();
    }, 10_000);
    return () => clearInterval(t);
  });

  const payload = () => ({
    base_url: baseUrl.trim(),
    token_id: tokenId.trim(),
    ...(tokenSecret ? { token_secret: tokenSecret } : {}),
  });

  async function runPm(fn: () => Promise<void>) {
    busy = true;
    pmMsg = null;
    pmFailed = false;
    try {
      await fn();
    } catch (err) {
      pmFailed = true;
      pmMsg = apiErrorText(err);
    } finally {
      busy = false;
    }
  }

  function test(e: SubmitEvent) {
    e.preventDefault();
    testResult = null;
    seen = null;
    return runPm(async () => {
      testResult = await postJson<ProxmoxTestResult>('/api/v1/settings/proxmox/test', payload());
      seen = testResult.fingerprint_seen;
    });
  }

  function trust() {
    if (seen) fingerprint = seen;
    seen = null;
  }

  function save() {
    // The hub never connects to an unpinned certificate; saving one would
    // look done while nothing is polled.
    const blocked = proxmoxSaveError(fingerprint);
    if (blocked) {
      pmFailed = true;
      pmMsg = blocked;
      return;
    }
    return runPm(async () => {
      const p = await postJson<ProxmoxSettings>(
        '/api/v1/settings/proxmox',
        { ...payload(), fingerprint: fingerprint.trim() || null },
        'PUT',
      );
      secretSet = p.token_secret_set;
      pinned = p.fingerprint;
      pollStatus = p.status;
      tokenSecret = '';
      pmMsg = 'Saved.';
    });
  }

  async function remove(c: CollectorRow) {
    if (!confirm(`Remove collector for ${c.host_name ?? c.host_id}?`)) return;
    try {
      await apiFetch<void>(`/api/v1/collectors/${encodeURIComponent(c.id)}`, { method: 'DELETE' });
      await loadCollectors();
      void dashboard.refresh();
    } catch (err) {
      collectorsError = apiErrorText(err);
    }
  }

  function closeDialog() {
    adding = false;
    void loadCollectors();
    void dashboard.refresh();
  }
</script>

<div class="page">
<h1>Sources</h1>
<p class="page-lede">Where the board gets its guests and logs.</p>

<section class="paper" aria-labelledby="pm-h">
  <h2 id="pm-h">Proxmox</h2>
  <form onsubmit={test}>
    <label for="pm-url">Base URL</label>
    <input id="pm-url" type="url" bind:value={baseUrl} placeholder="https://pve.example:8006" required />
    <label for="pm-token">Token ID</label>
    <input id="pm-token" type="text" bind:value={tokenId} placeholder="user@realm!name" autocomplete="off" required />
    <label for="pm-secret">Token secret</label>
    <input id="pm-secret" type="password" bind:value={tokenSecret} autocomplete="off" />
    {#if secretSet}<p class="muted">A token secret is saved. Leave blank to keep it.</p>{/if}
    <label for="pm-fp">Pinned certificate fingerprint</label>
    <input id="pm-fp" type="text" bind:value={fingerprint} autocomplete="off" />
    {#if pinned}<p class="muted">Pinned: <code>{pinned}</code></p>{/if}
    {#if pinned || pollStatus}
      <p role="status" class:error={pollStatus?.ok === false}>{pollStatusText(pollStatus)}</p>
    {/if}
    <p>
      <button type="submit" class="btn" disabled={busy}>Test</button>
      <button type="button" class="btn btn-primary" disabled={busy} onclick={save}>Save</button>
    </p>
  </form>
  {#if testResult}
    <div role="status">
      {#if testResult.ok}
        <p>Connection works. Guests found: {testResult.guests_found ?? 0}.</p>
      {:else}
        <p class="error">Test failed: {testResult.error ?? 'unknown error'}</p>
      {/if}
      {#if seen && seen !== fingerprint}
        <p>The server presented this certificate: <code>{seen}</code></p>
        <button type="button" class="btn" onclick={trust}>Trust this certificate</button>
        <p class="muted">Then press Save to pin it.</p>
      {/if}
    </div>
  {/if}
  {#if pmMsg}<p role={pmFailed ? 'alert' : 'status'} class:error={pmFailed}>{pmMsg}</p>{/if}
</section>

<section class="paper" aria-labelledby="col-h">
  <h2 id="col-h">Collectors</h2>
  {#if collectorsError}<p role="alert" class="error">{collectorsError}</p>{/if}
  {#if collectors.length === 0}
    <p class="muted">No collectors yet.</p>
  {:else}
    <table>
      <thead>
        <tr><th>Host</th><th>Status</th><th>Version</th><th>Cipher</th><th>Last seen</th><th><span class="sr-only">Actions</span></th></tr>
      </thead>
      <tbody>
        {#each collectors as c (c.id)}
          <tr>
            <td>{c.host_name ?? c.host_id}</td>
            <td>{c.online ? 'online' : 'offline'}</td>
            <td>{c.version ?? '–'}</td>
            <td>{c.cipher ?? '–'}</td>
            <td>{ago(c.last_seen_ms)}</td>
            <td><button type="button" class="btn btn-quiet" onclick={() => remove(c)}>Remove</button></td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
  <p><button type="button" class="btn btn-primary" onclick={() => (adding = true)}>Add collector</button></p>
</section>

</div>

{#if adding}
  <AddCollectorDialog onclose={closeDialog} />
{/if}
