<script lang="ts">
  import Wordmark from '../components/Wordmark.svelte';
  import { authErrorText } from '../lib/format';
  import { session } from '../lib/stores/session.svelte';

  let username = $state('');
  let password = $state('');
  let error = $state<string | null>(null);
  let busy = $state(false);
  let forgot = $state(false);
  let written = $state(false);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      await session.login(username.trim(), password);
    } catch (err) {
      error = authErrorText(err);
    } finally {
      busy = false;
    }
  }

  function toggleForgot() {
    forgot = !forgot;
    written = false;
    error = null;
  }

  async function writeToLog() {
    busy = true;
    error = null;
    try {
      await session.forgotPassword();
      forgot = false;
      written = true;
    } catch (err) {
      error = authErrorText(err);
    } finally {
      busy = false;
    }
  }
</script>

<main class="entry">
  <div class="card paper entry-card">
    <Wordmark />
    <h1>Sign in to Loghub</h1>
    {#if forgot}
      <p>
        A temporary password will be written to the hub's log. On the hub machine run
        <code>docker logs loghub-hub</code> (or <code>docker compose logs loghub-hub</code>). It works once, for
        15 minutes. Your current password keeps working.
      </p>
      {#if error}<p role="alert" class="error">{error}</p>{/if}
      <p>
        <button type="button" class="btn btn-primary" disabled={busy} onclick={writeToLog}>Write it to the log</button>
        <button type="button" class="btn btn-quiet" onclick={toggleForgot}>Back to sign in</button>
      </p>
    {:else}
      {#if written}
        <p role="status">
          Written to the log. Sign in with your username and the temporary password. Don't let the browser save the
          temporary password; save the new one instead.
        </p>
      {/if}
      <form onsubmit={submit}>
        <label for="username">Username</label>
        <input id="username" type="text" bind:value={username} autocomplete="username" required />
        <label for="password">Password</label>
        <input id="password" type="password" bind:value={password} autocomplete="current-password" required />
        {#if error}<p role="alert" class="error">{error}</p>{/if}
        <p><button type="submit" class="btn btn-primary" disabled={busy}>Sign in</button></p>
      </form>
      <p><button type="button" class="btn btn-quiet" onclick={toggleForgot}>Forgot password?</button></p>
    {/if}
  </div>
</main>
