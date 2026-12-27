<script lang="ts">
  /* Forced after signing in with a temporary password; nothing else opens. */
  import ChangePasswordForm from '../components/ChangePasswordForm.svelte';
  import Wordmark from '../components/Wordmark.svelte';
  import { session } from '../lib/stores/session.svelte';
</script>

<main class="entry">
  <div class="card paper entry-card">
    <Wordmark />
    <h1>Choose a new password</h1>
    <p>You signed in with a temporary password. It no longer works, so set a new one now.</p>
    <ChangePasswordForm needsCurrent={false} submitLabel="Set password" />
    <p><button type="button" class="btn btn-quiet" onclick={() => session.logout()}>Sign out</button></p>
  </div>
</main>
