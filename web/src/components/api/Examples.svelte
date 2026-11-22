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
  import { buildExamples, TOKEN_PLACEHOLDER } from '../../lib/examples';

  let {
    hubUrl,
    token = null,
    tokenName = null,
    tokenUnfit = false,
  }: { hubUrl: string; token?: string | null; tokenName?: string | null; tokenUnfit?: boolean } = $props();

  const tabs = $derived(buildExamples({ hubUrl, token }));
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
    try {
      await navigator.clipboard.writeText(code);
      copied = key;
      announce = `${title} copied to the clipboard.`;
    } catch {
      // Fallback: select the text so Ctrl+C works.
      const el = document.getElementById(preId);
      if (el) {
        const range = document.createRange();
        range.selectNodeContents(el);
        const sel = getSelection();
        sel?.removeAllRanges();
        sel?.addRange(range);
      }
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
      The token you just made has no <code>read:metrics</code>, so these show <code>{TOKEN_PLACEHOLDER}</code>: put a
      token with <code>read:metrics</code> in its place.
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
          {#each t.blocks as b, bi (b.title)}
            {@const key = `${t.id}-${bi}`}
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
