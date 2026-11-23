<script lang="ts">
  /*
   * Ready-made configs (lib/examples.ts), one tab each. Papercraft: a manila
   * file folder with staggered tabs; each config is typed on a sheet held in
   * it by a paper clip, the scope its token needs rubber-stamped on the
   * folder and the certificate advice on a sticky note. Minimal: plain tabs
   * and code blocks.
   *
   * `token` is the secret of a token made on this page visit (or null): it
   * is only interpolated into the text shown and copied, never stored.
   */
  import {
    buildExamples,
    guestKindLabel,
    isGlanceLayout,
    TOKEN_PLACEHOLDER,
    type GlanceLayout,
  } from '../../lib/examples';
  import { copyText } from '../../lib/clipboard';
  import { ApiError, apiFetch } from '../../lib/api';

  interface GuestRow {
    id: string;
    name: string;
    kind: string;
    vmid: number | null;
    removed: boolean;
  }

  let {
    hubUrl,
    token = null,
    tokenName = null,
    tokenUnfit = false,
  }: { hubUrl: string; token?: string | null; tokenName?: string | null; tokenUnfit?: boolean } = $props();

  /** Only the layout is kept here, never the token. */
  const LAYOUT_KEY = 'loghub.glanceLayout';
  function storedLayout(): GlanceLayout {
    try {
      const v = globalThis.localStorage?.getItem(LAYOUT_KEY);
      return isGlanceLayout(v) ? v : 'all';
    } catch {
      return 'all';
    }
  }
  let layout = $state<GlanceLayout>(storedLayout());
  function chooseLayout(l: GlanceLayout) {
    layout = l;
    copied = null;
    copyError = null;
    try {
      globalThis.localStorage?.setItem(LAYOUT_KEY, l);
    } catch {
      /* storage blocked: the choice lasts for this visit */
    }
  }

  let guestRows = $state<GuestRow[] | null>(null);
  let guestError = $state<string | null>(null);
  let guestsAsked = false;
  let picked = $state<string[]>([]);
  async function loadGuests() {
    guestsAsked = true;
    guestError = null;
    try {
      const r = await apiFetch<{ guests: GuestRow[] }>('/api/v1/guests');
      const rows = [...r.guests].sort((a, b) => a.name.localeCompare(b.name));
      picked = rows.filter((g) => !g.removed).map((g) => g.id);
      guestRows = rows;
    } catch (e) {
      guestError = `Could not load the guests${e instanceof ApiError ? ` (HTTP ${e.status})` : ''}. The config shows placeholders.`;
    }
  }
  $effect(() => {
    if (active === 'glance' && layout === 'per-guest' && !guestsAsked) void loadGuests();
  });
  const guests = $derived(
    (guestRows ?? []).filter((g) => picked.includes(g.id)).map((g) => ({ id: g.id, name: g.name })),
  );

  const tabs = $derived(buildExamples({ hubUrl, token, guests }));
  let active = $state('home-assistant');
  let copied = $state<string | null>(null);
  let announce = $state('');
  let copyError = $state<string | null>(null);
  const tabEls: Record<string, HTMLButtonElement> = {};

  function pick(id: string, focus = false) {
    active = id;
    copied = null;
    copyError = null;
    if (focus) tabEls[id]?.focus();
  }

  function onkey(e: KeyboardEvent, i: number) {
    const n = tabs.length;
    const to = { ArrowRight: (i + 1) % n, ArrowLeft: (i - 1 + n) % n, Home: 0, End: n - 1 }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    pick(tabs[to].id, true);
  }

  async function copy(key: string, code: string, preId: string, title: string) {
    copyError = null;
    if (await copyText(code, preId)) {
      copied = key;
      announce = `${title} copied to the clipboard.`;
    } else {
      copied = null;
      copyError = 'Copy is not available here. The text is selected: press Ctrl+C.';
    }
  }
</script>

