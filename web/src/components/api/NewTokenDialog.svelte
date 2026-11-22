<script lang="ts">
  /*
   * New API token: name, scopes, expiry. Once made, the secret is shown a
   * single time on a torn-off ticket with Copy. It lives only in this
   * component's state and is dropped when the dialog closes; the page gets a
   * copy for this visit only (ApiPage). It is never stored or logged.
   */
  import { onMount, tick } from 'svelte';
  import { postJson } from '../../lib/api';
  import {
    EXPIRY_OPTIONS,
    SCOPES,
    SCOPE_HELP,
    newTokenBody,
    tokenErrorText,
    whenText,
    type ApiToken,
    type Expiry,
    type Scope,
  } from '../../lib/apiTokens';

  let { oncreated, onclose }: { oncreated: (t: ApiToken, secret: string) => void; onclose: () => void } = $props();

  let dlg: HTMLDialogElement;
  let name = $state('');
  let picked = $state<Scope[]>(['read:metrics']);
  let expiry = $state<Expiry>('never');
  let error = $state<string | null>(null);
  let busy = $state(false);
  let secret = $state<string | null>(null);
  let made = $state<ApiToken | null>(null);
  let copied = $state(false);
  /** Read out by the dialog's live region, which stays in place across both steps. */
  let announce = $state('');
  let copyBtn = $state<HTMLButtonElement | null>(null);

  onMount(() => {
    dlg.showModal();
    // The secret must not outlive the dialog.
    return () => {
      secret = null;
      made = null;
    };
  });

  async function create(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    busy = true;
    try {
      const r = await postJson<{ token: string; info: ApiToken }>('/api/v1/tokens', newTokenBody(name, picked, expiry));
      secret = r.token;
      made = r.info;
      oncreated(r.info, r.token);
      announce = 'Token made. You will not see this again: copy it now.';
      // The form (and its focused button) is gone: keep keyboard and screen
      // reader users on the ticket, at its one action.
      await tick();
      copyBtn?.focus();
    } catch (err) {
      error = tokenErrorText(err);
    } finally {
      busy = false;
    }
  }

  async function copy() {
    if (!secret) return;
    error = null;
    try {
      await navigator.clipboard.writeText(secret);
      copied = true;
      announce = 'Copied to the clipboard.';
    } catch {
      // Fallback: select the text so Ctrl+C works.
      const el = document.getElementById('nt-secret');
      if (el) {
        const range = document.createRange();
        range.selectNodeContents(el);
        const sel = getSelection();
        sel?.removeAllRanges();
        sel?.addRange(range);
      }
      copied = false;
      error = 'Copy is not available here. The token is selected: press Ctrl+C.';
    }
  }

  function close() {
    secret = null;
    made = null;
    announce = '';
    getSelection()?.removeAllRanges();
    dlg.close();
    onclose();
  }
</script>

<dialog
  bind:this={dlg}
  class="paper modal token-dialog"
  aria-labelledby="nt-h"
  oncancel={(e) => {
    e.preventDefault();
    close();
  }}
>
  {#if !secret || !made}
    <h2 id="nt-h">New token</h2>
    <p class="muted">One token per widget or app, so you can revoke one without touching the others.</p>
    <form onsubmit={create}>
      <label for="nt-name">Name</label>
      <input id="nt-name" type="text" bind:value={name} maxlength="64" placeholder="Kitchen dashboard" autocomplete="off" required />
      <fieldset class="nt-scopes">
        <legend>What it may read</legend>
        {#each SCOPES as s (s)}
          <label class="check">
            <input type="checkbox" value={s} bind:group={picked} />
            <span><code class="scope-id">{s}</code> — {SCOPE_HELP[s]}</span>
          </label>
        {/each}
        {#if picked.includes('admin') && picked.length > 1}
          <p class="muted nt-note">admin already includes the others; the token gets admin alone.</p>
        {/if}
      </fieldset>
      <fieldset class="nt-expiry">
        <legend>Expires</legend>
        <div class="nt-expiry-opts">
          {#each EXPIRY_OPTIONS as o (o.value)}
            <label class="check">
              <input type="radio" name="nt-expiry" value={o.value} bind:group={expiry} />
              {o.label}
            </label>
          {/each}
        </div>
      </fieldset>
      {#if error}<p role="alert" class="error">{error}</p>{/if}
      <p class="nt-actions">
        <button type="submit" class="btn btn-primary" disabled={busy || picked.length === 0}>Make token</button>
        <button type="button" class="btn" onclick={close}>Cancel</button>
      </p>
    </form>
  {:else}
    <h2 id="nt-h">Your new token</h2>
    <div class="ticket-wrap">
      <span class="ticket-shadow" aria-hidden="true"></span>
      <div class="ticket" role="group" aria-label="Token for {made.name}">
        <div class="ticket-main">
          <p class="ticket-kind" aria-hidden="true">Admit one · Loghub API</p>
          <p class="ticket-for">For <strong>{made.name}</strong></p>
          <code id="nt-secret" class="ticket-secret">{secret}</code>
          <p class="ticket-meta">{made.scopes.join(' · ')} · expires {whenText(made.expires_ms, Date.now(), 'never')}</p>
          <p class="ticket-warn" id="nt-warn"><strong>You will not see this again.</strong> Copy it now; Loghub keeps only a hash of it.</p>
          <p class="ticket-actions">
            <button type="button" class="btn btn-primary" bind:this={copyBtn} aria-describedby="nt-warn" onclick={copy}>{copied ? 'Copied' : 'Copy'}</button>
          </p>
        </div>
        <div class="ticket-stub" aria-hidden="true"><span>No. {String(made.id).padStart(4, '0')}</span></div>
      </div>
    </div>
    {#if error}<p role="alert" class="error">{error}</p>{/if}
    <p class="nt-actions"><button type="button" class="btn" onclick={close}>Done</button></p>
  {/if}
  <p role="status" class="sr-only">{announce}</p>
</dialog>
