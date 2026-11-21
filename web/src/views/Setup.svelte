<script lang="ts">
  import Wordmark from '../components/Wordmark.svelte';
  import { ApiError } from '../lib/api';
  import { errorText } from '../lib/format';
  import { session } from '../lib/stores/session.svelte';

  let code = $state('');
  let username = $state('');
  let password = $state('');
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      await session.setup(code.trim(), username.trim(), password);
    } catch (err) {
      if (err instanceof ApiError) {
        error =
          err.code === 'rate_limited' && err.retryAfter
            ? `${errorText(err.code)} Try again in ${err.retryAfter} seconds.`
            : errorText(err.code);
      } else error = 'Could not reach the hub.';
    } finally {
      busy = false;
    }
  }
</script>

<main class="entry">
  <div class="card paper entry-card">
    <Wordmark />
  <h1>Set up Loghub</h1>
  <p>Find the setup code in the hub's log: the line starting with <code>loghub: setup code:</code>.</p>
  <form onsubmit={submit}>
    <label for="code">Setup code</label>
    <input id="code" type="text" bind:value={code} autocomplete="off" required />
    <label for="username">Username</label>
    <input id="username" type="text" bind:value={username} autocomplete="username" maxlength="64" required />
    <label for="password">Password (at least 12 characters)</label>
    <input id="password" type="password" bind:value={password} autocomplete="new-password" minlength="12" required />
    {#if error}<p role="alert" class="error">{error}</p>{/if}
    <p><button type="submit" class="btn btn-primary" disabled={busy}>Create account</button></p>
  </form>
  </div>
</main>
