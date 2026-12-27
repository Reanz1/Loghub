<script lang="ts">
  import { onMount } from 'svelte';
  import SecretInput from '../components/SecretInput.svelte';
  import { apiFetch, postJson } from '../lib/api';
  import { apiErrorText } from '../lib/format';
  import type { NotificationSettings, NotifyService } from '../lib/types';

  const URI = '/api/v1/settings/notifications';

  // The stored token is never sent to the browser, so the field starts blank.
  let enabled = $state(false);
  let service = $state<NotifyService>('ntfy');
  let url = $state('');
  let topic = $state('');
  let token = $state('');
  let tokenSet = $state(false);
  let clearToken = $state(false);
  let fingerprint = $state('');
  let quietSecs = $state<number | null>(60);
  let osUpdates = $state(true);
  let containerUpdates = $state(true);

  // Saving before the stored values arrived would overwrite them with blanks.
  let loaded = $state(false);
  let busy = $state(false);
  let msg = $state<string | null>(null);
  let failed = $state(false);
  let testMsg = $state<string | null>(null);
  let testFailed = $state(false);
  let saved = $state<NotificationSettings | null>(null);

  // Send test uses what the hub has stored, so it waits for a save.
  const dirty = $derived(
    saved !== null &&
      (enabled !== saved.enabled ||
        service !== saved.service ||
        url !== saved.url ||
        topic !== saved.topic ||
        fingerprint !== (saved.fingerprint ?? '') ||
        quietSecs !== saved.quiet_secs ||
        osUpdates !== saved.os_updates ||
        containerUpdates !== saved.container_updates ||
        token !== '' ||
        clearToken),
  );
  const hasToken = $derived(token !== '' || (tokenSet && !clearToken));
  const plainHttp = $derived(/^\s*http:\/\//i.test(url));

  function apply(s: NotificationSettings) {
    saved = s;
    enabled = s.enabled;
    service = s.service;
    url = s.url;
    topic = s.topic;
    tokenSet = s.token_set;
    fingerprint = s.fingerprint ?? '';
    quietSecs = s.quiet_secs;
    osUpdates = s.os_updates;
    containerUpdates = s.container_updates;
    token = '';
    clearToken = false;
  }

  onMount(async () => {
    try {
      apply(await apiFetch<NotificationSettings>(URI));
      loaded = true;
    } catch (e) {
      failed = true;
      msg = apiErrorText(e);
    }
  });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    msg = testMsg = null;
    failed = false;
    try {
      apply(
        await postJson<NotificationSettings>(
          URI,
          {
            enabled,
            service,
            url: url.trim(),
            topic: topic.trim(),
            ...(token ? { token } : {}),
            clear_token: clearToken,
            fingerprint: fingerprint.trim() || null,
            quiet_secs: quietSecs ?? 60,
            os_updates: osUpdates,
            container_updates: containerUpdates,
          },
          'PUT',
        ),
      );
      msg = 'Saved.';
    } catch (err) {
      failed = true;
      msg = apiErrorText(err);
    } finally {
      busy = false;
    }
  }

  async function sendTest() {
    busy = true;
    testMsg = null;
    testFailed = false;
    try {
      await apiFetch(`${URI}/test`, { method: 'POST' });
      testMsg = 'Test message sent.';
    } catch (err) {
      testFailed = true;
      testMsg = `Test failed. ${apiErrorText(err)}`;
    } finally {
      busy = false;
    }
  }
</script>

<div class="page">
<h1>Notifications</h1>
<p class="page-lede">Messages to your ntfy or Gotify server about OS update runs and container image updates on any host.</p>
<form class="paper" onsubmit={save}>
  <label class="check">
    <input type="checkbox" bind:checked={enabled} />
    <span class="style-text">
      <strong>Enabled</strong>
      <span class="opt-help">Sends at most ten messages per ten minutes.</span>
    </span>
  </label>
  <h2>Send a message for</h2>
  <label class="check">
    <input type="checkbox" bind:checked={osUpdates} />
    <span class="style-text">
      <strong>OS update runs</strong>
      <span class="opt-help">The line count, the error count and the last lines of each run.</span>
    </span>
  </label>
  <label class="check">
    <input type="checkbox" bind:checked={containerUpdates} />
    <span class="style-text">
      <strong>Container image updates (Watchtower, compose, Dockge…)</strong>
      <span class="opt-help">Each updated container with its old and new version, one message per host.</span>
    </span>
  </label>
  <label for="nt-service">Service</label>
  <select id="nt-service" bind:value={service}>
    <option value="ntfy">ntfy</option>
    <option value="gotify">Gotify</option>
  </select>
  <label for="nt-url">Server URL</label>
  <input id="nt-url" type="url" bind:value={url} placeholder="https://{service}.example.com" autocomplete="off" />
  {#if service === 'ntfy'}
    <label for="nt-topic">Topic</label>
    <input id="nt-topic" type="text" bind:value={topic} maxlength="64" autocomplete="off" />
  {/if}
  <label for="nt-token">{service === 'ntfy' ? 'Access token (optional)' : 'Application token'}</label>
  <SecretInput id="nt-token" name="token" bind:value={token} disabled={clearToken} />
  {#if tokenSet}
    <p class="muted">A token is saved. Leave blank to keep it.</p>
    <label class="check">
      <input type="checkbox" bind:checked={clearToken} onchange={() => (token = '')} />
      <span>Forget the saved token</span>
    </label>
  {/if}
  {#if plainHttp && hasToken}
    <p class="error" role="status">The token is sent unencrypted over http.</p>
  {/if}
  {#if service === 'ntfy' && !hasToken}
    <p class="muted">Without a token the topic works as a password, so pick a long random one.</p>
  {/if}
  <label for="nt-fp">Certificate fingerprint (optional)</label>
  <input id="nt-fp" type="text" bind:value={fingerprint} autocomplete="off" aria-describedby="nt-fp-help" />
  <p id="nt-fp-help" class="muted">For self-signed https: the certificate's SHA-256 fingerprint. Leave blank otherwise.</p>
  <label for="nt-quiet">Quiet time (seconds)</label>
  <input id="nt-quiet" type="number" min="10" max="3600" step="1" bind:value={quietSecs} aria-describedby="nt-quiet-help" />
  <p id="nt-quiet-help" class="muted">A run is over when its log stays silent this long; container updates on a host are sent after this long without another one. Neither waits more than 15 minutes.</p>
  <p>
    <button type="submit" class="btn btn-primary" disabled={busy || !loaded}>Save</button>
    <button type="button" class="btn" disabled={busy || !loaded || dirty} onclick={sendTest}>Send test</button>
  </p>
  <p class="muted">{dirty ? 'Save first. ' : ''}Send test uses the saved settings.</p>
  {#if msg}<p role={failed ? 'alert' : 'status'} class:error={failed}>{msg}</p>{/if}
  {#if testMsg}<p role={testFailed ? 'alert' : 'status'} class:error={testFailed}>{testMsg}</p>{/if}
</form>
</div>
