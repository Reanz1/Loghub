<script lang="ts">
  /*
   * The API tokens. Papercraft: manila luggage tags, each hung by a loop of
   * string from a pin in the felt, its scopes rubber-stamped on it; a revoked
   * tag is greyed out and stamped VOID. Minimal: a plain table.
   */
  import { tagTilt, tokenState, whenText, relTime, type ApiToken, type TokenState } from '../../lib/apiTokens';
  import { appearance } from '../../lib/stores/appearance.svelte';

  let {
    tokens,
    now,
    onrevoke,
  }: { tokens: ApiToken[]; now: number; onrevoke: (t: ApiToken) => void } = $props();

  const stateText: Record<TokenState, string> = { active: 'Active', expired: 'Expired', revoked: 'Revoked' };
  const scopeClass = (s: string) => `scope-${s.replace(/[^a-z]+/g, '-')}`;
  const serial = (id: number) => `No. ${String(id).padStart(4, '0')}`;
</script>

{#if appearance.style === 'minimal'}
  <div class="token-table-wrap">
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
    <tbody>
      {#each tokens as t (t.id)}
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
    </tbody>
  </table>
  </div>
{:else}
  <ul class="ltags">
    {#each tokens as t (t.id)}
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
{/if}
