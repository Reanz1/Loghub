<script lang="ts">
  /*
   * One API operation of the reference. Papercraft: a ruled index card in the
   * card file, its method rubber-stamped on it; Try it prints the answer on a
   * till receipt. Minimal: a plain row that opens.
   *
   * Try it (GET only) runs with the browser session, which holds every scope.
   * A server-sent event stream shows its first three events, then stops.
   * Responses are shown as text, never as HTML.
   */
  import { onDestroy } from 'svelte';
  import { apiResponse } from '../../lib/api';
  import { firstSentence, inlineCode, parseSse, prettyBody, statusText, tryUrl, type Operation, type SseEvent } from '../../lib/apiDocs';

  let { op }: { op: Operation } = $props();

  type Result =
    | { kind: 'response'; status: number; type: string; ms: number; body: string }
    | { kind: 'stream'; status: number; type: string; ms: number; events: SseEvent[]; done: boolean; note: string }
    | { kind: 'missing'; names: string[] }
    | { kind: 'failed'; message: string };

  const STREAM_EVENTS = 3;
  const STREAM_WAIT_MS = 20_000;

  const domId = $derived(`op-${op.id.replace(/[^A-Za-z0-9_-]/g, '-')}`);
  const title = $derived(op.summary || firstSentence(op.description));
  const rest = $derived(op.description && op.description !== title ? op.description.slice(title.length).trim() : '');
  const methodClass = $derived(`method-${op.method.toLowerCase()}`);
  const scopeClass = $derived(op.scope ? `scope-${op.scope.replace(/[^a-z]+/g, '-')}` : '');

  let values = $state<Record<string, string>>({});
  let result = $state<Result | null>(null);
  let busy = $state(false);
  let ctl: AbortController | null = null;

  onDestroy(() => ctl?.abort());

  /** Reads events until there are enough, the wait runs out or Stop; then closes the stream. */
  async function readStream(res: Response, t0: number, mine: AbortController) {
    const type = res.headers.get('Content-Type') ?? '';
    const events: SseEvent[] = [];
    const show = (done: boolean, note = '') => {
      if (ctl === mine) result = { kind: 'stream', status: res.status, type, ms: Math.round(performance.now() - t0), events: [...events], done, note };
    };
    show(false);
    const reader = res.body!.getReader();
    const dec = new TextDecoder();
    let buf = '';
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      mine.abort();
    }, STREAM_WAIT_MS);
    const n = () => `${events.length} event${events.length === 1 ? '' : 's'}`;
    try {
      while (events.length < STREAM_EVENTS) {
        const { value, done } = await reader.read();
        if (done) break;
        const parsed = parseSse(buf + dec.decode(value, { stream: true }));
        buf = parsed.rest;
        events.push(...parsed.events.slice(0, STREAM_EVENTS - events.length));
        show(false);
      }
      show(true, `Stopped after ${n()}.`);
    } catch {
      show(true, timedOut ? `Stopped after ${STREAM_WAIT_MS / 1000} s with ${n()}.` : `Stopped after ${n()}.`);
    } finally {
      clearTimeout(timer);
      mine.abort();
    }
  }

  async function run() {
    const u = tryUrl(op.path, op.params, values);
    if ('missing' in u) {
      result = { kind: 'missing', names: u.missing };
      return;
    }
    ctl?.abort();
    const mine = new AbortController();
    ctl = mine;
    busy = true;
    const t0 = performance.now();
    try {
      const res = await apiResponse(u.url, { signal: mine.signal });
      if (op.stream && res.ok && res.body) {
        await readStream(res, t0, mine);
      } else {
        const type = res.headers.get('Content-Type') ?? '';
        const text = await res.text();
        result = { kind: 'response', status: res.status, type, ms: Math.round(performance.now() - t0), body: prettyBody(type, text) };
      }
    } catch (e) {
      if (ctl === mine) result = { kind: 'failed', message: e instanceof DOMException && e.name === 'AbortError' ? 'Stopped.' : 'Could not reach the hub.' };
    } finally {
      if (ctl === mine) busy = false;
    }
  }

  const pretty = (data: string) => prettyBody('application/json', data);

  /** Opens a schema's card at the back of the reference and moves there. */
  function toSchema(e: MouseEvent, name: string) {
    const card = document.getElementById(`schema-${name}`);
    if (!(card instanceof HTMLDetailsElement)) return;
    e.preventDefault();
    card.open = true;
    card.scrollIntoView({ block: 'start', behavior: 'smooth' });
    card.querySelector('summary')?.focus({ preventScroll: true });
  }
