<script lang="ts">
  import Wordmark from '../components/Wordmark.svelte';
  import { ApiError } from '../lib/api';
  import { errorText } from '../lib/format';
  import { session } from '../lib/stores/session.svelte';

  let username = $state('');
  let password = $state('');
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      await session.login(username.trim(), password);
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
  <h1>Sign in to Loghub</h1>
  <form onsubmit={submit}>
    <label for="username">Username</label>
    <input id="username" type="text" bind:value={username} autocomplete="username" required />
    <label for="password">Password</label>
    <input id="password" type="password" bind:value={password} autocomplete="current-password" required />
    {#if error}<p role="alert" class="error">{error}</p>{/if}
    <p><button type="submit" class="btn btn-primary" disabled={busy}>Sign in</button></p>
  </form>
  </div>
</main>
