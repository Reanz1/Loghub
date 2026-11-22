<script lang="ts">
  /*
   * The API tokens. Papercraft: manila luggage tags, each hung by a loop of
   * string from a pin in the felt, its scopes rubber-stamped on it. Revoked
   * tags are greyed out, stamped VOID and held together by a bulldog clip in
   * a pile under the board's tags; the pile opens on click. Minimal: a plain
   * table with a disclosure row for the revoked ones.
   */
  import { splitTokens, tagTilt, tokenState, whenText, relTime, type ApiToken, type TokenState } from '../../lib/apiTokens';
  import { appearance } from '../../lib/stores/appearance.svelte';

  let {
    tokens,
    now,
    onrevoke,
  }: { tokens: ApiToken[]; now: number; onrevoke: (t: ApiToken) => void } = $props();

  const stateText: Record<TokenState, string> = { active: 'Active', expired: 'Expired', revoked: 'Revoked' };
  const scopeClass = (s: string) => `scope-${s.replace(/[^a-z]+/g, '-')}`;
  const serial = (id: number) => `No. ${String(id).padStart(4, '0')}`;

  const split = $derived(splitTokens(tokens));
  let pileOpen = $state(false);
</script>

{#snippet rows(list: ApiToken[])}
  {#each list as t (t.id)}
    {@const st = tokenState(t, now)}
    <tr class:is-void={st !== 'active'}>
      <td class="token-name">{t.name}</td>
      <td>
        {#each t.scopes as s (s)}<span class="tag scope-tag">{s}</span>{/each}
      </td>
      <td>{relTime(t.created_ms, now)}</td>
      <td>{whenText(t.expires_ms, now, 'never')}</td>
      <td>{whenText(t.last_used_ms, now, 'never')}</td>
      <td>{stateText[st]}</td>
      <td>
        {#if st !== 'revoked'}
          <button type="button" class="btn btn-quiet" aria-label="Revoke {t.name}" onclick={() => onrevoke(t)}>Revoke</button>
        {/if}
      </td>
    </tr>
  {/each}
{/snippet}

{#snippet table(list: ApiToken[], id?: string)}
  <div class="token-table-wrap" {id}>
    <table class="token-table">
      <thead>
        <tr>
          <th>Name</th>
          <th>Scopes</th>
          <th>Created</th>
          <th>Expires</th>
          <th>Last used</th>
          <th>Status</th>
          <th><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      <tbody>{@render rows(list)}</tbody>
    </table>
  </div>
{/snippet}

{#snippet tags(list: ApiToken[], id?: string)}
  <ul class="ltags" {id}>
    {#each list as t (t.id)}
      {@const st = tokenState(t, now)}
      <li class="ltag" class:is-void={st !== 'active'} style:--tilt="{tagTilt(t.id)}deg">
        <span class="ltag-pin" aria-hidden="true"></span>
        <article class="ltag-card" aria-labelledby="ltag-{t.id}">
          <span class="ltag-hole" aria-hidden="true"></span>
          <span class="ltag-loop" aria-hidden="true"></span>
          <h3 class="ltag-name" id="ltag-{t.id}">{t.name}</h3>
          <ul class="ltag-scopes" aria-label="Scopes">
            {#each t.scopes as s, i (s)}
              <li class="scope-stamp {scopeClass(s)}" style:--r="{[-3, 2.5, -1.5, 3][i % 4]}deg">{s}</li>
            {/each}
          </ul>
          <dl class="ltag-when">
            <dt>Created</dt>
            <dd>{relTime(t.created_ms, now)}</dd>
            <dt>Expires</dt>
            <dd>{whenText(t.expires_ms, now, 'never')}</dd>
            <dt>Last used</dt>
            <dd>{whenText(t.last_used_ms, now, 'never')}</dd>
          </dl>
          <p class="ltag-foot">
            <span class="ltag-serial">{serial(t.id)}</span>
            {#if st !== 'revoked'}
              <button type="button" class="btn btn-quiet" aria-label="Revoke {t.name}" onclick={() => onrevoke(t)}>Revoke</button>
            {/if}
          </p>
          {#if st !== 'active'}
            <span class="ltag-void" aria-hidden="true">{st === 'revoked' ? 'Void' : 'Expired'}</span>
            <span class="sr-only">{stateText[st]}</span>
          {/if}
        </article>
      </li>
    {/each}
  </ul>
{/snippet}

{#if split.board.length === 0}
  <p class="api-empty">No active tokens. Make one for each widget or app.</p>
{:else if appearance.style === 'minimal'}
  {@render table(split.board)}
{:else}
  {@render tags(split.board)}
{/if}

{#if split.revoked.length > 0}
  <div class="void-pile" class:is-open={pileOpen}>
    <button type="button" class="pile-btn" aria-expanded={pileOpen} aria-controls="void-list" onclick={() => (pileOpen = !pileOpen)}>
      <span class="pile-stack" aria-hidden="true">
        <span class="pile-tag"></span>
        <span class="pile-tag"></span>
        <span class="pile-tag"><span class="pile-void">Void</span></span>
        <span class="pile-clip"></span>
      </span>
      <span class="pile-label">Revoked ({split.revoked.length})</span>
    </button>
    {#if pileOpen}
      {#if appearance.style === 'minimal'}
        {@render table(split.revoked, 'void-list')}
      {:else}
        {@render tags(split.revoked, 'void-list')}
      {/if}
    {/if}
  </div>
{/if}