</script>

{#snippet text(t: string)}
  {#each inlineCode(t) as seg, i (i)}{#if seg.code}<code>{seg.text}</code>{:else}{seg.text}{/if}{/each}
{/snippet}

<details class="op" id={domId}>
  <summary class="op-sum">
    <span class="op-method {methodClass}">{op.method}</span>
    <code class="op-path">{op.path}</code>
    {#if op.scope}<span class="scope-stamp op-scope {scopeClass}">{op.scope}</span>{/if}
    <span class="op-title">{@render text(title)}</span>
  </summary>
  <div class="op-body">
    {#if rest}<p class="op-desc">{@render text(rest)}</p>{/if}

    {#if op.params.length > 0}
      <h4 class="op-h">Parameters</h4>
      <div class="op-params">
        {#each op.params as p (p.name)}
          <div class="op-param">
            <label for="{domId}-{p.name}" class="op-pname">
              <code>{p.name}</code>
              <span class="op-pmeta">{p.in}{p.type ? ` · ${p.type}` : ''}{p.required ? ' · required' : ''}</span>
            </label>
            {#if op.method === 'GET'}
              <input
                id="{domId}-{p.name}"
                type="text"
                autocomplete="off"
                spellcheck="false"
                bind:value={values[p.name]}
                aria-describedby={p.description ? `${domId}-${p.name}-d` : undefined}
              />
            {/if}
            {#if p.description}<p class="op-pdesc" id="{domId}-{p.name}-d">{@render text(p.description)}</p>{/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if op.body}
      <h4 class="op-h">Request body</h4>
      <p class="op-line"><code>application/json</code> · <a href="#schema-{op.body}" onclick={(e) => toSchema(e, op.body)}>{op.body}</a></p>
    {/if}

    <h4 class="op-h">Responses</h4>
    <ul class="op-resps">
      {#each op.responses as r (r.status)}
        <li class="op-resp">
          <span class="op-code code-{r.status[0]}xx">{r.status}</span>
          <span class="op-rdesc">{@render text(r.description)}</span>
          <span class="op-rtype">
            {#if /^[A-Z]/.test(r.schema)}<a href="#schema-{r.schema}" onclick={(e) => toSchema(e, r.schema)}>{r.schema}</a>{:else if r.type}<code>{r.type}</code>{/if}
          </span>
        </li>
      {/each}
    </ul>

    {#if op.method === 'GET'}
      <p class="op-try">
        <button type="button" class="btn btn-primary" disabled={busy} onclick={run} aria-describedby="{domId}-tryhelp">Try it</button>
        {#if busy && op.stream}
          <button type="button" class="btn" onclick={() => ctl?.abort()}>Stop</button>
        {/if}
        <span class="op-tryhelp" id="{domId}-tryhelp">Runs <code>GET</code> with your browser session{op.stream ? `; shows the first ${STREAM_EVENTS} events` : ''}.</span>
      </p>
    {:else}
      <p class="op-tryhelp op-nottry">Try it runs <code>GET</code> only; the forms above do this one.</p>
    {/if}

    <div class="op-out" aria-live="polite">
      {#if result?.kind === 'missing'}
        <p class="error">Fill in {result.names.join(', ')} first.</p>
      {:else if result?.kind === 'failed'}
        <p class="error">{result.message}</p>
      {:else if result}
        <div class="receipt-wrap">
        <div class="receipt" class:is-ok={result.status < 300} data-try-result>
          <p class="receipt-head">
            <span class="receipt-status">HTTP {result.status} {statusText(result.status)}</span>
            <span class="receipt-meta">{result.type || 'no body'} · {result.ms} ms</span>
          </p>
          {#if result.kind === 'response'}
            {#if result.body}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre class="receipt-body" tabindex="0" role="region" aria-label="Response body"><code>{result.body}</code></pre>
            {/if}
          {:else}
            <ol class="receipt-events" aria-label="Events">
              {#each result.events as ev, i (i)}
                <li>
                  <span class="receipt-ev">event: {ev.event}</span>
                  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                  <pre class="receipt-body" tabindex="0" role="region" aria-label="Event {i + 1} data"><code>{pretty(ev.data)}</code></pre>
                </li>
              {/each}
            </ol>
            <p class="receipt-note">{result.done ? result.note : 'Waiting for events…'}</p>
          {/if}
        </div>
        </div>
      {/if}
    </div>
  </div>
</details>