<section class="api-examples" aria-labelledby="ex-h">
  <h2 id="ex-h" class="api-h2">Ready-made configs</h2>
  <p class="ex-intro">
    {#if token}
      These carry the token you just made{tokenName ? `, “${tokenName}”` : ''}. It is gone from this page when you leave it.
    {:else if tokenUnfit}
      Widgets only need <code>read:metrics</code> — make a separate token for them. These show
      <code>{TOKEN_PLACEHOLDER}</code> instead of the token you just made.
    {:else}
      Put a token with <code>read:metrics</code> in place of <code>{TOKEN_PLACEHOLDER}</code>, or make one above and these
      fill it in.
    {/if}
  </p>

  <div class="folder">
    <div class="folder-tabs" role="tablist" aria-label="Configs for">
      {#each tabs as t, i (t.id)}
        <button
          type="button"
          role="tab"
          class="folder-tab"
          id="ex-tab-{t.id}"
          aria-selected={active === t.id}
          aria-controls="ex-panel-{t.id}"
          tabindex={active === t.id ? 0 : -1}
          bind:this={tabEls[t.id]}
          onclick={() => pick(t.id)}
          onkeydown={(e) => onkey(e, i)}
        >
          {t.label}
        </button>
      {/each}
    </div>
    {#each tabs as t (t.id)}
      <div class="folder-body" role="tabpanel" id="ex-panel-{t.id}" aria-labelledby="ex-tab-{t.id}" hidden={active !== t.id}>
        {#if active === t.id}
          <div class="ex-top">
            <div class="ex-about">
              <p class="ex-lede">{t.lede}</p>
              <p class="ex-needs">
                <span class="ex-needs-label">Token needs</span>
                <span class="scope-stamp scope-read-metrics ex-stamp">{t.scope}</span>
              </p>
            </div>
            <aside class="ex-tls" aria-label="Self-signed certificate">
              <p><strong>Self-signed certificate.</strong> {t.tls}</p>
            </aside>
          </div>
          {#if t.layouts}
            {@const current = t.layouts.find((l) => l.id === layout) ?? t.layouts[0]}
            <fieldset class="ex-layouts">
              <legend class="ex-legend">Layout</legend>
              <div class="ex-seg">
                {#each t.layouts as l (l.id)}
                  <label class="ex-opt" class:is-on={l.id === current.id}>
                    <input
                      type="radio"
                      name="ex-{t.id}-layout"
                      value={l.id}
                      checked={l.id === current.id}
                      aria-labelledby="ex-lay-{l.id}"
                      aria-describedby="ex-lay-{l.id}-d"
                      onchange={() => chooseLayout(l.id)}
                    />
                    <span class="ex-opt-text">
                      <span class="ex-opt-name" id="ex-lay-{l.id}">{l.label}</span>
                      <span class="ex-opt-desc" id="ex-lay-{l.id}-d">{l.summary}</span>
                    </span>
                  </label>
                {/each}
              </div>
              <p class="ex-when"><strong>When to use it:</strong> {current.when}</p>
            </fieldset>
            {#if current.id === 'per-guest'}
              <fieldset class="ex-guests">
                <legend class="ex-legend">Guests, one widget each</legend>
                {#if guestError}
                  <p role="alert" class="error">{guestError}</p>
                {:else if !guestRows}
                  <p class="ex-guests-note">Loading the guests…</p>
                {:else if !guestRows.length}
                  <p class="ex-guests-note">No guests yet. The config shows placeholders.</p>
                {:else}
                  <ul class="ex-guest-list">
                    {#each guestRows as g (g.id)}
                      <li>
                        <label class="ex-guest">
                          <input type="checkbox" value={g.id} bind:group={picked} onchange={() => (copied = null)} />
                          <span class="ex-guest-name">{g.name}</span>
                          <span class="ex-guest-kind">{guestKindLabel(g)}{g.removed ? ', removed' : ''}</span>
                        </label>
                      </li>
                    {/each}
                  </ul>
                  {#if !picked.length}<p class="ex-guests-note">No guest picked: the config shows placeholders.</p>{/if}
                {/if}
              </fieldset>
            {/if}
          {/if}
          {#each t.layouts ? (t.layouts.find((l) => l.id === layout) ?? t.layouts[0]).blocks : t.blocks as b, bi (b.title)}
            {@const key = `${t.id}-${t.layouts ? layout : ''}-${bi}`}
            <figure class="ex-sheet" aria-labelledby="ex-file-{key}">
              <figcaption class="ex-cap">
                <span class="ex-file" id="ex-file-{key}">{b.title}</span>
                <button type="button" class="btn ex-copy" aria-label="Copy {b.title}" onclick={() => copy(key, b.code, `ex-code-${key}`, b.title)}>
                  {copied === key ? 'Copied' : 'Copy'}
                </button>
              </figcaption>
              <span class="ex-clip" aria-hidden="true"></span>
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre class="ex-code" id="ex-code-{key}" tabindex="0" role="region" aria-label="{b.title} for {t.label}"><code>{b.code}</code></pre>
            </figure>
          {/each}
          {#if copyError}<p role="alert" class="error">{copyError}</p>{/if}
        {/if}
      </div>
    {/each}
  </div>
  <p role="status" class="sr-only">{announce}</p>
</section>
