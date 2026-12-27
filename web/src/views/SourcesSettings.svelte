<script lang="ts">
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import { ApiError, apiFetch, postJson } from '../lib/api';
  import { ago, apiErrorText, connectionText, hostRemoveBlocked, linkText, plural, pollStatusText, proxmoxSaveError } from '../lib/format';
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import type { CollectorRow, Host, ProxmoxDisconnectResult, ProxmoxSettings, ProxmoxStatus, ProxmoxTestResult } from '../lib/types';
  import AddCollectorDialog from './AddCollectorDialog.svelte';
  import SecretInput from '../components/SecretInput.svelte';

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
  let proxmoxSaved = $state(false);
  let hostsError = $state<string | null>(null);
  const removing = new SvelteSet<string>();
  // Bumped by save/disconnect; a poll-status GET that began earlier is stale.
  let settingsGen = 0;

  let collectors = $state<CollectorRow[]>([]);
  let collectorsError = $state<string | null>(null);
  let adding = $state(false);

  const UNCONFIGURED: ProxmoxSettings = {
    base_url: null,
    token_id: null,
    token_secret_set: false,
    fingerprint: null,
    status: null,
  };

  function applySettings(p: ProxmoxSettings) {
    baseUrl = p.base_url ?? '';
    tokenId = p.token_id ?? '';
    secretSet = p.token_secret_set;
    fingerprint = p.fingerprint ?? '';
    pinned = p.fingerprint;
    pollStatus = p.status;
    proxmoxSaved = p.base_url !== null;
  }

  async function loadProxmox() {
    try {
      applySettings(await apiFetch<ProxmoxSettings>('/api/v1/settings/proxmox'));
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
    const gen = settingsGen;
    try {
      const p = await apiFetch<ProxmoxSettings>('/api/v1/settings/proxmox');
      if (gen !== settingsGen) return;
      pollStatus = p.status;
      proxmoxSaved = p.base_url !== null;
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
      settingsGen++;
      const p = await postJson<ProxmoxSettings>(
        '/api/v1/settings/proxmox',
        { ...payload(), fingerprint: fingerprint.trim() || null },
        'PUT',
      );
      secretSet = p.token_secret_set;
      pinned = p.fingerprint;
      pollStatus = p.status;
      proxmoxSaved = true;
      tokenSecret = '';
      pmMsg = 'Saved.';
    });
  }

  async function disconnect() {
    const n = dashboard.hosts.filter((h) => h.node !== null && !h.collector).length;
    if (
      !confirm(
        `Disconnect Proxmox? This removes ${plural(n, 'Proxmox guest')} with their logs and metrics. Hosts with a collector stay. This cannot be undone.`,
      )
    )
      return;
    await runPm(async () => {
      settingsGen++;
      const r = await apiFetch<ProxmoxDisconnectResult>('/api/v1/settings/proxmox', { method: 'DELETE' });
      settingsGen++; // also invalidates a GET that began during the DELETE
      applySettings(UNCONFIGURED);
      tokenSecret = '';
      testResult = null;
      seen = null;
      pmMsg = `Disconnected. Removed ${plural(r.hosts_removed, 'guest')}; kept ${plural(r.hosts_detached, 'host')} that ${r.hosts_detached === 1 ? 'has' : 'have'} a collector.`;
      void dashboard.refresh();
    });
  }

  const hostType = (h: Host) => (h.node !== null ? `${h.kind} ${h.vmid} on ${h.node}` : 'standalone');

  async function removeHost(h: Host) {
    hostsError = null;
    const blocked = hostRemoveBlocked(h, proxmoxSaved);
    if (blocked) {
      hostsError = blocked;
      return;
    }
    if (
      !confirm(
        `Remove host ${h.name}? This deletes ${h.collector ? 'its collector (the token stops working), ' : ''}its sources, stored logs and metrics. This cannot be undone.`,
      )
    )
      return;
    removing.add(h.id);
    try {
      await apiFetch<void>(`/api/v1/hosts/${encodeURIComponent(h.id)}`, { method: 'DELETE' });
    } catch (err) {
      // Already gone counts as done.
      if (!(err instanceof ApiError && err.status === 404)) hostsError = apiErrorText(err);
    } finally {
      removing.delete(h.id);
      void dashboard.refresh();
      void loadCollectors();
    }
  }

  let editing = $state<string | null>(null);
  let editValue = $state('');
  let editError = $state<string | null>(null);

  function startEdit(c: CollectorRow) {
    editing = c.id;
    editValue = c.address ?? '';
    editError = null;
  }

  /** PATCHes `c`; returns the error text, or null on success. */
  async function patchCollector(c: CollectorRow, body: Record<string, unknown>): Promise<string | null> {
    try {
      await postJson<unknown>(`/api/v1/collectors/${encodeURIComponent(c.id)}`, body, 'PATCH');
      await loadCollectors();
      return null;
    } catch (err) {
      return apiErrorText(err);
    }
  }

  async function saveEdit(c: CollectorRow) {
    const v = editValue.trim();
    const name = c.host_name ?? c.host_id;
    if (!v && c.mode === 'dial') {
      editing = null;
      return;
    }
    if (!v && !confirm(`Switch ${name} to "collector connects to the hub"? The hub stops connecting to it.`)) return;
    if (
      v &&
      c.mode === 'dial' &&
      !confirm(`Switch ${name} to "hub connects to the collector"? Reinstall the collector in listen mode, or it stops sending.`)
    )
      return;
    editError = null;
    const err = await patchCollector(c, { address: v || null });
    if (err === null) editing = null;
    else editError = err;
  }

  async function forgetCert(c: CollectorRow) {
    const name = c.host_name ?? c.host_id;
    if (!confirm(`Forget the pinned certificate of ${name}? The next connection that presents this collector's token is trusted.`)) return;
    collectorsError = null;
    const err = await patchCollector(c, { forget_fingerprint: true });
    if (err !== null) collectorsError = err;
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
    <SecretInput id="pm-secret" name="token secret" bind:value={tokenSecret} />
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
      {#if proxmoxSaved || pollStatus}
        <button type="button" class="btn btn-quiet" disabled={busy} onclick={disconnect}>Disconnect</button>
      {/if}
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
        <tr><th>Host</th><th class="col-conn">Connection</th><th>Status</th><th>Version</th><th>Last seen</th><th><span class="sr-only">Actions</span></th></tr>
      </thead>
      <tbody>
        {#each collectors as c (c.id)}
          <tr>
            <td>{c.host_name ?? c.host_id}</td>
            <td>
              {#if editing === c.id}
                <form onsubmit={(e) => { e.preventDefault(); void saveEdit(c); }}>
                  <input type="text" aria-label="Collector address" bind:value={editValue} autocomplete="off" />
                  <button type="submit" class="btn btn-primary">Save</button>
                  <button type="button" class="btn" onclick={() => (editing = null)}>Cancel</button>
                  {#if editError}<p role="alert" class="error">{editError}</p>{/if}
                </form>
              {:else}
                {connectionText(c)}
                {#if c.mode === 'listen'}
                  <div class="muted cert-line">{c.peer_fingerprint ? `cert ${c.peer_fingerprint}` : 'cert not pinned yet'}</div>
                {/if}
              {/if}
            </td>
            <td>{linkText(c)}</td>
            <td>
              {c.version ?? '–'}
              {#if c.cipher}<div class="muted cert-line">{c.cipher}</div>{/if}
            </td>
            <td class="nowrap">{ago(c.last_seen_ms)}</td>
            <td class="nowrap">
              <button type="button" class="btn btn-quiet" onclick={() => startEdit(c)}>Address…</button>
              {#if c.link?.state === 'cert_changed'}
                <button type="button" class="btn btn-quiet" onclick={() => forgetCert(c)}>Forget certificate</button>
              {/if}
              <button type="button" class="btn btn-quiet" onclick={() => remove(c)}>Remove</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
  <p><button type="button" class="btn btn-primary" onclick={() => (adding = true)}>Add collector</button></p>
</section>

<section class="paper" aria-labelledby="hosts-h">
  <h2 id="hosts-h">Hosts</h2>
  {#if hostsError}<p role="alert" class="error">{hostsError}</p>{/if}
  {#if dashboard.hosts.length === 0}
    <p class="muted">No hosts yet.</p>
  {:else}
    <table>
      <thead>
        <tr><th>Host</th><th>Type</th><th>Status</th><th>Sources</th><th>Collector</th><th><span class="sr-only">Actions</span></th></tr>
      </thead>
      <tbody>
        {#each dashboard.hosts as h (h.id)}
          <tr>
            <td>{h.name}</td>
            <td>{hostType(h)}</td>
            <td>{h.status ?? '–'}</td>
            <td>{h.sources.length}</td>
            <td>{h.collector ? (h.collector.online ? 'online' : 'offline') : 'none'}</td>
            <td>
              <button type="button" class="btn btn-quiet" aria-label="Remove host {h.name}" disabled={removing.has(h.id)} onclick={() => removeHost(h)}>Remove</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</section>

</div>

{#if adding}
  <AddCollectorDialog onclose={closeDialog} />
{/if}
