<script lang="ts">
  import { dashboard } from '../lib/stores/dashboard.svelte';
  import { pct, time } from '../lib/format';

  const SHOWN = 4;
</script>

<h1>Dashboard</h1>
<p class="muted" role="status">{dashboard.connected ? 'Live' : 'Reconnecting…'}</p>
{#if dashboard.error}<p role="alert" class="error">Could not load: {dashboard.error}</p>{/if}
{#if dashboard.loaded && dashboard.hosts.length === 0}
  <p>No hosts yet. Add a collector under Settings, Sources.</p>
{/if}
{#each dashboard.hosts as host (host.id)}
  <section aria-labelledby="host-{host.id}">
    <h2 id="host-{host.id}">{host.name}</h2>
    <p>
      {host.kind}{host.status ? `, ${host.status}` : ''} · CPU {pct(host.metrics?.cpu_pct)} · RAM {pct(host.metrics?.mem_pct)}
      · collector {host.collector ? (host.collector.online ? 'online' : 'offline') : 'none'}
    </p>
    {#each host.sources as src (src.id)}
      <article aria-labelledby="src-{src.id}">
        <h3 id="src-{src.id}">{src.name}</h3>
        <p>
          {src.state} · CPU {pct(src.metrics?.cpu_pct)} · RAM {pct(src.metrics?.mem_pct)}
        </p>
        {#if !src.logs_available}
          <p class="muted">Logs unavailable{src.unavailable_reason ? `: ${src.unavailable_reason}` : ''}</p>
        {:else}
          <ul class="logs">
            {#each (dashboard.linesBySource.get(src.id) ?? []).slice(-SHOWN) as line (line.id)}
              <li class="lvl-{line.level}"><time>{time(line.ts_ms)}</time> {line.text}</li>
            {/each}
          </ul>
        {/if}
      </article>
    {/each}
  </section>
{/each}
