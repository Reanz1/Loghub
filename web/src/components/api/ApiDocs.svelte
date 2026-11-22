<script lang="ts">
  /*
   * The API reference, read from the hub's own OpenAPI document. Papercraft:
   * a card file on the felt, one index card per operation behind a
   * label-maker divider per tag, the schemas on cards of their own at the
   * back. Minimal: plain rows.
   */
  import { onMount } from 'svelte';
  import { apiFetch } from '../../lib/api';
  import { groupOperations, inlineCode, schemaRows, type OpenApiDoc } from '../../lib/apiDocs';
  import { apiErrorText } from '../../lib/format';
  import ApiOperation from './ApiOperation.svelte';

  let doc = $state<OpenApiDoc | null>(null);
  let error = $state<string | null>(null);

  const groups = $derived(doc ? groupOperations(doc) : []);
  const schemas = $derived(Object.entries(doc?.components?.schemas ?? {}).sort(([a], [b]) => a.localeCompare(b)));
  const base = `${location.origin}/api/v1`;

  onMount(async () => {
    try {
      doc = await apiFetch<OpenApiDoc>('/api/v1/openapi.json');
    } catch (e) {
      error = apiErrorText(e);
    }
  });
</script>

{#snippet text(t: string)}
  {#each inlineCode(t) as seg, i (i)}{#if seg.code}<code>{seg.text}</code>{:else}{seg.text}{/if}{/each}
{/snippet}

<section class="api-docs" aria-labelledby="docs-h">
  <h2 id="docs-h" class="api-h2">Reference</h2>
  <div class="paper docs-intro">
    <p>
      Every call goes to <code class="docs-base">{base}</code> with the header
      <code>Authorization: Bearer &lt;token&gt;</code>. Each call names the scope its token needs; <code>admin</code>
      includes the others. <strong>Try it</strong> uses your own browser session, which holds every scope.
    </p>
    <p class="docs-spec">
      {#if doc}OpenAPI {doc.openapi} · {doc.info.title} {doc.info.version} ·{/if}
      <a href="/api/v1/openapi.json" target="_blank" rel="noopener">openapi.json</a> for code generators and Postman.
    </p>
  </div>

  {#if error}
    <p role="alert" class="error api-error">The reference did not load: {error}</p>
  {:else if !doc}
    <p class="api-empty">Loading the reference…</p>
  {:else}
    {#each groups as g (g.tag)}
      <section class="docs-group" aria-labelledby="dg-{g.tag}">
        <h3 class="docs-tab" id="dg-{g.tag}"><span class="docs-tab-name">{g.tag}</span></h3>
        {#if g.description}<p class="docs-gdesc">{@render text(g.description)}</p>{/if}
        <div class="docs-cards">
          {#each g.ops as op (op.method + op.path)}
            <ApiOperation {op} />
          {/each}
        </div>
      </section>
    {/each}

    <section class="docs-group" aria-labelledby="dg-schemas">
      <h3 class="docs-tab" id="dg-schemas"><span class="docs-tab-name">schemas</span></h3>
      <p class="docs-gdesc">The shapes of the JSON bodies above.</p>
      <div class="docs-cards docs-schemas">
        {#each schemas as [name, s] (name)}
          <details class="op schema" id="schema-{name}">
            <summary class="op-sum">
              <code class="op-path">{name}</code>
              {#if s.description}<span class="op-title">{@render text(s.description)}</span>{/if}
            </summary>
            <div class="op-body">
              {#if s.properties}
                <table class="schema-table">
                  <thead><tr><th>Field</th><th>Type</th><th>About</th></tr></thead>
                  <tbody>
                    {#each schemaRows(s) as r (r.name)}
                      <tr>
                        <td><code>{r.name}</code>{#if !r.required}<span class="schema-opt"> optional</span>{/if}</td>
                        <td><code class="schema-type">{r.type}</code></td>
                        <td>{@render text(r.description)}</td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              {:else}
                <p class="op-desc"><code>{s.type ?? 'any'}</code></p>
              {/if}
            </div>
          </details>
        {/each}
      </div>
    </section>
  {/if}
</section>
