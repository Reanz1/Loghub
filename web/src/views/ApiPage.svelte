<script lang="ts">
  /*
   * The API page: tokens for widgets, Home Assistant and dashboards, and the
   * public API's settings (Prometheus endpoint, allowed widget origins),
   * ready-made configs for dashboards and the API reference with Try it.
   * The secret of a token made during this visit is kept in `justMade` for
   * the examples, in memory only and only when the examples may carry it
   * (a read:metrics-only token): it is dropped when the page goes away and
   * never stored or logged.
   */
  import { onMount } from 'svelte';
  import { ApiError, apiFetch, postJson } from '../lib/api';
  import { cleanOrigin, sortTokens, tokenErrorText, type ApiSettings, type ApiToken } from '../lib/apiTokens';
  import TokenList from '../components/api/TokenList.svelte';
  import NewTokenDialog from '../components/api/NewTokenDialog.svelte';
  import Examples from '../components/api/Examples.svelte';
  import { exampleToken } from '../lib/examples';
  import ApiDocs from '../components/api/ApiDocs.svelte';

  let tokens = $state<ApiToken[]>([]);
  let loaded = $state(false);
  let tokError = $state<string | null>(null);
  let making = $state(false);
  let now = $state(Date.now());
  /**
   * The token made during this visit, for the examples. `secret` is kept
   * only if `exampleToken` lets the examples carry it, else it is null.
   */
  let justMade = $state<{ info: ApiToken; secret: string | null } | null>(null);

  let settings = $state<ApiSettings | null>(null);
  let setError = $state<string | null>(null);
  let setMsg = $state<string | null>(null);
  let originInput = $state('');
  let originError = $state<string | null>(null);
  let saving = $state(false);

  const sorted = $derived(sortTokens(tokens, now));

  async function loadTokens() {
    try {
      tokens = (await apiFetch<{ tokens: ApiToken[] }>('/api/v1/tokens')).tokens;
      tokError = null;
    } catch (e) {
      tokError = tokenErrorText(e);
    } finally {
      loaded = true;
    }
  }

  async function loadSettings() {
    try {
      settings = await apiFetch<ApiSettings>('/api/v1/settings/api');
    } catch (e) {
      setError = tokenErrorText(e);
    }
  }

  onMount(() => {
    void loadTokens();
    void loadSettings();
    // Relative times ("5 minutes ago") move on; last-used times come from the hub.
    const t = setInterval(() => {
      now = Date.now();
      void loadTokens();
    }, 30_000);
    return () => {
      clearInterval(t);
      justMade = null;
    };
  });

  async function revoke(t: ApiToken) {
    if (!confirm(`Revoke the token "${t.name}"? Anything using it stops working at once.`)) return;
    let gone = true;
    try {
      await apiFetch<void>(`/api/v1/tokens/${encodeURIComponent(t.id)}`, { method: 'DELETE' });
    } catch (e) {
      // 404: already revoked or gone, which is what was asked for.
      gone = e instanceof ApiError && e.status === 404;
      tokError = tokenErrorText(e);
    }
    if (gone && justMade?.info.id === t.id) justMade = null;
    now = Date.now();
    await loadTokens();
  }

  function created(t: ApiToken, secret: string) {
    // Only a token limited to read:metrics goes into the examples (they end
    // up in dashboard configs); a broader secret is not kept at all.
    justMade = { info: t, secret: exampleToken({ scopes: t.scopes, secret }) };
    now = Date.now();
    tokens = [...tokens.filter((x) => x.id !== t.id), t];
  }

  /**
   * Saves the settings; null when the hub took them, else the error text for
   * the caller to show. On failure the form keeps the stored ones.
   */
  async function save(next: ApiSettings): Promise<string | null> {
    saving = true;
    setMsg = null;
    setError = null;
    try {
      settings = await postJson<ApiSettings>('/api/v1/settings/api', next, 'PUT');
      setMsg = 'Saved.';
      return null;
    } catch (e) {
      return tokenErrorText(e);
    } finally {
      saving = false;
    }
  }

  function togglePrometheus(e: Event) {
    if (!settings) return;
    const box = e.currentTarget as HTMLInputElement;
    const on = box.checked;
    void save({ ...settings, prometheus_enabled: on }).then((err) => {
      if (!err) return;
      setError = err;
      box.checked = settings?.prometheus_enabled ?? !on;
    });
  }

  async function addOrigin(e: SubmitEvent) {
    e.preventDefault();
    if (!settings) return;
    originError = null;
    const o = cleanOrigin(originInput);
    if (!o) return;
    if (settings.allowed_origins.includes(o)) {
      originInput = '';
      return;
    }
    // A failure is shown under the input.
    originError = await save({ ...settings, allowed_origins: [...settings.allowed_origins, o] });
    if (!originError) originInput = '';
  }

  async function removeOrigin(o: string) {
    if (!settings) return;
    setError = await save({ ...settings, allowed_origins: settings.allowed_origins.filter((x) => x !== o) });
  }
