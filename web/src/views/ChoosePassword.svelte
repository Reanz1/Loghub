<script lang="ts">
  /* Forced after signing in with a temporary password; nothing else opens. */
  import ChangePasswordForm from '../components/ChangePasswordForm.svelte';
  import TokenNotice from '../components/TokenNotice.svelte';
  import Wordmark from '../components/Wordmark.svelte';
  import { navigate } from '../lib/router.svelte';
  import { session } from '../lib/stores/session.svelte';

  /** Set once the password is changed while there are tokens to mention. */
  let apiTokens = $state(0);

  function changed(tokens: number) {
    if (tokens > 0) apiTokens = tokens;
    else session.status = 'authed';
  }

  function proceed(to: string) {
    session.status = 'authed';
    navigate(to);
  }

  /** The notice's link: there is no shell (and no router handling) yet. */
  function onclick(e: MouseEvent) {
    const a = (e.target as Element | null)?.closest?.('a[data-nav]');
    if (!(a instanceof HTMLAnchorElement)) return;
    e.preventDefault();
    proceed(a.pathname);
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
<main class="entry" {onclick}>
  <div class="card paper entry-card">
    <Wordmark />
    {#if apiTokens > 0}
      <h1>Password changed</h1>
      <TokenNotice count={apiTokens} />
      <p><button type="button" class="btn btn-primary" onclick={() => proceed('/')}>Continue</button></p>
    {:else}
      <h1>Choose a new password</h1>
      <p>You signed in with a temporary password. It no longer works, so set a new one now.</p>
      <ChangePasswordForm needsCurrent={false} submitLabel="Set password" onchanged={changed} />
      <p><button type="button" class="btn btn-quiet" onclick={() => session.logout()}>Sign out</button></p>
    {/if}
  </div>
</main>