</script>

<div class="page page-api">
  <h1>API</h1>
  <p class="page-lede">Let widgets, Home Assistant and dashboards read the board. Each one gets its own token.</p>

  <section class="api-tokens" aria-labelledby="tok-h">
    <div class="api-head">
      <h2 id="tok-h">Tokens</h2>
      <button type="button" class="btn btn-primary" onclick={() => (making = true)}>New token</button>
    </div>
    {#if tokError}<p role="alert" class="error api-error">{tokError}</p>{/if}
    {#if loaded && tokens.length === 0 && !tokError}
      <p class="api-empty">No tokens yet. Make one for each widget or app; revoke it when you retire the app.</p>
    {:else if tokens.length > 0}
      <TokenList tokens={sorted} {now} onrevoke={revoke} />
    {/if}
  </section>

  <section class="paper api-settings" aria-labelledby="api-set-h">
    <h2 id="api-set-h">Widgets and Prometheus</h2>
    {#if settings}
      <label class="check api-prom">
        <input type="checkbox" checked={settings.prometheus_enabled} disabled={saving} onchange={togglePrometheus} aria-describedby="prom-help" />
        <span>Prometheus endpoint</span>
      </label>
      <p id="prom-help" class="opt-help api-help">
        Serves <code>/api/v1/metrics</code> in Prometheus text format to a token with <code>read:metrics</code>. Off: it answers 404.
      </p>

      <h3 class="api-sub" id="orig-h">Allowed widget origins</h3>
      <p class="opt-help api-help" id="orig-help">
        Web pages on these origins may call the API from the browser, such as a Homarr or Dashy dashboard. Home Assistant,
        Prometheus and scripts do not need this.
      </p>
      {#if settings.allowed_origins.length > 0}
        <ul class="origins" aria-labelledby="orig-h">
          {#each settings.allowed_origins as o (o)}
            <li class="origin">
              <code class="origin-name">{o}</code>
              <button type="button" class="btn btn-quiet" aria-label="Remove {o}" disabled={saving} onclick={() => removeOrigin(o)}>Remove</button>
            </li>
          {/each}
        </ul>
      {:else}
        <p class="muted origins-none">None: browsers on other sites cannot read the API.</p>
      {/if}
      <form class="origin-add" onsubmit={addOrigin}>
        <label for="orig-new" class="sr-only">New origin</label>
        <input
          id="orig-new"
          type="text"
          inputmode="url"
          autocomplete="off"
          spellcheck="false"
          placeholder="https://dash.example:3000"
          bind:value={originInput}
          aria-describedby={originError ? 'orig-err orig-help' : 'orig-help'}
          aria-invalid={originError ? 'true' : undefined}
        />
        <button type="submit" class="btn" disabled={saving || !originInput.trim()}>Add origin</button>
      </form>
      {#if originError}<p id="orig-err" role="alert" class="error">{originError}</p>{/if}
    {/if}
    {#if setError}<p role="alert" class="error">{setError}</p>{/if}
    {#if setMsg}<p role="status" class="api-saved">{setMsg}</p>{/if}
  </section>

  <Examples
    hubUrl={location.origin}
    token={justMade?.secret ?? null}
    tokenName={justMade?.secret ? justMade.info.name : null}
    tokenUnfit={!!justMade && !justMade.secret}
  />

  <ApiDocs />
</div>

{#if making}
  <NewTokenDialog oncreated={created} onclose={() => (making = false)} />
{/if}
